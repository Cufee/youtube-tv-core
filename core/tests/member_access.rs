use serde_json::{Value, json};
use std::ffi::{CStr, CString};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;
use youtube_tv_core::ffi::{yttv_control_call, yttv_player_call, yttv_string_free};

const VIDEO: &str = "ab-CD_12345";

fn request(base: &str) -> Value {
    json!({
        "type": "member_access", "video_id": VIDEO, "signature_timestamp": 20802,
        "credential": {"access_token": "fixture", "page_id":"page", "expires_at":1_900_000_000},
        "config": {"auth_base_url": base, "proxy_url":"http://127.0.0.1:1"},
        "timeout_ms": 2000
    })
}

fn call(request: Value, control: bool) -> Value {
    let input = CString::new(request.to_string()).unwrap();
    let api = if control {
        yttv_control_call
    } else {
        yttv_player_call
    };
    let answer = unsafe { api(input.as_ptr()) };
    assert!(!answer.is_null());
    let result = unsafe { serde_json::from_slice(CStr::from_ptr(answer).to_bytes()) };
    unsafe { yttv_string_free(answer) };
    result.unwrap()
}

// One connection only. A guest fallback, script fetch or media request cannot complete here.
fn check(status: u16, body: Value) -> Value {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let input = request(&format!("http://{}", listener.local_addr().unwrap()));
    let (accepted, connection) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        accepted.send(()).unwrap();
        drop(listener);
        let mut reader = BufReader::new(&mut stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
        }
        assert_eq!(
            headers.lines().next().unwrap(),
            "POST /youtubei/v1/player?prettyPrint=false&fields=playabilityStatus/status,videoDetails/videoId HTTP/1.1"
        );
        let header = |key: &str| {
            headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .unwrap()
                .1
                .trim()
        };
        assert_eq!(header("Authorization"), "Bearer fixture");
        assert_eq!(header("X-Goog-Pageid"), "page");
        assert_eq!(header("User-Agent"), youtube_tv_core::USER_AGENT);
        assert_eq!(header("Referer"), "https://www.youtube.com/tv");
        assert_eq!(
            header("X-YouTube-Client-Name"),
            youtube_tv_core::CLIENT_NUMBER
        );
        let mut payload = vec![0; header("Content-Length").parse().unwrap()];
        reader.read_exact(&mut payload).unwrap();
        let payload: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(payload["videoId"], VIDEO);
        let client = &payload["context"]["client"];
        assert_eq!(client["clientName"], "TVHTML5");
        assert_eq!(client["clientVersion"], header("X-YouTube-Client-Version"));
        assert!(header("X-YouTube-Client-Version").starts_with("7."));
        assert_eq!(
            payload["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"],
            20802
        );
        let text = body.to_string();
        write!(stream, "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",text.len()).unwrap();
    });
    let result = call(input, true);
    connection.try_recv().expect("Expected a player request");
    server.join().unwrap();
    result
}

#[test]
fn reports_only_the_signed_in_verdict() {
    let allowed = check(
        200,
        json!({
            "playabilityStatus":{"status":"OK"},"videoDetails":{"videoId":VIDEO},
            "streamingData":{"hlsManifestUrl":"http://127.0.0.1:1/never-open"},
            "playbackTracking":{"private":"ignored"}
        }),
    );
    assert_eq!(allowed, json!({"ok":true,"result":{"allowed":true}}));
    for status in ["UNPLAYABLE", "LOGIN_REQUIRED"] {
        let denied = check(200, json!({"playabilityStatus":{"status":status}}));
        assert_eq!(denied, json!({"ok":true,"result":{"allowed":false}}));
    }
}

#[test]
fn incomplete_or_mismatched_answers_are_errors() {
    for body in [
        json!({}),
        json!({"playabilityStatus":{"status":"OK"}}),
        json!({"playabilityStatus":{"status":"OK"},"videoDetails":{"videoId":"other123456"}}),
        json!({"playabilityStatus":{"status":"UNPLAYABLE"},"videoDetails":{"videoId":"other123456"}}),
        json!({"playabilityStatus":{"status":""},"videoDetails":{"videoId":VIDEO}}),
        json!({"playabilityStatus":{"status":"UNKNOWN"},"videoDetails":{"videoId":VIDEO}}),
    ] {
        assert_eq!(check(200, body)["error"]["code"], "invalid_response");
    }
}

#[test]
fn credential_and_transport_refusals_are_not_membership_verdicts() {
    for (status, code) in [
        (401, "auth_required"),
        (403, "request_failed"),
        (429, "request_failed"),
        (200, "request_failed"),
    ] {
        let failure = check(status, json!({"error":{"message":"refused"}}));
        assert_eq!(failure["error"]["code"], code);
        assert_eq!(failure["error"]["status"], status);
        assert!(failure.get("result").is_none());
    }
}

#[test]
fn requires_control_surface_credential_and_video_id_before_any_request() {
    let input = request("http://127.0.0.1:1");
    assert_eq!(call(input.clone(), false)["error"]["code"], "invalid_input");
    let mut missing = input.clone();
    missing.as_object_mut().unwrap().remove("credential");
    assert_eq!(call(missing, true)["error"]["code"], "auth_required");
    let mut empty = input.clone();
    empty["credential"]["access_token"] = json!("");
    assert_eq!(call(empty, true)["error"]["code"], "auth_required");
    let mut invalid_timestamp = input.clone();
    invalid_timestamp["signature_timestamp"] = json!(0);
    assert_eq!(
        call(invalid_timestamp, true)["error"]["code"],
        "invalid_input"
    );
    for id in [json!(null), json!("too-short"), json!("ab/CD_12345")] {
        let mut bad = input.clone();
        bad["video_id"] = id;
        assert_eq!(call(bad, true)["error"]["code"], "invalid_input");
    }
}
