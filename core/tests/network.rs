use serde_json::{Value, json};
use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};
use youtube_tv_core::ffi::{yttv_control_call, yttv_player_call, yttv_string_free};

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

fn config(base_url: &str) -> Value {
    json!({"auth_base_url": base_url, "site_base_url": base_url})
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

fn json_response(body: &Value) -> String {
    let body = body.to_string();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// One listener that keeps its connections open: every request on a connection is answered
/// from `answers`, and the second request on the first connection is left unanswered.
fn keep_alive_server(answers: Vec<Value>) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        for answer in answers {
            let request = read_request(&mut stream);
            sender.send(request).unwrap();
            stream.write_all(json_response(&answer).as_bytes()).unwrap();
        }
        let request = read_request(&mut stream);
        sender.send(request).unwrap();
        // The next answer never arrives on the reused connection.
        thread::sleep(Duration::from_secs(5));
    });
    (format!("http://{address}"), receiver)
}

#[test]
fn a_reused_connection_does_not_block_past_the_operation_deadline() {
    let visitor = json!({"responseContext": {"visitorData": "reuse-visitor"}});
    let player = json!({"playabilityStatus": {"status": "OK"},
                        "streamingData": {"hlsManifestUrl": "https://media.example.invalid/a.m3u8"}});
    let (base_url, receiver) = keep_alive_server(vec![visitor, player]);
    let answer = call(json!({
        "type": "player", "config": config(&base_url), "video_id": "v1", "timeout_ms": 2000
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    let request = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(request.starts_with("POST /youtubei/v1/visitor_id"));
    assert!(!request.contains("Connection: close"));
    let second_request = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(second_request.starts_with("POST /youtubei/v1/player"));
    // The second call reuses the pooled connection and the cached visitor, and its answer
    // never comes.
    let started = Instant::now();
    let answer = call(json!({
        "type": "player", "config": config(&base_url), "video_id": "v1", "timeout_ms": 400
    }));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "network");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "blocked for {:?}",
        started.elapsed()
    );
    let third = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(third.starts_with("POST /youtubei/v1/player"));
}

#[test]
fn an_anonymous_visitor_is_reused_and_replaced_when_challenged() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let answers = vec![
            json!({"responseContext": {"visitorData": "first-visitor"}}),
            json!({"playabilityStatus": {"status": "OK"},
                   "streamingData": {"hlsManifestUrl": "https://media.example.invalid/a.m3u8"}}),
            json!({"playabilityStatus": {"status": "OK"},
                   "streamingData": {"hlsManifestUrl": "https://media.example.invalid/b.m3u8"}}),
            json!({"playabilityStatus": {"status": "LOGIN_REQUIRED"},
                   "responseContext": {"visitorData": "second-visitor"}}),
            json!({"playabilityStatus": {"status": "OK"},
                   "streamingData": {"hlsManifestUrl": "https://media.example.invalid/c.m3u8"}}),
        ];
        for answer in answers {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            sender.send(request).unwrap();
            let body = json_response(&answer);
            let _ = stream.write_all(body.as_bytes());
        }
    });
    let base_url = format!("http://{address}");
    let first = call(json!({"type": "player", "config": config(&base_url), "video_id": "v1"}));
    assert_eq!(first["ok"], true);
    let second = call(json!({"type": "player", "config": config(&base_url), "video_id": "v1"}));
    assert_eq!(second["ok"], true);
    let third = call(json!({"type": "player", "config": config(&base_url), "video_id": "v1"}));
    assert_eq!(third["ok"], true);
    let requests = (0..5)
        .map(|_| receiver.recv_timeout(Duration::from_secs(2)).unwrap())
        .collect::<Vec<_>>();
    assert!(requests[0].starts_with("POST /youtubei/v1/visitor_id"));
    assert!(requests[1].contains("X-Goog-Visitor-Id: first-visitor"));
    // The second call used the cached visitor and made no visitor request.
    assert!(requests[2].starts_with("POST /youtubei/v1/player"));
    assert!(requests[2].contains("X-Goog-Visitor-Id: first-visitor"));
    // The challenge named a new visitor, which the retry used.
    assert!(requests[3].starts_with("POST /youtubei/v1/player"));
    assert!(requests[3].contains("X-Goog-Visitor-Id: first-visitor"));
    // The retry used the visitor the challenge named.
    assert!(requests[4].contains("X-Goog-Visitor-Id: second-visitor"));
}

#[test]
fn a_trickling_server_cannot_hold_a_call_past_timeout_ms() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = read_request(&mut stream);
        let body = json!({"responseContext": {"visitorData": "slow-visitor"}}).to_string();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        for byte in body.as_bytes() {
            if stream.write_all(&[*byte]).is_err() {
                break;
            }
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(100));
        }
    });
    let base_url = format!("http://{address}");
    let started = Instant::now();
    let answer = call(json!({
        "type": "player", "config": config(&base_url), "video_id": "v1", "timeout_ms": 500
    }));
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "network");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "took {:?}",
        started.elapsed()
    );
}

#[test]
fn a_stalled_write_on_a_reused_connection_cannot_hold_a_call_past_timeout_ms() {
    // One keep-alive connection: the first browse is answered normally, the second browse's
    // server stops reading, so a large request body fills the socket buffer and the write
    // blocks. The pooled connection had its write timeout cleared when it was returned, so
    // only a per-request write deadline stops the second call on time.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (seen, seen_rx) = std::sync::mpsc::channel::<usize>();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let first = read_request(&mut stream);
        seen.send(first.len()).unwrap();
        let body = json!({"contents": {}}).to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        // Read only the second request's headers, then stop reading its body.
        let mut header = Vec::new();
        let mut byte = [0u8; 1];
        while !header.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte) {
                Ok(0) | Err(_) => break,
                Ok(_) => header.push(byte[0]),
            }
        }
        seen.send(header.len()).unwrap();
        thread::sleep(Duration::from_secs(10));
    });
    let base_url = format!("http://{address}");
    let first = call(json!({
        "type": "browse", "config": config(&base_url), "body": {"browseId": "FEwhat_to_watch"}
    }));
    assert_eq!(first["ok"], true, "{first}");
    let _ = seen_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let big = "x".repeat(2 * 1024 * 1024);
    let started = Instant::now();
    let second = call(json!({
        "type": "browse", "config": config(&base_url), "body": {"browseId": "FEwhat_to_watch", "pad": big},
        "timeout_ms": 400
    }));
    let elapsed = started.elapsed();
    assert_eq!(second["ok"], false, "{second}");
    assert!(
        elapsed < Duration::from_secs(3),
        "the stalled write held the call for {elapsed:?}: {second}"
    );
}

#[test]
fn a_gzip_encoded_answer_is_decoded_and_gzip_is_offered() {
    // A gzip-encoded JSON answer: the request offers gzip and the body is decoded, which
    // cuts the multi-megabyte catalog answers a TV receives.
    use std::io::Write as _;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel::<String>();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream);
        sender.send(request).unwrap();
        let body = json!({"contents": {"twoColumnBrowseResultsRenderer": {"tabs": []}}}).to_string();
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(body.as_bytes()).unwrap();
        let compressed = encoder.finish().unwrap();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            compressed.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(&compressed).unwrap();
        stream.flush().unwrap();
    });
    let base_url = format!("http://{address}");
    let answer = call(json!({
        "type": "browse", "config": config(&base_url), "body": {"browseId": "FEwhat_to_watch"}
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    let request = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    let accepts_gzip = request
        .lines()
        .any(|line| line.to_ascii_lowercase().starts_with("accept-encoding:") && line.to_ascii_lowercase().contains("gzip"));
    assert!(accepts_gzip, "the request offers gzip: {request}");
}
