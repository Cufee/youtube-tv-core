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
    // A playback whose signature_timestamp is the current script's selects that script:
    // the page names the player, the downgraded script (20802) does not match, the current
    // script (20802001) does, and that is the last script fetched.
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "signature_timestamp": 20802001,
        "formats": [{"itag": "137", "url": "https://stream.example.invalid/v.mp4?n=abc",
            "mime_type": "video/mp4", "content": "video_only"}]
    });
    let _ = call(json!({"type": "resolve", "config": config, "playback": playback}));
    let paths = seen.lock().unwrap().clone();
    assert!(
        paths
            .last()
            .is_some_and(|path| path.contains("tv-player-ias-tcl")),
        "the current script was used: {paths:?}"
    );
    // Both scripts are now cached: a second resolve with the downgraded timestamp makes no
    // new request at all.
    let before = seen.lock().unwrap().len();
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "signature_timestamp": 20802,
        "formats": [{"itag": "137", "url": "https://stream.example.invalid/v.mp4?n=abc",
            "mime_type": "video/mp4", "content": "video_only"}]
    });
    let _ = call(json!({"type": "resolve", "config": config, "playback": playback}));
    let paths = seen.lock().unwrap()[before..].to_vec();
    assert!(paths.is_empty(), "the cached scripts were reused: {paths:?}");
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

#[test]
fn resolve_finds_the_other_deployed_player_script_when_the_page_rotates() {
    // The TV page first names player `aaa11111` (downgraded ts 20802, current ts 20802001).
    // Later YouTube rotates the page to `bbb22222` (downgraded ts 20809). A playback whose
    // signature_timestamp is 20809 must solve with `bbb22222`'s downgraded script, not fall
    // back to the page's first script.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let page = Arc::new(Mutex::new(
        r#"<html><script>var x="/s/player/aaa11111/";</script></html>"#.to_string(),
    ));
    let page_for_server = page.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let request = read_request(&mut stream);
            let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
            let (status, body) = if path == "/tv" {
                (200, page_for_server.lock().unwrap().clone())
            } else if path.contains("aaa11111") && path.contains("tv-player-ias-tcl") {
                (200, "var s={signatureTimestamp:20802001};".to_string())
            } else if path.contains("aaa11111") {
                (200, "var s={signatureTimestamp:20802};".to_string())
            } else if path.contains("bbb22222") && path.contains("tv-player-ias-tcl") {
                (200, "var s={signatureTimestamp:20809001};".to_string())
            } else if path.contains("bbb22222") {
                (200, "var s={signatureTimestamp:20809};".to_string())
            } else {
                (404, "none".to_string())
            };
            let text = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(text.as_bytes());
            let _ = stream.flush();
            thread::sleep(std::time::Duration::from_millis(10));
        }
    });
    let base_url = format!("http://{address}");
    let config = json!({"auth_base_url": base_url, "site_base_url": base_url});
    // Fill the cache with the first deployment.
    let first = call(json!({"type": "player_script", "config": config}));
    assert_eq!(first["result"]["player_id"], "aaa11111", "{first}");
    // The page rotates.
    *page.lock().unwrap() =
        r#"<html><script>var x="/s/player/bbb22222/";</script></html>"#.to_string();
    // A playback stamped with the second deployment's timestamp resolves with its script:
    // the fake script cannot solve, so the failure names the script's own exception rather
    // than a missing script, and the script request for bbb22222 was made.
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "signature_timestamp": 20809,
        "formats": [{"itag": "137", "url": "https://stream.example.invalid/v.mp4?n=abc",
            "mime_type": "video/mp4", "content": "video_only"}]
    });
    let answer = call(json!({"type": "resolve", "config": config, "playback": playback}));
    assert_eq!(answer["ok"], false, "{answer}");
    assert!(
        answer["error"]["message"]
            .as_str()
            .unwrap()
            .contains("solver failed"),
        "the 20809 script was chosen: {answer}"
    );
    // The rotated id is now known: asking for the current script by id works.
    let rotated = call(json!({
        "type": "player_script", "config": config, "player_id": "bbb22222"
    }));
    assert_eq!(rotated["ok"], true, "{rotated}");
    assert_eq!(rotated["result"]["signature_timestamp"], 20809);
}

#[test]
fn resolve_bounds_a_core_fetched_script_to_one_second() {
    // A slow TV page: the core's own script fetch for resolve is bounded to one second, so
    // the call returns a clear failure inside the playback budget instead of waiting.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().take(2) {
            let mut stream = stream.unwrap();
            let _ = read_request(&mut stream);
            thread::sleep(std::time::Duration::from_millis(2500));
            let body = TV_PAGE;
            let text = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(text.as_bytes());
            let _ = stream.flush();
        }
    });
    let base_url = format!("http://{address}");
    let config = json!({"auth_base_url": base_url, "site_base_url": base_url});
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "formats": [{"itag": "137", "url": "https://stream.example.invalid/v.mp4?n=abc",
            "mime_type": "video/mp4", "content": "video_only"}]
    });
    let started = std::time::Instant::now();
    let answer = call(json!({"type": "resolve", "config": config, "playback": playback}));
    let elapsed = started.elapsed();
    assert_eq!(answer["ok"], false, "{answer}");
    assert!(
        elapsed < std::time::Duration::from_millis(1800),
        "resolve waited {elapsed:?}: {answer}"
    );
}

#[test]
fn resolve_with_a_zero_timestamp_fetches_each_script_once() {
    // A player answer that carried no timestamp writes `0`; that names no script version, so
    // resolve uses the page's downgraded script without searching every known script.
    let (base_url, seen) = router(vec![
        ("/tv", 200, TV_PAGE.to_string()),
        (
            "/s/player/abc123def/",
            200,
            "var s={signatureTimestamp:20802};".to_string(),
        ),
    ]);
    let config = json!({"auth_base_url": base_url, "site_base_url": base_url});
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "signature_timestamp": 0,
        "formats": [{"itag": "137", "url": "https://stream.example.invalid/v.mp4?n=abc",
            "mime_type": "video/mp4", "content": "video_only"}]
    });
    let answer = call(json!({"type": "resolve", "config": config, "playback": playback}));
    // The fake script cannot solve; the fetch is what is checked.
    assert_eq!(answer["ok"], false, "{answer}");
    let paths = seen.lock().unwrap().clone();
    assert_eq!(
        paths,
        vec![
            "/tv".to_string(),
            "/s/player/abc123def/tv-player-ias.vflset/tv-player-ias.js".to_string()
        ],
        "one page read and one script read: {paths:?}"
    );
}

#[test]
fn resolve_fetches_a_script_named_by_url() {
    let (base_url, seen) = router(vec![(
        "/s/player/abc123def/tv-player-ias-tcl.vflset/tv-player-ias-tcl.js",
        200,
        "var s={signatureTimestamp:20802001};".to_string(),
    )]);
    let config = json!({"auth_base_url": base_url, "site_base_url": base_url});
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "formats": [{"itag": "137", "url": "https://stream.example.invalid/v.mp4?n=abc",
            "mime_type": "video/mp4", "content": "video_only"}]
    });
    let url = format!(
        "{base_url}/s/player/abc123def/tv-player-ias-tcl.vflset/tv-player-ias-tcl.js"
    );
    let answer = call(json!({
        "type": "resolve", "config": config, "playback": playback,
        "script": {"url": url}
    }));
    assert_eq!(answer["ok"], false, "{answer}");
    let paths = seen.lock().unwrap().clone();
    assert_eq!(
        paths,
        vec!["/s/player/abc123def/tv-player-ias-tcl.vflset/tv-player-ias-tcl.js".to_string()],
        "the named script url was fetched, not the TV page: {paths:?}"
    );
    // A url that names no player is invalid input.
    let answer = call(json!({
        "type": "resolve", "config": config, "playback": playback,
        "script": {"url": "https://example.invalid/not-a-script.js"}
    }));
    assert_eq!(answer["error"]["code"], "invalid_input", "{answer}");
}

#[test]
fn concurrent_cold_resolves_fetch_the_page_and_script_once() {
    // Eight cold callers at once: one TV page read and one script download, not eight each.
    // The server is slow enough that the callers overlap.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let recorded = seen.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let request = read_request(&mut stream);
            let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
            recorded.lock().unwrap().push(path.clone());
            thread::sleep(std::time::Duration::from_millis(150));
            let body = if path == "/tv" {
                TV_PAGE.to_string()
            } else if path.starts_with("/s/player/abc123def/") {
                "var s={signatureTimestamp:20802};".to_string()
            } else {
                "none".to_string()
            };
            let text = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(text.as_bytes());
            let _ = stream.flush();
        }
    });
    let base_url = format!("http://{address}");
    let config = json!({"auth_base_url": base_url, "site_base_url": base_url});
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "formats": [{"itag": "137", "url": "https://stream.example.invalid/v.mp4?n=abc",
            "mime_type": "video/mp4", "content": "video_only"}]
    });
    let handles = (0..8)
        .map(|_| {
            let config = config.clone();
            let playback = playback.clone();
            thread::spawn(move || {
                call(json!({"type": "resolve", "config": config, "playback": playback}))
            })
        })
        .collect::<Vec<_>>();
    for handle in handles {
        let answer = handle.join().unwrap();
        // The fake script cannot solve; every caller got the same answer and no caller failed
        // on the fetch.
        assert_eq!(answer["error"]["code"], "invalid_response", "{answer}");
    }
    let paths = seen.lock().unwrap().clone();
    let page_reads = paths.iter().filter(|path| *path == "/tv").count();
    let script_reads = paths.iter().filter(|path| path.starts_with("/s/player/")).count();
    assert_eq!(page_reads, 1, "one TV page read: {paths:?}");
    assert_eq!(script_reads, 1, "one script download: {paths:?}");
}
