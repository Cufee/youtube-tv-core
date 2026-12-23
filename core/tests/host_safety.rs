use serde_json::{Value, json};
use std::ffi::{CStr, CString};
use youtube_tv_core::chapters::Storyboard;
use youtube_tv_core::ffi::{yttv_control_call, yttv_player_call, yttv_string_free};
use youtube_tv_core::hls;
use youtube_tv_core::innertube;
use youtube_tv_core::playback::timestamp;

fn call(request: Value) -> Value {
    let player = matches!(
        request["type"].as_str(),
        Some("player" | "parse_player" | "n_parameters" | "replace_n" | "hls_master")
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

fn hls_playback(index_end: i64, duration: f64) -> innertube::Playback {
    serde_json::from_value(json!({
        "video_id": "v1",
        "duration_seconds": duration,
        "formats": [
            {"itag": "401", "url": "https://stream.example.invalid/v.mp4", "mime_type": "video/mp4",
             "content": "video_only", "init_range": "0-699", "index_range": format!("700-{index_end}"),
             "content_length": 1_000_000},
            {"itag": "140", "url": "https://stream.example.invalid/a.mp4", "mime_type": "audio/mp4",
             "content": "audio_only", "init_range": "0-599", "index_range": "600-900",
             "content_length": 10_000}
        ]
    }))
    .unwrap()
}

#[test]
fn extreme_ranges_and_dates_do_not_panic_or_wrap() {
    assert!(hls::master(&hls_playback(i64::MAX, 60.0)).is_err());
    assert!(hls::master(&hls_playback(900, f64::NAN)).is_err());
    assert_eq!(timestamp(Some("9223372036854775807-01-01T00:00:00Z")), None);
    assert_eq!(timestamp(Some("2025-02-30T12:00:00+00:00")), None);
    assert_eq!(timestamp(Some("2025-01-01T12:00:00+bogus")), None);
    let board = Storyboard {
        level: 0,
        duration_seconds: 60.0,
        interval_seconds: 1.0,
        count: 10,
        width: i64::MAX,
        height: 2,
        columns: 2,
        rows: 1,
        sheets: vec!["https://i.ytimg.com/s.jpg".into()],
    };
    assert!(board.thumbnail_at(5.0).is_none());
}

#[test]
fn host_mistakes_are_invalid_input_not_youtube_failures() {
    for request in [
        json!({"type": "replace_n", "playback": {"video_id": "v1", "formats": [], "watchtime_url": null}}),
        json!({"type": "credential_validate", "credential": {"expires_at": 1}}),
        json!({"type": "n_parameters", "playback": {}}),
        json!({"type": "watch_report", "credential": {"access_token": "a", "expires_at": 1}, "report": {"kind": "started"}}),
        json!({"type": "hls_master", "playback": {"video_id": "v1"}}),
    ] {
        let answer = call(request.clone());
        assert_eq!(answer["ok"], false, "{request}");
        assert_eq!(
            answer["error"]["code"], "invalid_input",
            "{request}: {answer}"
        );
    }
    let malformed = call(json!({"type": "player", "video_id": "v1", "config": "nope"}));
    assert_eq!(malformed["error"]["code"], "invalid_input");
}

#[test]
fn long_upstream_error_bodies_are_truncated() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0; 4096];
        let _ = stream.read(&mut buffer);
        let body = "<html>".to_string() + &"x".repeat(5_000_000) + "</html>";
        let response = format!(
            "HTTP/1.1 429 Too Many Requests\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
        // Let the client read the answer before the connection closes.
        thread::sleep(std::time::Duration::from_millis(50));
    });
    let answer = call(json!({
        "type": "player",
        "config": {"auth_base_url": format!("http://{address}"), "site_base_url": format!("http://{address}")},
        "video_id": "v1"
    }));
    assert_eq!(answer["error"]["code"], "request_failed");
    assert_eq!(answer["error"]["status"], 429);
    let message = answer["error"]["message"].as_str().unwrap();
    assert!(
        message.chars().count() <= 400,
        "{} chars",
        message.chars().count()
    );
    assert!(message.ends_with("…"));
}
