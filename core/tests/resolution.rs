use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use youtube_tv_core::ffi::{yttv_control_call, yttv_player_call, yttv_string_free};
use youtube_tv_core::innertube;

fn call(request: Value) -> Value {
    let player = matches!(
        request["type"].as_str(),
        Some("player" | "parse_player" | "n_parameters" | "replace_n" | "hls_master" | "resolve" | "probe")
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

fn player_answer() -> Value {
    json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "v1", "lengthSeconds": "60", "title": "A video"},
        "streamingData": {
            "hlsManifestUrl": "https://manifest.example.invalid/api/manifest/expire/1800000000/n/pathchallenge/abc.m3u8",
            "formats": [{
                "itag": 18,
                "mimeType": "video/mp4; codecs=\"avc1.42001E\"",
                "url": "https://stream.example.invalid/v.mp4?n=first&n=second&expire=1800000100"
            }],
            "adaptiveFormats": [
                {
                    "itag": 137,
                    "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                    "width": 1920, "height": 1080,
                    "signatureCipher": "s=cipherSig&sp=sig&url=https%3A%2F%2Fstream.example.invalid%2Fv137.mp4%3Fn%3Dcipherchallenge%26expire%3D1800000200"
                },
                {
                    "itag": 140,
                    "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                    "url": "https://stream.example.invalid/a.m4a?expire=1800000050",
                    "initRange": {"start": "0", "end": "599"},
                    "indexRange": {"start": "600", "end": "900"},
                    "contentLength": "500000"
                }
            ]
        }
    })
}

#[test]
fn path_style_challenges_and_expiry_are_read_and_replaced() {
    let playback = innertube::parse_player(&player_answer()).unwrap();
    let n = innertube::n_parameters(&playback);
    assert!(n.contains(&"pathchallenge".to_string()), "{n:?}");
    assert!(n.contains(&"first".to_string()), "{n:?}");
    assert!(n.contains(&"second".to_string()), "{n:?}");
    assert!(n.contains(&"cipherchallenge".to_string()), "{n:?}");
    // The earliest expiry is in the format URL, not only the query-form ones.
    assert_eq!(playback.expires_at, Some(1_800_000_000));
    let cipher = playback
        .formats
        .iter()
        .find(|format| format.itag == "137")
        .unwrap();
    assert_eq!(cipher.expires_at, Some(1_800_000_200));
    let hls = playback.hls_manifest_url.as_deref().unwrap();
    assert!(hls.contains("expire/1800000000/"));
}

#[test]
fn resolve_applies_solved_n_and_signatures_and_reports_what_is_left() {
    let playback = innertube::parse_player(&player_answer()).unwrap();
    let before = playback.challenges();
    assert_eq!(before.len(), 3, "{before:?}");
    let cipher_challenge = before
        .iter()
        .find(|challenge| challenge.itag == "137")
        .unwrap();
    let signature = cipher_challenge.signature.as_ref().unwrap();
    assert_eq!(signature.sp, "sig");
    assert_eq!(signature.s, "cipherSig");

    let n = BTreeMap::from([
        ("pathchallenge".to_string(), "solved path".to_string()),
        ("first".to_string(), "s1".to_string()),
        ("second".to_string(), "s2".to_string()),
        ("cipherchallenge".to_string(), "sc".to_string()),
    ]);
    let signatures = BTreeMap::from([("cipherSig".to_string(), "SIG+1".to_string())]);
    let answer = call(json!({
        "type": "resolve",
        "playback": playback,
        "n": n,
        "signatures": signatures
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    let resolved: innertube::Playback =
        serde_json::from_value(answer["result"]["playback"].clone()).unwrap();
    assert_eq!(answer["result"]["unresolved"], json!([]));
    // A partial solution names exactly what is left.
    let partial = call(json!({
        "type": "resolve",
        "playback": playback,
        "n": {"pathchallenge": "x"},
        "fetch": false
    }));
    let unresolved = partial["result"]["unresolved"].as_array().unwrap();
    assert_eq!(unresolved.len(), 2, "{unresolved:?}");
    assert!(
        unresolved
            .iter()
            .any(|item| item["itag"] == "137" && item["signature"]["s"] == "cipherSig")
    );
    let hls = resolved.hls_manifest_url.unwrap();
    assert!(hls.contains("n/solved%20path/"), "{hls}");
    assert!(!hls.contains("pathchallenge"));
    let format = |itag: &str| {
        resolved
            .formats
            .iter()
            .find(|format| format.itag == itag)
            .unwrap()
    };
    let video = format("18");
    let url = video.url.as_deref().unwrap();
    assert!(url.contains("n=s1") && url.contains("n=s2"), "{url}");
    assert!(
        !url.contains("n=first") && !url.contains("n=second"),
        "{url}"
    );
    let cipher = format("137");
    let url = cipher.url.as_deref().unwrap();
    assert!(url.contains("n=sc"), "{url}");
    assert!(url.contains("sig=SIG%2B1"), "{url}");
    assert!(!url.contains("n=cipherchallenge"));
    assert_eq!(cipher.expires_at, Some(1_800_000_200));
    assert_eq!(resolved.expires_at, Some(1_800_000_000));
}

#[test]
fn relative_expiry_counts_from_the_player_answer_not_the_parse() {
    let mut answer = player_answer();
    answer["streamingData"] =
        json!({"formats": [], "adaptiveFormats": [], "expiresInSeconds": 500});
    let mut first = innertube::parse_player(&answer).unwrap();
    let base = 1_800_000_000_u64;
    answer["received_at"] = json!(base);
    let parsed = innertube::parse_player(&answer).unwrap();
    assert_eq!(parsed.expires_at, Some(base + 380));
    // A playback stamped by `player` keeps that stamp when reparsed later.
    first.received_at = Some(base);
    let reparsed: innertube::Playback =
        serde_json::from_value(serde_json::to_value(&first).unwrap()).unwrap();
    assert_eq!(reparsed.received_at, Some(base));
}

#[test]
fn player_returns_typed_playback_and_challenges_beside_the_raw_fields() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let answer = player_answer();
    thread::spawn(move || {
        let responses = vec![
            json!({"responseContext": {"visitorData": "typed-visitor"}}),
            answer,
        ];
        for response in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 4096];
            loop {
                let count = stream.read(&mut buffer).unwrap();
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let body = response.to_string();
            let text = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(text.as_bytes()).unwrap();
        }
    });
    let base_url = format!("http://{address}");
    let answer = call(json!({
        "type": "player",
        "config": {"auth_base_url": base_url, "site_base_url": base_url},
        "video_id": "v1"
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    let result = &answer["result"];
    // The raw player fields are still there for existing hosts.
    assert!(result["streamingData"]["hlsManifestUrl"].as_str().is_some());
    assert_eq!(result["playabilityStatus"]["status"], "OK");
    // The typed model and the challenge list are additive.
    assert_eq!(result["playback"]["video_id"], "v1");
    assert_eq!(result["playback"]["title"], "A video");
    assert_eq!(result["playback"]["formats"].as_array().unwrap().len(), 3);
    assert!(result["received_at"].as_u64().is_some());
    let challenges = result["challenges"].as_array().unwrap();
    assert_eq!(challenges.len(), 3, "{challenges:?}");
    let cipher = challenges
        .iter()
        .find(|challenge| challenge["itag"] == "137")
        .unwrap();
    assert_eq!(cipher["signature"]["s"], "cipherSig");
    assert_eq!(cipher["n"][0], "cipherchallenge");
    let hls = challenges
        .iter()
        .find(|challenge| challenge["itag"] == "hls")
        .unwrap();
    assert_eq!(hls["n"][0], "pathchallenge");
}

#[test]
fn resolve_keeps_every_other_query_byte_of_a_signed_in_tv_address() {
    // A signed-in TVHTML5 answer: direct addresses with an `n` and other parameters whose
    // encoding is part of what YouTube signed.
    let answer = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "v1", "lengthSeconds": "60", "title": "Signed in"},
        "streamingData": {
            "adaptiveFormats": [
                {
                    "itag": 137,
                    "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                    "width": 1920, "height": 1080,
                    "url": "https://rr1.example.invalid/videoplayback?expire=1800000000&fexp=24001373%2C24007246&n=directchallenge&sig=AbC%2BdE%3D&lsparams=mh%2Cmm&mh=1",
                    "initRange": {"start": "0", "end": "699"},
                    "indexRange": {"start": "700", "end": "1200"},
                    "contentLength": "50000000"
                },
                {
                    "itag": 140,
                    "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                    "url": "https://rr1.example.invalid/videoplayback?expire=1800000000&fexp=24001373%2C24007246&n=directchallenge&sig=XyZ%3D&mh=1",
                    "initRange": {"start": "0", "end": "599"},
                    "indexRange": {"start": "600", "end": "900"},
                    "contentLength": "5000000"
                }
            ]
        }
    });
    let playback = innertube::parse_player(&answer).unwrap();
    assert_eq!(
        playback.challenges()[0].n,
        vec!["directchallenge".to_string()]
    );
    let n = BTreeMap::from([("directchallenge".to_string(), "solved-value".to_string())]);
    let resolved = playback.resolve(&n, &BTreeMap::new());
    for format in &resolved.formats {
        let url = format.url.as_deref().unwrap();
        assert!(url.contains("n=solved-value"), "{url}");
        assert!(url.contains("fexp=24001373%2C24007246"), "{url}");
        assert!(
            url.contains("sig=AbC%2BdE%3D") || url.contains("sig=XyZ%3D"),
            "{url}"
        );
        assert!(
            url.contains("lsparams=mh%2Cmm") || !url.contains("lsparams"),
            "{url}"
        );
        assert!(url.contains("expire=1800000000"), "{url}");
        assert_eq!(resolved.challenges()[0].n, vec!["solved-value".to_string()]);
    }
}

#[test]
fn probe_checks_only_the_chosen_asset() {
    // A server that would answer 200 for anything; the probe must make exactly one request,
    // for the chosen asset, with a small Range and the answer's request headers.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for status in [206u16, 403u16, 200u16, 200u16] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut bytes = [0u8; 4096];
            use std::io::{Read, Write};
            let count = stream.read(&mut bytes).unwrap();
            sender
                .send(String::from_utf8_lossy(&bytes[..count]).to_string())
                .unwrap();
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbody"
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    let base = format!("http://{address}");
    let playback = json!({
        "video_id": "v1",
        "duration_seconds": 60.0,
        "watchtime_url": null,
        "request_headers": {"User-Agent": "TestAgent/1"},
        "formats": [
            {"itag": "137", "content": "video_only", "mime_type": "video/mp4", "url": format!("{base}/v137"),
             "width": 1920, "height": 1080, "fps": 30.0, "bitrate": 5000000,
             "init_range": "0-699", "index_range": "700-1200", "content_length": 50000000},
            {"itag": "140", "content": "audio_only", "mime_type": "audio/mp4", "url": format!("{base}/a140"),
             "bitrate": 128000, "init_range": "0-599", "index_range": "600-900", "content_length": 5000000},
            {"itag": "18", "content": "progressive", "mime_type": "video/mp4", "url": format!("{base}/v18")}
        ]
    });
    // The master lists the generated streams with their itags and the max height/FPS.
    let master = call(json!({"type": "hls_master", "playback": playback}));
    assert_eq!(master["ok"], true, "{master}");
    assert_eq!(master["result"]["max_height"], 1080);
    assert_eq!(master["result"]["max_fps"], 30.0);
    let media = master["result"]["media"].as_array().unwrap();
    assert!(media.iter().any(|m| m["kind"] == "video" && m["itag"] == "137" && m["format_index"] == 0));
    assert!(media.iter().any(|m| m["kind"] == "audio" && m["itag"] == "140" && m["format_index"] == 1));
    assert!(media.iter().all(|m| m["url"].is_string()));

    // The probe opens the generated master's first video rendition, and only it.
    let probed = call(json!({"type": "probe", "playback": playback}));
    assert_eq!(probed["ok"], true, "{probed}");
    assert_eq!(probed["result"]["served"], true);
    assert_eq!(probed["result"]["kind"], "generated_hls_video");
    assert_eq!(probed["result"]["itag"], "137");
    assert_eq!(probed["result"]["status"], 206);
    assert_eq!(probed["result"]["checked"].as_array().unwrap().len(), 1);
    let request = receiver.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert!(request.starts_with("GET /v137"), "{request}");
    assert!(request.contains("Range: bytes=0-1023"), "{request}");
    assert!(request.contains("User-Agent: TestAgent/1"), "{request}");

    // A refused video is not papered over by an audio or progressive stream that would answer:
    // the probe checks one address and reports its refusal.
    let refused = call(json!({"type": "probe", "playback": playback, "retry_ms": 0}));
    assert_eq!(refused["ok"], true, "{refused}");
    assert_eq!(refused["result"]["served"], false);
    assert_eq!(refused["result"]["kind"], "generated_hls_video");
    assert_eq!(refused["result"]["status"], 403);
    assert_eq!(refused["result"]["checked"].as_array().unwrap().len(), 1);
    let request = receiver.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert!(request.starts_with("GET /v137"), "{request}");

    // An existing HLS manifest is the asset the player opens, so it is the one checked.
    let with_manifest = json!({
        "video_id": "v1",
        "duration_seconds": 60.0,
        "watchtime_url": null,
        "hls_manifest_url": format!("{base}/master.m3u8"),
        "formats": [
            {"itag": "137", "content": "video_only", "mime_type": "video/mp4", "url": format!("{base}/v137"),
             "width": 1920, "height": 1080, "init_range": "0-699", "index_range": "700-1200", "content_length": 50000000},
            {"itag": "140", "content": "audio_only", "mime_type": "audio/mp4", "url": format!("{base}/a140"),
             "init_range": "0-599", "index_range": "600-900", "content_length": 5000000}
        ]
    });
    let chosen = call(json!({"type": "probe", "playback": with_manifest}));
    assert_eq!(chosen["ok"], true, "{chosen}");
    assert_eq!(chosen["result"]["kind"], "hls_manifest");

    // A video excluded by the master (no index range) is never checked; the last progressive
    // stream is the chosen asset when there is no manifest.
    let excluded = json!({
        "video_id": "v1",
        "duration_seconds": 60.0,
        "watchtime_url": null,
        "formats": [
            {"itag": "137", "content": "video_only", "mime_type": "video/mp4", "url": format!("{base}/v137"),
             "width": 1920, "height": 1080, "init_range": "0-699", "content_length": 50000000},
            {"itag": "140", "content": "audio_only", "mime_type": "audio/mp4", "url": format!("{base}/a140"),
             "init_range": "0-599", "index_range": "600-900", "content_length": 5000000},
            {"itag": "18", "content": "progressive", "mime_type": "video/mp4", "url": format!("{base}/v18")}
        ]
    });
    let chosen = call(json!({"type": "probe", "playback": excluded}));
    assert_eq!(chosen["ok"], true, "{chosen}");
    assert_eq!(chosen["result"]["kind"], "progressive");
    assert_eq!(chosen["result"]["itag"], "18");

    // No address at all is not served, with nothing checked.
    let empty = call(json!({"type": "probe", "playback": {"video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null, "formats": []}}));
    assert_eq!(empty["ok"], true, "{empty}");
    assert_eq!(empty["result"]["served"], false);
    assert_eq!(empty["result"]["checked"].as_array().unwrap().len(), 0);
}

#[test]
fn probe_reports_a_refused_address_without_failing() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut bytes = [0u8; 4096];
        use std::io::{Read, Write};
        let _ = stream.read(&mut bytes).unwrap();
        let response = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        stream.write_all(response.as_bytes()).unwrap();
    });
    let playback = json!({
        "video_id": "v1",
        "duration_seconds": 60.0,
        "watchtime_url": null,
        "formats": [
            {"itag": "18", "content": "progressive", "mime_type": "video/mp4", "url": format!("http://{address}/v18")}
        ]
    });
    let probed = call(json!({"type": "probe", "playback": playback, "retry_ms": 0}));
    assert_eq!(probed["ok"], true, "{probed}");
    assert_eq!(probed["result"]["served"], false);
    assert_eq!(probed["result"]["status"], 403);
    assert_eq!(probed["result"]["checked"].as_array().unwrap().len(), 1);
    assert_eq!(probed["result"]["checked"][0]["status"], 403);
}

#[test]
fn probe_retries_a_403_on_the_same_address_until_it_is_served() {
    // The first two answers are 403 (a fresh address not yet live), the third is 206.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for status in [403u16, 403u16, 206u16] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut bytes = [0u8; 4096];
            use std::io::{Read, Write};
            let count = stream.read(&mut bytes).unwrap();
            sender
                .send(String::from_utf8_lossy(&bytes[..count]).to_string())
                .unwrap();
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbody"
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    let playback = json!({
        "video_id": "v1",
        "duration_seconds": 60.0,
        "watchtime_url": null,
        "formats": [
            {"itag": "18", "content": "progressive", "mime_type": "video/mp4", "url": format!("http://{address}/v18")}
        ]
    });
    let probed = call(json!({"type": "probe", "playback": playback, "retry_ms": 3000}));
    assert_eq!(probed["ok"], true, "{probed}");
    assert_eq!(probed["result"]["served"], true, "{probed}");
    assert_eq!(probed["result"]["status"], 206);
    assert_eq!(probed["result"]["attempts"], 3);
    // Every attempt asked for the same address.
    for _ in 0..3 {
        let request = receiver.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert!(request.starts_with("GET /v18"), "{request}");
    }

    // A 404 is final at once (one attempt).
    for status in [404u16] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut bytes = [0u8; 4096];
            use std::io::{Read, Write};
            let count = stream.read(&mut bytes).unwrap();
            sender
                .send(String::from_utf8_lossy(&bytes[..count]).to_string())
                .unwrap();
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        let playback = json!({"video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
            "formats": [{"itag": "18", "content": "progressive", "mime_type": "video/mp4", "url": format!("http://{address}/v18")}]});
        let probed = call(json!({"type": "probe", "playback": playback, "retry_ms": 3000}));
        assert_eq!(probed["ok"], true, "{probed}");
        assert_eq!(probed["result"]["served"], false);
        assert_eq!(probed["result"]["status"], status);
        assert_eq!(probed["result"]["attempts"], 1);
        let _ = receiver.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    }

    // A 403 that never clears is reported unserved after the wait.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..10 {
            let Ok((mut stream, _)) = listener.accept() else { break };
            let mut bytes = [0u8; 4096];
            let _ = stream.read(&mut bytes);
            let response = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let playback = json!({"video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "formats": [{"itag": "18", "content": "progressive", "mime_type": "video/mp4", "url": format!("http://{address}/v18")}]});
    let started = std::time::Instant::now();
    let probed = call(json!({"type": "probe", "playback": playback, "retry_ms": 600}));
    assert_eq!(probed["ok"], true, "{probed}");
    assert_eq!(probed["result"]["served"], false);
    assert_eq!(probed["result"]["status"], 403);
    assert!(probed["result"]["attempts"].as_u64().unwrap() >= 2, "{probed}");
    assert!(started.elapsed() >= std::time::Duration::from_millis(500), "{probed}");
}

#[test]
fn probe_preserves_a_transport_error() {
    // A port with no listener: the probe reports the transport failure instead of served:false.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let playback = json!({
        "video_id": "v1",
        "duration_seconds": 60.0,
        "watchtime_url": null,
        "formats": [
            {"itag": "18", "content": "progressive", "mime_type": "video/mp4", "url": format!("http://{address}/v18")}
        ]
    });
    let probed = call(json!({"type": "probe", "playback": playback}));
    assert_eq!(probed["ok"], false, "{probed}");
    assert_eq!(probed["error"]["code"], "network", "{probed}");
}

#[test]
fn the_typed_resolve_returns_final_addresses_without_the_c_interface() {
    use youtube_tv_core::resolve::{ResolveOptions, resolve};
    let config = youtube_tv_core::auth::Config::default();
    let playback = innertube::parse_player_with_id(&player_answer(), Some("v1")).unwrap();
    let mut options = ResolveOptions {
        fetch: false,
        ..Default::default()
    };
    options.n.insert("first".into(), "solved1".into());
    options.n.insert("second".into(), "solved2".into());
    options.n.insert("cipherchallenge".into(), "solved3".into());
    options.n.insert("pathchallenge".into(), "solved4".into());
    options.signatures.insert("cipherSig".into(), "SIG".into());
    let resolved = resolve(&config, &playback, options).unwrap();
    assert!(resolved.unresolved.is_empty(), "{:?}", resolved.unresolved);
    let url = resolved.playback.formats[0].url.as_deref().unwrap();
    assert!(url.contains("n=solved1") && url.contains("n=solved2"), "{url}");
    let cipher_url = resolved.playback.formats[1].url.as_deref().unwrap();
    assert!(cipher_url.contains("n=solved3") && cipher_url.contains("sig=SIG"), "{cipher_url}");
    let manifest = resolved.playback.hls_manifest_url.as_deref().unwrap();
    assert!(manifest.contains("/n/solved4/"), "{manifest}");
}

#[test]
fn probe_keeps_a_known_refusal_when_a_retry_times_out() {
    // The first answer is 403; the retry never answers (it stalls past the window). The
    // probe reports the known 403 as served:false instead of a network error.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut stream, _) = listener.accept().unwrap();
        let mut bytes = [0u8; 4096];
        let _ = stream.read(&mut bytes);
        let response = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(response.as_bytes());
        let (mut stream, _) = listener.accept().unwrap();
        let _ = stream.read(&mut bytes);
        // Never answer the retry.
        std::thread::sleep(std::time::Duration::from_millis(2500));
    });
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "formats": [{"itag": "18", "content": "progressive", "mime_type": "video/mp4", "url": format!("http://{address}/v18")}]
    });
    let probed = call(json!({"type": "probe", "playback": playback, "retry_ms": 700}));
    assert_eq!(probed["ok"], true, "{probed}");
    assert_eq!(probed["result"]["served"], false, "{probed}");
    assert_eq!(probed["result"]["status"], 403, "{probed}");
    assert_eq!(probed["result"]["attempts"], 2, "{probed}");
}

#[test]
fn probe_honours_retry_after_and_does_not_retry_when_it_cannot_fit() {
    // A 429 with Retry-After: 30 and a 300 ms window: the delay does not fit, so the
    // refusal stands after one attempt instead of retrying every 700 ms.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener.accept() else { break };
            let mut bytes = [0u8; 4096];
            let count = stream.read(&mut bytes).unwrap();
            sender.send(String::from_utf8_lossy(&bytes[..count]).to_string()).unwrap();
            let response = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 30\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "formats": [{"itag": "18", "content": "progressive", "mime_type": "video/mp4", "url": format!("http://{address}/v18")}]
    });
    let started = std::time::Instant::now();
    let probed = call(json!({"type": "probe", "playback": playback, "retry_ms": 300}));
    assert_eq!(probed["ok"], true, "{probed}");
    assert_eq!(probed["result"]["served"], false, "{probed}");
    assert_eq!(probed["result"]["status"], 429, "{probed}");
    assert_eq!(probed["result"]["attempts"], 1, "{probed}");
    assert!(started.elapsed() < std::time::Duration::from_millis(250), "{:?}", started.elapsed());
    let _ = receiver.recv_timeout(std::time::Duration::from_millis(50));

    // With a window that fits Retry-After: 1, the retry waits about a second and succeeds.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for status in ["429 Too Many Requests\r\nRetry-After: 1", "206 Partial Content"] {
            let Ok((mut stream, _)) = listener.accept() else { break };
            let mut bytes = [0u8; 4096];
            let count = stream.read(&mut bytes).unwrap();
            sender.send(String::from_utf8_lossy(&bytes[..count]).to_string()).unwrap();
            let response = format!("HTTP/1.1 {status}\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbody");
            let _ = stream.write_all(response.as_bytes());
        }
    });
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "formats": [{"itag": "18", "content": "progressive", "mime_type": "video/mp4", "url": format!("http://{address}/v18")}]
    });
    let started = std::time::Instant::now();
    let probed = call(json!({"type": "probe", "playback": playback, "retry_ms": 3000}));
    assert_eq!(probed["ok"], true, "{probed}");
    assert_eq!(probed["result"]["served"], true, "{probed}");
    assert_eq!(probed["result"]["attempts"], 2, "{probed}");
    let first = receiver.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
    let _ = first;
    assert!(started.elapsed() >= std::time::Duration::from_millis(900), "{:?}", started.elapsed());
}

#[test]
fn a_probe_transport_error_does_not_carry_the_media_address() {
    // A refused port: the transport failure names no media address.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let url = format!("http://{address}/secret-path/v18?signature=abc");
    let playback = json!({
        "video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "formats": [{"itag": "18", "content": "progressive", "mime_type": "video/mp4", "url": url}]
    });
    let probed = call(json!({"type": "probe", "playback": playback}));
    assert_eq!(probed["ok"], false, "{probed}");
    let message = probed["error"]["message"].as_str().unwrap();
    assert!(!message.contains("secret-path"), "{message}");
    assert!(!message.contains(&address.to_string()), "{message}");
    assert!(!message.contains("signature=abc"), "{message}");
}

#[test]
fn an_unsolved_cipher_keeps_its_cipher_for_a_later_resolve() {
    // A ciphered format resolved without its signature: the promoted url carries the solved
    // n and no signature, and the format keeps its cipher so a second resolve with the
    // signature completes it.
    let playback = innertube::parse_player(&player_answer()).unwrap();
    let n = BTreeMap::from([("cipherchallenge".to_string(), "sc".to_string())]);
    let partial = playback.resolve(&n, &BTreeMap::new());
    let format = partial
        .formats
        .iter()
        .find(|format| format.itag == "137")
        .unwrap();
    let url = format.url.as_deref().unwrap();
    assert!(url.contains("n=sc") && !url.contains("sig="), "{url}");
    let cipher = format.cipher.as_ref().expect("the pending cipher is kept");
    assert_eq!(cipher.s.as_deref(), Some("cipherSig"));
    assert_eq!(partial.challenges().iter().filter(|c| c.itag == "137").count(), 1);

    let signatures = BTreeMap::from([("cipherSig".to_string(), "SIG+1".to_string())]);
    let final_playback = partial.resolve(&n, &signatures);
    let format = final_playback
        .formats
        .iter()
        .find(|format| format.itag == "137")
        .unwrap();
    let url = format.url.as_deref().unwrap();
    assert!(url.contains("n=sc") && url.contains("sig=SIG%2B1"), "{url}");
    assert!(format.cipher.is_none(), "a solved cipher is not left behind");
}

#[test]
fn a_signature_is_inserted_before_the_fragment() {
    let url = youtube_tv_core::urls::append_signature(
        "https://stream.example.invalid/v.mp4?expire=1#frag",
        Some("sig"),
        "SIG+1",
    );
    assert_eq!(
        url,
        "https://stream.example.invalid/v.mp4?expire=1&sig=SIG%2B1#frag"
    );
    let url = youtube_tv_core::urls::append_signature("https://stream.example.invalid/v.mp4#frag", None, "S");
    assert_eq!(url, "https://stream.example.invalid/v.mp4?signature=S#frag");
}
