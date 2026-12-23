use serde_json::{Value, json};
use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use youtube_tv_core::ffi::{yttv_control_call, yttv_player_call, yttv_string_free};

fn call(request: Value) -> Value {
    let player = matches!(
        request["type"].as_str(),
        Some(
            "player"
                | "parse_player"
                | "n_parameters"
                | "replace_n"
                | "hls_master"
                | "resolve"
                | "player_script"
        )
    );
    let request = CString::new(request.to_string()).unwrap();
    let pointer = unsafe {
        if player {
            yttv_player_call(request.as_ptr())
        } else {
            yttv_control_call(request.as_ptr())
        }
    };
    assert!(!pointer.is_null());
    let answer = unsafe { CStr::from_ptr(pointer) }
        .to_str()
        .unwrap()
        .to_string();
    unsafe { yttv_string_free(pointer) };
    serde_json::from_str(&answer).unwrap()
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let count = stream.read(&mut buffer).unwrap();
        assert!(count > 0);
        bytes.extend_from_slice(&buffer[..count]);
        if let Some(header_end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..header_end]);
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            if bytes.len() >= header_end + 4 + length {
                break;
            }
        }
    }
    String::from_utf8(bytes).unwrap()
}

/// A server that answers by request path, recording each path it was asked for.
fn router(routes: Vec<(&'static str, u16, String)>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let request = read_request(&mut stream);
            let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
            recorded.lock().unwrap().push(path.clone());
            let (status, content_type, body) = routes
                .iter()
                .find(|(prefix, _, _)| path.starts_with(prefix))
                .map(|(_, status, body)| (*status, "application/javascript", body.clone()))
                .unwrap_or((404, "text/plain", "not found".into()));
            let text = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(text.as_bytes());
            let _ = stream.flush();
            thread::sleep(std::time::Duration::from_millis(20));
        }
    });
    (format!("http://{address}"), seen)
}

const TV_PAGE: &str = r#"<html><script>var x="/s/player/abc123def/";</script></html>"#;

#[test]
fn the_tv_page_and_script_are_fetched_as_the_tv_client() {
    let script = "var s={signatureTimestamp:20802};".to_string();
    let (base_url, _seen) = router(vec![
        ("/tv", 200, TV_PAGE.to_string()),
        ("/s/player/abc123def/", 200, script),
    ]);
    // A router that records the whole request so the User-Agent can be checked.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorded = seen.clone();
    thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            let is_tv = request.starts_with("GET /tv");
            recorded.lock().unwrap().push(request);
            let (content_type, body) = if is_tv {
                ("text/html", TV_PAGE.to_string())
            } else {
                (
                    "application/javascript",
                    "var s={signatureTimestamp:20802};".to_string(),
                )
            };
            let text = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(text.as_bytes());
            let _ = stream.flush();
            thread::sleep(std::time::Duration::from_millis(20));
        }
    });
    let base_url = format!("http://{address}");
    let config = json!({"auth_base_url": base_url, "site_base_url": base_url});
    let answer = call(json!({"type": "player_script", "config": config}));
    assert_eq!(answer["ok"], true, "{answer}");
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        let agent = request
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("user-agent")
                    .then(|| value.trim().to_string())
            })
            .expect("a user agent was sent");
        assert!(
            agent.contains("Cobalt") || agent.contains("TV"),
            "the TV client's user agent was used: {agent}"
        );
    }
    let _ = base_url;
}

#[test]
fn player_script_fetches_the_tv_page_and_script_once_and_caches_them() {
    let script = "var s={signatureTimestamp:20802};".to_string();
    let (base_url, seen) = router(vec![
        ("/tv", 200, TV_PAGE.to_string()),
        ("/s/player/abc123def/", 200, script),
    ]);
    let config = json!({"auth_base_url": base_url, "site_base_url": base_url});
    let first = call(json!({"type": "player_script", "config": config}));
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["result"]["player_id"], "abc123def");
    assert_eq!(first["result"]["kind"], "downgraded");
    assert_eq!(first["result"]["signature_timestamp"], 20802);
    assert_eq!(
        first["result"]["source"],
        "var s={signatureTimestamp:20802};"
    );
    let second = call(json!({"type": "player_script", "config": config}));
    assert_eq!(second["ok"], true);
    let paths = seen.lock().unwrap().clone();
    assert_eq!(
        paths,
        vec![
            "/tv".to_string(),
            "/s/player/abc123def/tv-player-ias.vflset/tv-player-ias.js".to_string()
        ],
        "the second call used the cache"
    );
    // The current script has its own URL and is fetched separately.
    let current = call(json!({"type": "player_script", "config": config, "kind": "current"}));
    assert_eq!(current["ok"], true, "{current}");
    assert_eq!(current["result"]["kind"], "current");
    let paths = seen.lock().unwrap().clone();
    assert!(
        paths[2].starts_with("/s/player/abc123def/tv-player-ias-tcl.vflset/"),
        "{paths:?}"
    );
}

#[test]
fn player_fetches_the_script_timestamp_and_resolve_uses_the_matching_script() {
    // The TV page names the player id; the downgraded script embeds 20802, the current
    // script 20802001. A player answer carrying 20802001 must be solved with the current
    // script, and one carrying 20802 with the downgraded script.
    let (base_url, seen) = router(vec![
        ("/tv", 200, TV_PAGE.to_string()),
        (
            "/s/player/abc123def/tv-player-ias.vflset/",
            200,
            "var s={signatureTimestamp:20802};".to_string(),
        ),
        (
            "/s/player/abc123def/tv-player-ias-tcl.vflset/",
            200,
            "var s={signatureTimestamp:20802001};".to_string(),
        ),
    ]);
    let config = json!({"auth_base_url": base_url, "site_base_url": base_url});
    let _ = call(json!({"type": "player_script", "config": config}));
    let _ = call(json!({"type": "player_script", "config": config, "kind": "current"}));
    // A playback whose signature_timestamp is the current script's selects that script.
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "signature_timestamp": 20802001,
        "formats": [{"itag": "137", "url": "https://stream.example.invalid/v.mp4?n=abc",
            "mime_type": "video/mp4", "content": "video_only"}]
    });
    let before = seen.lock().unwrap().len();
    let _ = call(json!({"type": "resolve", "config": config, "playback": playback}));
    let paths = seen.lock().unwrap()[before..].to_vec();
    assert!(
        paths.iter().all(|path| path.contains("tv-player-ias-tcl")),
        "the current script was used: {paths:?}"
    );
    // The downgraded timestamp selects the downgraded script.
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "signature_timestamp": 20802,
        "formats": [{"itag": "137", "url": "https://stream.example.invalid/v.mp4?n=abc",
            "mime_type": "video/mp4", "content": "video_only"}]
    });
    let before = seen.lock().unwrap().len();
    let _ = call(json!({"type": "resolve", "config": config, "playback": playback}));
    let paths = seen.lock().unwrap()[before..].to_vec();
    assert!(
        paths
            .iter()
            .all(|path| path.contains("tv-player-ias.vflset")),
        "the downgraded script was used: {paths:?}"
    );
}

#[test]
fn resolve_fetches_the_named_script_by_player_id_and_solves_the_address() {
    let script = "var s={signatureTimestamp:20802};".to_string();
    let (base_url, seen) = router(vec![("/s/player/abc123def/", 200, script)]);
    let config = json!({"auth_base_url": base_url, "site_base_url": base_url});
    // No script source: a fake player script cannot solve, so the solve fails cleanly and
    // the fetch still happened.
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "formats": [{"itag": "137", "url": "https://stream.example.invalid/v.mp4?n=abc",
            "mime_type": "video/mp4", "content": "video_only"}]
    });
    let answer = call(json!({
        "type": "resolve", "config": config, "playback": playback,
        "script": {"player_id": "abc123def"}
    }));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "invalid_response");
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|path| path.starts_with("/s/player/abc123def/tv-player-ias.vflset/")),
        "the core fetched the named script"
    );
    // Without a named script the core fetches the TV page and script itself.
    let (base_url, seen) = router(vec![
        ("/tv", 200, TV_PAGE.to_string()),
        (
            "/s/player/abc123def/",
            200,
            "var s={signatureTimestamp:20802};".to_string(),
        ),
    ]);
    let config = json!({"auth_base_url": base_url, "site_base_url": base_url});
    let answer = call(json!({"type": "resolve", "config": config, "playback": playback}));
    assert_eq!(answer["ok"], false, "{answer}");
    let paths = seen.lock().unwrap().clone();
    assert!(paths.iter().any(|path| path == "/tv"), "{paths:?}");
    assert!(
        paths
            .iter()
            .any(|path| path.starts_with("/s/player/abc123def/tv-player-ias.vflset/")),
        "{paths:?}"
    );
    // `"fetch": false` keeps resolve network-free.
    let (base_url, seen) = router(vec![]);
    let config = json!({"auth_base_url": base_url, "site_base_url": base_url});
    let answer =
        call(json!({"type": "resolve", "config": config, "playback": playback, "fetch": false}));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["unresolved"].as_array().unwrap().len(), 1);
    assert!(seen.lock().unwrap().is_empty(), "no request was made");
}
