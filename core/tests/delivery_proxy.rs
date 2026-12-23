//! The delivery origin proxies media bytes itself: the player's playlist names only the
//! origin, and a range the source refuses mid-file (403 with the tail still served) renews the
//! answer through the route that served it and retries on the new address, so the player only
//! ever sees 206 and never downshifts.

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

/// Reads one request head and its `Content-Length` body, so the server never answers (and
/// closes) while the client is still writing the body.
fn read_request(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    let mut head_end = None;
    loop {
        let count = stream.read(&mut buffer).unwrap();
        assert!(count > 0);
        bytes.extend_from_slice(&buffer[..count]);
        if head_end.is_none()
            && let Some(index) = bytes.windows(4).position(|window| window == b"\r\n\r\n")
        {
            head_end = Some(index + 4);
        }
        if let Some(end) = head_end {
            let head = String::from_utf8_lossy(&bytes[..end]);
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            if bytes.len() >= end + length {
                break;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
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

/// The media layout the fake answer describes: init 0-699, a 56-byte `sidx` at 700-755 with
/// two fragments (60,000 bytes at 756, then 30,000 bytes at 60,756), 90,756 bytes total.
const INDEX_START: u64 = 700;
const INDEX_END: u64 = 755;
const FIRST_FRAGMENT: u64 = 756;
const SECOND_FRAGMENT: u64 = 60_756;
const SECOND_LENGTH: u64 = 30_000;
const CONTENT_LENGTH: u64 = 90_756;
/// Answer 1 refuses ranges starting in this mid-file window (the second fragment starts at
/// 60,756); its first fragment (start 756) and its 2 KB tail (start 88,708) still serve, the
/// way a fresh answer observed in the wild served its tail but refused a range ~3% in.
const REFUSED_FROM: u64 = 50_000;
const REFUSED_UNTIL: u64 = 70_000;

fn sidx_box() -> Vec<u8> {
    let mut body = vec![0u8, 0, 0, 0];
    body.extend_from_slice(&1u32.to_be_bytes());
    body.extend_from_slice(&1000u32.to_be_bytes());
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(&0u16.to_be_bytes());
    body.extend_from_slice(&2u16.to_be_bytes());
    for (size, duration) in [(60_000u32, 2000u32), (SECOND_LENGTH as u32, 2000)] {
        body.extend_from_slice(&size.to_be_bytes());
        body.extend_from_slice(&duration.to_be_bytes());
        body.extend_from_slice(&0u32.to_be_bytes());
    }
    let size = (body.len() + 8) as u32;
    let mut out = size.to_be_bytes().to_vec();
    out.extend_from_slice(b"sidx");
    out.extend_from_slice(&body);
    out
}

/// A fake media server: answer 1's bytes are `0x11` and its ranges starting at or after
/// `REFUSED_FROM` answer 403 (its tail still serves); answer 2's bytes are `0x22` and serve
/// through the end.
fn media_server() -> (String, Arc<Mutex<Vec<MediaHit>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let hits = Arc::new(Mutex::new(Vec::new()));
    let seen = hits.clone();
    let index = sidx_box();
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
            let generation = if path.contains("/1/") { 1 } else { 2 };
            // The audio layout is its own: init 0-599, sidx 600-655, media from 656.
            let in_index = (start >= INDEX_START && end <= INDEX_END)
                || (start == 600 && end == 655);
            let refused =
                generation == 1 && !in_index && (REFUSED_FROM..REFUSED_UNTIL).contains(&start);
            // Each language's audio carries its own byte: es 0xe5, fr 0xf2, en 0xe0 (answer 1
            // lists en, es, fr; a renewal may list them in another order).
            let audio_fill = if path.ends_with("/es") {
                0xe5
            } else if path.ends_with("/fr") {
                0xf2
            } else if path.ends_with("/en") {
                0xe0
            } else {
                if generation == 1 { 0x11 } else { 0x22 }
            };
            let (status, reason, body) = if refused {
                (403, "Forbidden", Vec::new())
            } else if in_index {
                (206, "Partial Content", index.clone())
            } else {
                (206, "Partial Content", vec![audio_fill; (end - start + 1).min(1 << 20) as usize])
            };
            let extra = format!("Content-Range: bytes {start}-{end}/{CONTENT_LENGTH}\r\n");
            let head = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (format!("http://{address}"), hits)
}

/// A player answer with three audio tracks listed in the given order (track ids), so a
/// renewal can list them in another order, drop one or change one.
fn answer_with_tracks(base: &str, generation: u64, tracks: &[(&str, &str, &str)]) -> Value {
    let mut formats = vec![
        json!({
            "itag": 137, "content": "video_only", "mimeType": "video/mp4; codecs=\"avc1.640028\"",
            "url": format!("{base}/answer/{generation}/video"), "width": 1920, "height": 1080,
            "fps": 30, "bitrate": 1_000_000, "initRange": {"start": "0", "end": "699"},
            "indexRange": {"start": "700", "end": "755"}, "contentLength": CONTENT_LENGTH.to_string(),
        }),
    ];
    for (id, language, label) in tracks {
        formats.push(json!({
            "itag": 140, "content": "audio_only", "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
            "url": format!("{base}/answer/{generation}/{language}"), "bitrate": 128_000,
            "initRange": {"start": "0", "end": "599"}, "indexRange": {"start": "600", "end": "655"},
            "contentLength": CONTENT_LENGTH.to_string(),
            "audioTrack": {"id": id, "displayName": label, "audioIsDefault": *language == "en"},
        }));
    }
    json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "v1", "lengthSeconds": "600"},
        "streamingData": {"formats": [], "adaptiveFormats": formats},
    })
}

/// The audio playlist's segment URLs, fetched from the origin.
fn audio_segments(answer: &Value) -> Vec<String> {
    let master = answer["result"]["delivery_manifest_url"]
        .as_str()
        .unwrap_or_else(|| panic!("delivery manifest: {answer}"));
    let base = master.rsplit_once('/').unwrap().0.to_string();
    let (status, body) = get(master);
    assert_eq!(status, 200);
    let master = String::from_utf8(body).unwrap();
    let audio = master
        .lines()
        .find(|line| line.contains("TYPE=AUDIO") && line.contains("LANGUAGE=\"es\""))
        .unwrap_or_else(|| panic!("Spanish audio rendition in the master: {master}"));
    let uri = audio
        .split("URI=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("audio playlist URI");
    let (status, body) = get(uri);
    assert_eq!(status, 200, "{uri}");
    segments(&String::from_utf8(body).unwrap())
}

fn answer_for(base: &str, generation: u64) -> Value {
    json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "v1", "lengthSeconds": "600"},
        "streamingData": {
            "formats": [],
            "adaptiveFormats": [
                {
                    "itag": 137, "content": "video_only", "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                    "url": format!("{base}/answer/{generation}/video"), "width": 1920, "height": 1080,
                    "fps": 30, "bitrate": 1_000_000, "initRange": {"start": "0", "end": "699"},
                    "indexRange": {"start": "700", "end": "755"}, "contentLength": CONTENT_LENGTH.to_string(),
                },
                {
                    "itag": 140, "content": "audio_only", "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                    "url": format!("{base}/answer/{generation}/audio"), "bitrate": 128_000,
                    "initRange": {"start": "0", "end": "599"}, "indexRange": {"start": "600", "end": "655"},
                    "contentLength": CONTENT_LENGTH.to_string(),
                },
            ],
        },
    })
}

/// A scripted YouTube API: `visitor_id` always answers a visitor; player requests answer
/// from `anonymous` or `account` queues in order (by whether Authorization was sent).
fn api_server(anonymous: Vec<Value>, account: Vec<Value>) -> (String, Arc<Mutex<Vec<String>>>) {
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
                seen.lock().unwrap().push(format!("player auth={has_auth}"));
                json_response(&next)
            };
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (format!("http://{address}"), log)
}

fn credential() -> Value {
    json!({"access_token": "token", "refresh_token": "refresh", "expires_at": 4_000_000_000u64})
}

fn config(base_url: &str) -> Value {
    json!({"auth_base_url": base_url, "site_base_url": base_url})
}

/// Fetches one origin URL over plain HTTP and returns `(status, body)`.
fn get(url: &str) -> (u16, Vec<u8>) {
    let rest = url.strip_prefix("http://").unwrap();
    let (authority, path) = rest.split_once('/').unwrap();
    let mut stream = TcpStream::connect(authority).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let request = format!("GET /{path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
    let split = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("a response head");
    let head = String::from_utf8_lossy(&bytes[..split]).into_owned();
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (status, bytes[split + 4..].to_vec())
}

/// The media playlist's segment URLs (non-comment lines).
fn segments(playlist: &str) -> Vec<String> {
    playlist
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// The delivery's video playlist and its segment URLs, fetched from the origin.
fn video_segments(answer: &Value) -> Vec<String> {
    let master = answer["result"]["delivery_manifest_url"]
        .as_str()
        .unwrap_or_else(|| panic!("delivery manifest: {answer}"));
    let base = master.rsplit_once('/').unwrap().0.to_string();
    let (status, body) = get(master);
    assert_eq!(status, 200);
    let master = String::from_utf8(body).unwrap();
    let variant = master
        .lines()
        .find(|line| line.ends_with("/v137.m3u8"))
        .expect("the 1080p variant in the master");
    let (status, body) = get(variant);
    assert_eq!(status, 200, "{variant}");
    let playlist = String::from_utf8(body).unwrap();
    let segments = segments(&playlist);
    assert!(
        segments.iter().all(|segment| segment.starts_with(&format!("{base}/s/"))),
        "every segment is served by the origin: {playlist:?} segments={segments:?}"
    );
    assert!(!playlist.contains("127.0.0.1:0"), "{playlist}");
    segments
}

#[test]
fn a_refused_range_mid_file_renews_the_source_and_the_player_only_sees_206() {
    let (media, _hits) = media_server();
    let (api, log) = api_server(
        vec![answer_for(&media, 1), answer_for(&media, 2)],
        vec![],
    );
    let answer = call(json!({
        "type": "player", "config": config(&api), "video_id": "v1", "delivery_av1": false,
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    // The tail probe passed on answer 1 (its tail serves), so the answer carries answer 1's
    // delivery and no renewal has happened yet.
    let segments = video_segments(&answer);
    assert_eq!(segments.len(), 2, "{segments:?}");
    assert_eq!(log.lock().unwrap().len(), 1, "only the initial player request so far");

    // The first fragment (start 752) is before the refusal boundary: answer 1's bytes.
    let (status, first) = get(&segments[0]);
    assert_eq!(status, 206);
    assert!(first.iter().all(|byte| *byte == 0x11), "first fragment from answer 1");
    assert_eq!(first.len() as u64, 60_000);
    assert_eq!(log.lock().unwrap().len(), 1, "a served range does not renew");

    // The second fragment starts at 60,752: answer 1 refuses it, so the origin renews through
    // the anonymous route, retries on answer 2's address and the player gets 206 and answer
    // 2's bytes.
    let (status, second) = get(&segments[1]);
    assert_eq!(status, 206, "the player never sees the refusal");
    assert_eq!(second.len() as u64, SECOND_LENGTH);
    assert!(second.iter().all(|byte| *byte == 0x22), "the renewed answer's bytes");
    {
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 2, "the initial answer and one renewal: {log:?}");
        assert!(log.iter().all(|line| line == "player auth=false"), "renewed anonymously: {log:?}");
    }

    // The first fragment now comes from the renewed answer too, so a range already seen and a
    // range not yet seen both serve from the new source.
    let (status, first) = get(&segments[0]);
    assert_eq!(status, 206);
    assert!(first.iter().all(|byte| *byte == 0x22), "the renewed source serves the first fragment");
}

#[test]
fn an_account_answer_renews_through_the_account_route() {
    let (media, hits) = media_server();
    let (api, log) = api_server(
        vec![],
        vec![answer_for(&media, 1), answer_for(&media, 2)],
    );
    let answer = call(json!({
        "type": "player", "config": config(&api), "video_id": "v1", "delivery_av1": false,
        "credential": credential(), "signed_in": true, "signature_timestamp": 20802,
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["authenticated"], true);
    let segments = video_segments(&answer);
    let (status, second) = get(&segments[1]);
    assert_eq!(status, 206);
    assert!(second.iter().all(|byte| *byte == 0x22));
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 2, "the account answer and one renewal: {log:?}");
    assert!(log.iter().all(|line| line == "player auth=true"), "renewed signed in: {log:?}");
    drop(log);
    // The origin's own requests to the source carried the account User-Agent.
    let recorded = hits.lock().unwrap().clone();
    let renewed: Vec<&MediaHit> = recorded
        .iter()
        .filter(|hit| hit.path.contains("/2/"))
        .collect();
    assert!(!renewed.is_empty(), "the renewed answer was fetched");
    assert!(renewed.iter().all(|hit| hit.user_agent == COBALT), "account UA on the renewed source");
}

#[test]
fn the_fake_index_box_parses() {
    let boxed = sidx_box();
    assert_eq!(boxed.len() as u64, INDEX_END - INDEX_START + 1);
    let fragments = youtube_tv_core::sidx::fragments(&boxed, INDEX_START, Some(CONTENT_LENGTH)).unwrap();
    assert_eq!(fragments.len(), 2);
    assert_eq!(fragments[0].start, FIRST_FRAGMENT);
    assert_eq!(fragments[1].start, SECOND_FRAGMENT);
}

#[test]
fn a_renewal_with_reordered_tracks_keeps_each_tracks_identity() {
    let (media, _hits) = media_server();
    // Answer 1 lists en, es, fr; the renewal lists en, fr, es (es and fr swapped).
    let (api, _log) = api_server(
        vec![
            answer_with_tracks(&media, 1, &[("en.0", "en", "English"), ("es.0", "es", "Spanish"), ("fr.0", "fr", "French")]),
            answer_with_tracks(&media, 2, &[("en.0", "en", "English"), ("fr.0", "fr", "French"), ("es.0", "es", "Spanish")]),
        ],
        vec![],
    );
    let answer = call(json!({
        "type": "player", "config": config(&api), "video_id": "v1", "delivery_av1": false,
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    // The player picked Spanish: its playlist is the Spanish track (es), in both answers.
    let segments = audio_segments(&answer);
    assert_eq!(segments.len(), 2, "{segments:?}");
    let (status, first) = get(&segments[0]);
    assert_eq!(status, 206);
    assert!(first.iter().all(|byte| *byte == 0xe5), "the first Spanish segment is Spanish (got 0x{:02x}, len {})", first.first().copied().unwrap_or(0), first.len());
    // The second Spanish segment is refused by answer 1 and renewed; the player must still
    // get Spanish (0xe5) bytes, not French (0xf2) that the reordered renewal put second.
    let (status, second) = get(&segments[1]);
    assert_eq!(status, 206);
    assert!(
        second.iter().all(|byte| *byte == 0xe5),
        "after the renewal the Spanish track still serves Spanish bytes (got 0x{:02x})",
        second.first().copied().unwrap_or(0)
    );
}

#[test]
fn a_renewal_missing_a_track_is_rejected() {
    let (media, _hits) = media_server();
    // The renewal drops Spanish; the player already selected it, so the replacement is
    // incompatible and the next fresh answer (with Spanish) is taken instead.
    let (api, log) = api_server(
        vec![
            answer_with_tracks(&media, 1, &[("en.0", "en", "English"), ("es.0", "es", "Spanish"), ("fr.0", "fr", "French")]),
            answer_with_tracks(&media, 2, &[("en.0", "en", "English"), ("fr.0", "fr", "French")]),
            answer_with_tracks(&media, 3, &[("en.0", "en", "English"), ("es.0", "es", "Spanish"), ("fr.0", "fr", "French")]),
        ],
        vec![],
    );
    let answer = call(json!({
        "type": "player", "config": config(&api), "video_id": "v1", "delivery_av1": false,
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    let segments = audio_segments(&answer);
    let (status, second) = get(&segments[1]);
    assert_eq!(status, 206);
    assert!(second.iter().all(|byte| *byte == 0xe5), "Spanish bytes after the incompatible renewal was rejected");
    assert_eq!(log.lock().unwrap().len(), 3, "the initial answer, the rejected renewal and the accepted one");
}

#[test]
fn a_renewal_with_a_different_byte_layout_is_rejected() {
    let (media, _hits) = media_server();
    // The renewal changes the audio track's content length (+512): the old offsets would be
    // served wrong, so it is rejected and the next fresh answer is taken.
    let mut bad = answer_with_tracks(&media, 2, &[("en.0", "en", "English"), ("es.0", "es", "Spanish"), ("fr.0", "fr", "French")]);
    for format in bad["streamingData"]["adaptiveFormats"].as_array_mut().unwrap() {
        if format["content"] == "audio_only" {
            format["contentLength"] = json!((CONTENT_LENGTH + 512).to_string());
        }
    }
    let (api, log) = api_server(
        vec![
            answer_with_tracks(&media, 1, &[("en.0", "en", "English"), ("es.0", "es", "Spanish"), ("fr.0", "fr", "French")]),
            bad,
            answer_with_tracks(&media, 3, &[("en.0", "en", "English"), ("es.0", "es", "Spanish"), ("fr.0", "fr", "French")]),
        ],
        vec![],
    );
    let answer = call(json!({
        "type": "player", "config": config(&api), "video_id": "v1", "delivery_av1": false,
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    let segments = audio_segments(&answer);
    let (status, second) = get(&segments[1]);
    assert_eq!(status, 206);
    assert!(second.iter().all(|byte| *byte == 0xe5), "Spanish bytes after the length-changed renewal was rejected");
    assert_eq!(log.lock().unwrap().len(), 3, "the initial answer, the rejected renewal and the accepted one");
}
