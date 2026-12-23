//! A fresh answer's media address can be served only for a prefix of its bytes and refused
//! (403) beyond it. The player must get an answer whose delivery pair serves through the end,
//! refreshed through the route that served it, with the answer's own headers on the probes.

use serde_json::{Value, json};
use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const COBALT: &str = youtube_tv_core::USER_AGENT;

fn call(request: Value) -> Value {
    let request = CString::new(request.to_string()).unwrap();
    let pointer = unsafe { youtube_tv_core::ffi::yttv_player_call(request.as_ptr()) };
    assert!(!pointer.is_null());
    let answer = unsafe { CStr::from_ptr(pointer) }.to_str().unwrap().to_string();
    unsafe { youtube_tv_core::ffi::yttv_string_free(pointer) };
    serde_json::from_str(&answer).unwrap()
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let count = stream.read(&mut buffer).unwrap();
        assert!(count > 0);
        bytes.extend_from_slice(&buffer[..count]);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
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
    String::from_utf8(bytes).unwrap()
}

fn response(status: u16, reason: &str, content_type: &str, body: &[u8], extra: &str) -> String {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    head.push_str(extra);
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body);
    String::from_utf8_lossy(&bytes).into_owned()
}

fn json_response(body: &Value) -> String {
    response(200, "OK", "application/json", body.to_string().as_bytes(), "")
}

/// One media request the fake media server answered.
#[derive(Clone, Debug)]
struct MediaHit {
    path: String,
    start: u64,
    end: u64,
    user_agent: String,
}

/// A fake media server. For answer 1, the audio serves only a prefix (first half) and 403s
/// beyond it; for answer 3, the audio tail answers 404; every other answer serves through
/// the end.
fn media_server() -> (String, Arc<Mutex<Vec<MediaHit>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let hits = Arc::new(Mutex::new(Vec::new()));
    let seen = hits.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let request = read_request(&mut stream);
            let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
            let range = request
                .lines()
                .find_map(|line| line.strip_prefix("Range: bytes=").map(str::to_string))
                .unwrap_or_default();
            let (start, end) = range
                .split_once('-')
                .map(|(a, b)| (a.parse::<u64>().unwrap_or(0), b.parse::<u64>().unwrap_or(0)))
                .unwrap_or((0, 0));
            let user_agent = request
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("user-agent").then(|| value.trim().to_string())
                })
                .unwrap_or_default();
            seen.lock().unwrap().push(MediaHit { path: path.clone(), start, end, user_agent });
            // Answer 1's audio serves only a prefix (first half) and 403s beyond it.
            let prefix_refused = path.ends_with("/audio") && path.contains("/1/");
            // Answer 3's audio tail answers 404: a replacement whose tail is not confirmed.
            let missing = path.ends_with("/audio") && path.contains("/3/");
            let (status, reason, body) = if prefix_refused && start >= 50_000 {
                (403, "Forbidden", Vec::new())
            } else if missing && start >= 50_000 {
                (404, "Not Found", Vec::new())
            } else {
                (206, "Partial Content", vec![0u8; (end - start + 1).min(64) as usize])
            };
            let extra = format!("Content-Range: bytes {start}-{end}/100000\r\n");
            let reply = response(status, reason, "video/mp4", &body, &extra);
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (format!("http://{address}"), hits)
}

fn format(itag: &str, content: &str, mime: &str, url: &str, height: Option<i64>) -> Value {
    let mut format = json!({
        "itag": itag,
        "content": content,
        "mimeType": mime,
        "url": url,
        "initRange": {"start": "0", "end": "699"},
        "indexRange": {"start": "700", "end": "743"},
        "contentLength": "100000",
    });
    if let Some(height) = height {
        format["height"] = json!(height);
        format["width"] = json!(height * 16 / 9);
        format["fps"] = json!(30);
        format["bitrate"] = json!(1_000_000);
    } else {
        format["bitrate"] = json!(128_000);
    }
    format
}

fn answer_for(base: &str, generation: u64, with_duration: bool) -> Value {
    let mut details = json!({"videoId": "v1"});
    if with_duration {
        details["lengthSeconds"] = json!("600");
    }
    json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": details,
        "streamingData": {
            "formats": [],
            "adaptiveFormats": [
                format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", &format!("{base}/answer/{generation}/video"), Some(1080)),
                format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", &format!("{base}/answer/{generation}/audio"), None),
            ],
        },
    })
}

/// The audio URL the returned answer carries.
fn audio_url(answer: &Value) -> String {
    answer["result"]["playback"]["formats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|format| format["content"] == "audio_only")
        .unwrap()["url"]
        .as_str()
        .unwrap()
        .to_string()
}

/// A scripted YouTube API: `visitor_id` always answers a visitor; player requests answer
/// from `anonymous` or `account` queues in order (by whether Authorization was sent). An
/// account `401` is the credential being rejected (a token endpoint would too); other
/// non-200 statuses are a plain refusal.
fn api_server(anonymous: Vec<Scripted>, account: Vec<Scripted>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    let queues = Arc::new(Mutex::new((anonymous, account)));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let request = read_request(&mut stream);
            let first = request.lines().next().unwrap_or("").to_string();
            let has_auth = request
                .lines()
                .any(|line| line.to_ascii_lowercase().starts_with("authorization:"));
            let reply = if first.contains("/visitor_id") {
                json_response(&json!({"responseContext": {"visitorData": "first-visitor"}}))
            } else {
                let next = {
                    let mut queues = queues.lock().unwrap();
                    if has_auth { queues.1.remove(0) } else { queues.0.remove(0) }
                };
                seen.lock().unwrap().push(format!("player {} auth={has_auth}", next.status));
                if next.status == 200 {
                    json_response(&next.body)
                } else if next.status == 401 {
                    response(401, "Unauthorized", "application/json", b"", "")
                } else {
                    response(next.status, "Forbidden", "application/json", b"", "")
                }
            };
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (format!("http://{address}"), log)
}

/// A player answer with a status (a 403 refuses the request) and a body.
#[derive(Clone)]
struct Scripted {
    status: u16,
    body: Value,
}

fn ok(body: Value) -> Scripted {
    Scripted { status: 200, body }
}

fn refused() -> Scripted {
    Scripted { status: 403, body: json!({}) }
}

fn unauthorized() -> Scripted {
    Scripted { status: 401, body: json!({}) }
}

fn credential() -> Value {
    json!({"access_token": "token", "refresh_token": "refresh", "expires_at": 4_000_000_000u64})
}

fn config(base_url: &str) -> Value {
    json!({"auth_base_url": base_url, "site_base_url": base_url})
}

/// The tail probes: media requests for the last 2 KB of a stream.
fn tail_probes(hits: &[MediaHit]) -> Vec<&MediaHit> {
    hits.iter().filter(|hit| hit.start == 97_952 && hit.end == 99_999).collect()
}

#[test]
fn a_prefix_refused_answer_is_replaced_by_a_fresh_one_that_serves_through_the_end() {
    let (media, hits) = media_server();
    let (api, log) = api_server(
        vec![ok(answer_for(&media, 1, true)), ok(answer_for(&media, 2, true))],
        vec![],
    );
    let answer = call(json!({
        "type": "player", "config": config(&api), "video_id": "v1", "delivery_av1": false,
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(audio_url(&answer).contains("/answer/2/"), "the fresh answer's audio was kept: {}", audio_url(&answer));
    assert_eq!(log.lock().unwrap().len(), 2, "two anonymous player requests");
    // The anonymous tail probes carried the anonymous User-Agent the answer names.
    let recorded = hits.lock().unwrap().clone();
    let probes = tail_probes(&recorded);
    assert!(!probes.is_empty(), "the tail was probed");
    for probe in probes {
        assert_ne!(probe.user_agent, COBALT, "an anonymous probe does not carry the account UA");
        assert!(probe.user_agent.contains("Macintosh"), "anonymous UA: {}", probe.user_agent);
    }
}

#[test]
fn an_account_fallback_answer_refreshes_through_the_account_route() {
    let (media, hits) = media_server();
    let gated = ok(json!({"playabilityStatus": {"status": "LOGIN_REQUIRED"}}));
    let (api, log) = api_server(
        vec![gated.clone(), gated.clone(), gated],
        vec![ok(answer_for(&media, 1, true)), ok(answer_for(&media, 2, true))],
    );
    let answer = call(json!({
        "type": "player", "config": config(&api), "video_id": "v1", "delivery_av1": false,
        "credential": credential(), "signature_timestamp": 20802,
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["authenticated"], true);
    assert_eq!(answer["result"]["request_headers"]["User-Agent"], COBALT);
    assert!(audio_url(&answer).contains("/answer/2/"), "the refreshed account answer was kept: {}", audio_url(&answer));
    // The account answer and its refresh both went to the account route.
    let log = log.lock().unwrap();
    let account: Vec<&String> = log.iter().filter(|line| line.contains("auth=true")).collect();
    assert_eq!(account.len(), 2, "the account answer and its refresh: {log:?}");
    // The tail probes carried the account User-Agent.
    let recorded = hits.lock().unwrap().clone();
    let probes = tail_probes(&recorded);
    assert!(!probes.is_empty());
    for probe in probes {
        assert_eq!(probe.user_agent, COBALT, "an account probe carries the account UA");
    }
}

#[test]
fn an_http_refused_anonymous_answer_still_checks_and_refreshes_the_account_answer() {
    let (media, _hits) = media_server();
    let (api, log) = api_server(
        vec![refused()],
        vec![ok(answer_for(&media, 1, true)), ok(answer_for(&media, 2, true))],
    );
    let answer = call(json!({
        "type": "player", "config": config(&api), "video_id": "v1", "delivery_av1": false,
        "credential": credential(), "signature_timestamp": 20802,
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["authenticated"], true);
    assert_eq!(answer["result"]["request_headers"]["User-Agent"], COBALT);
    assert!(audio_url(&answer).contains("/answer/2/"), "the refreshed account answer was kept: {}", audio_url(&answer));
    let log = log.lock().unwrap();
    let account: Vec<&String> = log.iter().filter(|line| line.contains("auth=true")).collect();
    assert_eq!(account.len(), 2, "the account answer and its refresh: {log:?}");
}

#[test]
fn a_missing_duration_skips_the_tail_probe() {
    let (media, hits) = media_server();
    let (api, _log) = api_server(vec![ok(answer_for(&media, 1, false))], vec![]);
    let answer = call(json!({
        "type": "player", "config": config(&api), "video_id": "v1", "delivery_av1": false,
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(hits.lock().unwrap().is_empty(), "no media request when the duration is missing");
}

#[test]
fn a_refreshed_answer_whose_tail_is_not_confirmed_keeps_the_original() {
    let (media, _hits) = media_server();
    // Answer 1's audio tail is refused (403); the refresh (answer 3) answers 404, which is
    // not a confirmation that its tail is served, so the original answer stays.
    let (api, log) = api_server(
        vec![ok(answer_for(&media, 1, true)), ok(answer_for(&media, 3, true))],
        vec![],
    );
    let answer = call(json!({
        "type": "player", "config": config(&api), "video_id": "v1", "delivery_av1": false,
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(audio_url(&answer).contains("/answer/1/"), "the original answer was kept: {}", audio_url(&answer));
    assert_eq!(log.lock().unwrap().len(), 2, "the refresh was asked once");
}

#[test]
fn an_initial_tail_without_a_verdict_keeps_the_answer_without_refreshing() {
    let (media, _hits) = media_server();
    // Answer 3's audio tail answers 404: the initial check is best effort and keeps the answer.
    let (api, log) = api_server(vec![ok(answer_for(&media, 3, true))], vec![]);
    let answer = call(json!({
        "type": "player", "config": config(&api), "video_id": "v1", "delivery_av1": false,
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(audio_url(&answer).contains("/answer/3/"), "the original answer was kept: {}", audio_url(&answer));
    assert_eq!(log.lock().unwrap().len(), 1, "no refresh for an unconfirmed tail");
}

#[test]
fn an_account_refresh_rejected_with_401_is_reported_as_auth_required() {
    let (media, _hits) = media_server();
    let gated = ok(json!({"playabilityStatus": {"status": "LOGIN_REQUIRED"}}));
    // The account answer (answer 1) has a refused audio tail; the account refresh is
    // rejected (401), so the host is told to renew the credential.
    let (api, log) = api_server(
        vec![gated.clone(), gated.clone(), gated],
        vec![ok(answer_for(&media, 1, true)), unauthorized()],
    );
    let answer = call(json!({
        "type": "player", "config": config(&api), "video_id": "v1", "delivery_av1": false,
        "credential": credential(), "signature_timestamp": 20802,
    }));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "auth_required", "{answer}");
    assert_eq!(answer["error"]["status"], 401, "{answer}");
    let log = log.lock().unwrap();
    let account: Vec<&String> = log.iter().filter(|line| line.contains("auth=true")).collect();
    assert_eq!(account.len(), 2, "the account answer and its refresh: {log:?}");
}
