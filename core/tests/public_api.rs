use serde_json::{Value, json};
use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;
use youtube_tv_core::ffi::{yttv_control_call, yttv_player_call, yttv_string_free};

fn call(request: Value) -> Value {
    let player = matches!(
        request["type"].as_str(),
        Some("player" | "parse_player" | "n_parameters" | "replace_n" | "hls_master")
    );
    call_on(request, player)
}

fn call_on(request: Value, player: bool) -> Value {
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

fn request_body(request: &str) -> Value {
    serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap()
}

fn mock_server(responses: Vec<(u16, Value)>) -> (String, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for (status, answer) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            sender.send(request).unwrap();
            let body = answer.to_string();
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    (format!("http://{address}"), receiver)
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

fn received(receiver: &Receiver<String>, count: usize) -> Vec<String> {
    (0..count)
        .map(|_| receiver.recv_timeout(Duration::from_secs(2)).unwrap())
        .collect()
}

#[test]
fn public_player_returns_streams_without_a_credential() {
    let (base_url, receiver) = mock_server(vec![
        (
            200,
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}),
        ),
        (
            200,
            json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
                "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
            }),
        ),
    ]);

    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(
        answer["result"]["streamingData"]["hlsManifestUrl"],
        "https://media.example.invalid/master.m3u8"
    );
    assert!(
        answer["result"]["request_headers"]["User-Agent"]
            .as_str()
            .is_some()
    );
    assert_eq!(answer["result"]["authenticated"], false);
    let requests = received(&receiver, 2);
    assert!(
        requests
            .iter()
            .all(|request| !request.contains("Authorization:"))
    );
    assert!(requests[0].starts_with("POST /youtubei/v1/visitor_id?"));
    let player = request_body(&requests[1]);
    assert_eq!(player["context"]["client"]["clientName"], "VISIONOS");
    assert_eq!(
        player["context"]["client"]["visitorData"],
        "anonymous-visitor"
    );
    assert!(requests[1].contains("X-Goog-Visitor-Id: anonymous-visitor"));
}

#[test]
fn public_player_renews_a_refused_anonymous_visitor() {
    let (base_url, receiver) = mock_server(vec![
        (
            200,
            json!({"responseContext": {"visitorData": "first-anonymous-visitor"}}),
        ),
        (
            200,
            json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you’re not a bot"}}),
        ),
        (
            200,
            json!({"responseContext": {"visitorData": "fresh-anonymous-visitor"}}),
        ),
        (
            200,
            json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
                "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
            }),
        ),
    ]);

    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["playabilityStatus"]["status"], "OK");
    let requests = received(&receiver, 4);
    assert_eq!(
        request_body(&requests[3])["context"]["client"]["visitorData"],
        "fresh-anonymous-visitor"
    );
    assert!(
        requests
            .iter()
            .all(|request| !request.contains("Authorization:"))
    );
}

#[test]
fn exchanged_credential_is_storable_and_usable_for_authenticated_player() {
    let (base_url, receiver) = mock_server(vec![
        (
            200,
            json!({"access_token": "stored-access", "refresh_token": "stored-refresh", "expires_in": 3600}),
        ),
        (
            200,
            json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
                "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
            }),
        ),
    ]);

    let exchanged = call(json!({
        "type": "exchange",
        "config": config(&base_url),
        "device_code": "device-code"
    }));
    assert_eq!(exchanged["ok"], true);
    let credential = exchanged["result"].clone();
    assert_eq!(credential["refresh_token"], "stored-refresh");
    let encoded = call(json!({"type": "credential_encode", "credential": credential}));
    let storage = encoded["result"]["encoded"].as_str().unwrap();

    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "credential": storage,
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["authenticated"], true);
    let requests = received(&receiver, 2);
    assert!(
        requests[0].starts_with("POST /o/oauth2/token?")
            || requests[0].starts_with("POST /o/oauth2/token ")
    );
    assert!(requests[1].starts_with("POST /youtubei/v1/player?"));
    assert!(requests[1].contains("Authorization: Bearer stored-access"));
    assert_eq!(
        request_body(&requests[1])["context"]["client"]["clientName"],
        "TVHTML5"
    );
}

#[test]
fn authenticated_cipher_only_answer_uses_direct_anonymous_media() {
    let (base_url, receiver) = mock_server(vec![
        (
            200,
            json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
                "streamingData": {"adaptiveFormats": [{"itag": 137, "signatureCipher": "cipher"}]}
            }),
        ),
        (
            200,
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}),
        ),
        (
            200,
            json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
                "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
            }),
        ),
    ]);

    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "credential": {"access_token": "stored-access", "expires_at": 1_900_000_000},
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(
        answer["result"]["streamingData"]["hlsManifestUrl"],
        "https://media.example.invalid/master.m3u8"
    );
    assert_eq!(answer["result"]["authenticated"], false);
    let requests = received(&receiver, 3);
    assert!(requests[0].contains("Authorization: Bearer stored-access"));
    assert!(
        requests[1..]
            .iter()
            .all(|request| !request.contains("Authorization:"))
    );
}

#[test]
fn failed_anonymous_fallback_preserves_the_account_answer() {
    let (base_url, receiver) = mock_server(vec![
        (
            200,
            json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
                "streamingData": {"adaptiveFormats": [{"itag": 137, "signatureCipher": "cipher"}]}
            }),
        ),
        (500, json!({})),
    ]);

    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "credential": {"access_token": "stored-access", "expires_at": 1_900_000_000},
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["authenticated"], true);
    assert_eq!(
        answer["result"]["streamingData"]["adaptiveFormats"][0]["signatureCipher"],
        "cipher"
    );
    received(&receiver, 2);
}

#[test]
fn non_object_player_answers_are_reported_without_aborting_the_host() {
    let (base_url, receiver) = mock_server(vec![
        (
            200,
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}),
        ),
        (200, json!(["not an object"])),
    ]);

    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "invalid_response");
    received(&receiver, 2);
}

#[test]
fn public_validate_accepts_and_rejects_credentials_without_account_details() {
    let (base_url, receiver) = mock_server(vec![
        (200, json!({"account": "not returned by validation"})),
        (401, json!({"error": {"message": "expired"}})),
    ]);
    let credential = json!({"access_token": "stored-access", "refresh_token": "stored-refresh", "expires_at": 1_900_000_000});

    let valid = call(json!({
        "type": "credential_validate",
        "config": config(&base_url),
        "credential": credential.clone()
    }));
    let invalid = call(json!({
        "type": "credential_validate",
        "config": config(&base_url),
        "credential": credential
    }));

    assert_eq!(valid, json!({"ok": true, "result": {"valid": true}}));
    assert_eq!(invalid, json!({"ok": true, "result": {"valid": false}}));
    assert!(!valid.to_string().contains("not returned"));
    received(&receiver, 2);
}

#[test]
fn player_and_control_surfaces_reject_each_others_operations() {
    let control_on_player = call_on(json!({"type": "accounts_list"}), true);
    assert_eq!(control_on_player["ok"], false);
    assert_eq!(control_on_player["error"]["code"], "invalid_input");

    let player_on_control = call_on(json!({"type": "player", "video_id": "public-video"}), false);
    assert_eq!(player_on_control["ok"], false);
    assert_eq!(player_on_control["error"]["code"], "invalid_input");
}

#[test]
fn auth_only_operations_return_the_auth_required_sentinel() {
    let report = json!({
        "kind": "started", "video_id": "public-video", "playback_nonce": "nonce",
        "event_id": "event", "visitor_monitoring": "visitor", "origin": "origin",
        "duration_seconds": 60, "is_final": false
    });
    let requests = [
        json!({"type": "accounts_list"}),
        json!({"type": "browse", "body": {"browseId": "FEhistory"}}),
        json!({"type": "rate", "video_id": "public-video", "rating": "like"}),
        json!({"type": "subscribe", "channel_id": "channel"}),
        json!({"type": "watch_later_add", "video_id": "public-video"}),
        json!({"type": "watch_report", "report": report}),
    ];

    for request in requests {
        let answer = call(request);
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["error"]["code"], "auth_required");
        assert_eq!(answer["error"]["status"], Value::Null);
    }
}

#[test]
fn rejected_credentials_use_the_same_auth_required_sentinel() {
    let (base_url, receiver) = mock_server(vec![(401, json!({"error": {"message": "expired"}}))]);
    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "credential": {"access_token": "expired-access", "expires_at": 1_700_000_000},
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "auth_required");
    assert_eq!(answer["error"]["status"], 401);
    received(&receiver, 1);
}

#[test]
fn rejected_watch_reports_use_the_auth_required_sentinel() {
    let (base_url, receiver) = mock_server(vec![(401, json!({"error": {"message": "expired"}}))]);
    let answer = call(json!({
        "type": "watch_report",
        "config": config(&base_url),
        "credential": {"access_token": "expired-access", "expires_at": 1_700_000_000},
        "report": {
            "kind": "started", "video_id": "public-video", "playback_nonce": "nonce",
            "event_id": "event", "visitor_monitoring": "visitor", "origin": "origin",
            "duration_seconds": 60, "is_final": false
        }
    }));

    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "auth_required");
    assert_eq!(answer["error"]["status"], 401);
    received(&receiver, 1);
}

#[test]
fn public_credential_encoding_round_trips_and_rejects_invalid_storage() {
    let credential = json!({
        "access_token": "stored-access",
        "refresh_token": "stored-refresh",
        "expires_at": 1_900_000_000,
        "page_id": "selected-page"
    });
    let encoded = call(json!({"type": "credential_encode", "credential": credential.clone()}));

    assert_eq!(encoded["ok"], true);
    let storage = encoded["result"]["encoded"].as_str().unwrap();
    assert!(!storage.contains("stored-access"));
    assert!(
        storage
            .chars()
            .all(|character| character.is_ascii_alphanumeric()
                || character == '-'
                || character == '_')
    );

    let decoded = call(json!({"type": "credential_decode", "encoded": storage}));
    assert_eq!(decoded["ok"], true);
    assert_eq!(decoded["result"], credential);

    let invalid =
        call(json!({"type": "credential_decode", "encoded": "not portable credential storage"}));
    assert_eq!(invalid["ok"], false);
    assert_eq!(
        invalid["error"]["message"],
        "invalid input: The encoded credential is invalid."
    );
}

#[test]
fn public_renew_preserves_the_stored_refresh_token_and_page() {
    let (base_url, receiver) = mock_server(vec![(
        200,
        json!({"access_token": "renewed-access", "expires_in": 1800}),
    )]);

    let answer = call(json!({
        "type": "credential_renew",
        "config": config(&base_url),
        "credential": {
            "access_token": "expired-access",
            "refresh_token": "stored-refresh",
            "expires_at": 1_700_000_000,
            "page_id": "selected-page"
        }
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["access_token"], "renewed-access");
    assert_eq!(answer["result"]["refresh_token"], "stored-refresh");
    assert!(answer["result"]["expires_at"].as_u64().unwrap() > 1_700_000_000);
    assert_eq!(answer["result"]["page_id"], "selected-page");
    let requests = received(&receiver, 1);
    assert_eq!(
        request_body(&requests[0])["refresh_token"],
        "stored-refresh"
    );
}

#[test]
fn native_account_actions_use_the_control_api_and_credential() {
    let credential = json!({"access_token": "stored-access", "expires_at": 1_900_000_000});
    let cases = vec![
        (
            json!({"type": "rate", "video_id": "public-video", "rating": "like"}),
            "like/like",
            json!({"target": {"videoId": "public-video"}}),
        ),
        (
            json!({"type": "subscribe", "channel_id": "channel"}),
            "subscription/subscribe",
            json!({"channelIds": ["channel"], "params": "EgIIAhgA"}),
        ),
        (
            json!({"type": "unsubscribe", "channel_id": "channel"}),
            "subscription/unsubscribe",
            json!({"channelIds": ["channel"], "params": "CgIIAhgA"}),
        ),
        (
            json!({"type": "watch_later_add", "video_id": "public-video"}),
            "browse/edit_playlist",
            json!({"playlistId": "WL", "actions": [{"action": "ACTION_ADD_VIDEO", "addedVideoId": "public-video"}]}),
        ),
        (
            json!({"type": "watch_later_remove", "video_id": "public-video"}),
            "browse/edit_playlist",
            json!({"playlistId": "WL", "actions": [{"action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID", "removedVideoId": "public-video"}]}),
        ),
    ];

    for (mut request, path, expected_body) in cases {
        let (base_url, receiver) = mock_server(vec![(200, json!({}))]);
        request["config"] = config(&base_url);
        request["credential"] = credential.clone();
        let answer = call(request);
        assert_eq!(answer["ok"], true);
        let requests = received(&receiver, 1);
        assert!(requests[0].starts_with(&format!("POST /youtubei/v1/{path}?")));
        assert!(requests[0].contains("Authorization: Bearer stored-access"));
        let mut body = request_body(&requests[0]);
        body.as_object_mut().unwrap().remove("context");
        assert_eq!(body, expected_body);
    }
}

#[test]
fn public_player_retries_an_ok_answer_with_no_streams() {
    let (base_url, receiver) = mock_server(vec![
        (
            200,
            json!({"responseContext": {"visitorData": "first-anonymous-visitor"}}),
        ),
        (
            200,
            json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
                "responseContext": {"visitorData": "second-anonymous-visitor"}
            }),
        ),
        (
            200,
            json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
                "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
            }),
        ),
    ]);

    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(
        answer["result"]["streamingData"]["hlsManifestUrl"],
        "https://media.example.invalid/master.m3u8"
    );
    let requests = received(&receiver, 3);
    assert_eq!(
        request_body(&requests[2])["context"]["client"]["visitorData"],
        "second-anonymous-visitor"
    );
}

#[test]
fn public_player_returns_the_last_gate_after_its_retries() {
    let gate = |visitor: &str| {
        json!({
            "playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Please sign in"},
            "responseContext": {"visitorData": visitor}
        })
    };
    let (base_url, receiver) = mock_server(vec![
        (
            200,
            json!({"responseContext": {"visitorData": "first-anonymous-visitor"}}),
        ),
        (200, gate("second-anonymous-visitor")),
        (200, gate("third-anonymous-visitor")),
    ]);

    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["playabilityStatus"]["status"], "LOGIN_REQUIRED");
    assert_eq!(answer["result"]["playabilityStatus"]["reason"], "Please sign in");
    received(&receiver, 3);
}

#[test]
fn public_player_parser_still_rejects_an_ok_answer_without_a_video_id() {
    let answer = call(json!({
        "type": "parse_player",
        "json": {"playabilityStatus": {"status": "OK"}}
    }));

    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "invalid_response");
}

#[test]
fn public_player_keeps_a_gate_answer_when_the_retry_fails() {
    let (base_url, receiver) = mock_server(vec![
        (
            200,
            json!({"responseContext": {"visitorData": "first-anonymous-visitor"}}),
        ),
        (
            200,
            json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Please sign in"}}),
        ),
        (500, json!({})),
    ]);

    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["playabilityStatus"]["status"], "LOGIN_REQUIRED");
    assert_eq!(answer["result"]["playabilityStatus"]["reason"], "Please sign in");
    received(&receiver, 3);
}

#[test]
fn public_player_retries_a_repeated_challenge_with_the_rotated_visitor() {
    let challenge = |visitor: &str| {
        json!({
            "playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you’re not a bot"},
            "responseContext": {"visitorData": visitor}
        })
    };
    let (base_url, receiver) = mock_server(vec![
        (
            200,
            json!({"responseContext": {"visitorData": "first-anonymous-visitor"}}),
        ),
        (200, challenge("second-anonymous-visitor")),
        (200, challenge("third-anonymous-visitor")),
        (
            200,
            json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
                "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
            }),
        ),
    ]);

    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["playabilityStatus"]["status"], "OK");
    assert_eq!(
        answer["result"]["streamingData"]["hlsManifestUrl"],
        "https://media.example.invalid/master.m3u8"
    );
    let requests = received(&receiver, 4);
    assert_eq!(
        request_body(&requests[1])["context"]["client"]["visitorData"],
        "first-anonymous-visitor"
    );
    assert_eq!(
        request_body(&requests[2])["context"]["client"]["visitorData"],
        "second-anonymous-visitor"
    );
    assert_eq!(
        request_body(&requests[3])["context"]["client"]["visitorData"],
        "third-anonymous-visitor"
    );
    assert!(
        requests
            .iter()
            .all(|request| !request.contains("Authorization:"))
    );
}

#[test]
fn public_player_parser_accepts_a_challenge_answer_without_video_details() {
    let answer = call(json!({
        "type": "parse_player",
        "json": {"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you’re not a bot"}}
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["video_id"], "");
    assert_eq!(answer["result"]["formats"].as_array().unwrap().len(), 0);
}

#[test]
fn public_replace_n_encodes_a_solved_value_that_needs_it() {
    let playback = json!({
        "video_id": "public-video",
        "duration_seconds": 60.0,
        "formats": [{
            "itag": "140", "url": "https://stream.example.invalid/audio.mp4?n=challenge&sig=abc",
            "mime_type": "audio/mp4; codecs=\"mp4a.40.2\"", "content": "audio_only"
        }],
        "watchtime_url": null
    });
    let replaced = call(json!({
        "type": "replace_n",
        "playback": playback,
        "solved": {"challenge": "a&b=c+d%20 e"}
    }));
    assert_eq!(replaced["ok"], true);
    assert_eq!(
        replaced["result"]["formats"][0]["url"],
        "https://stream.example.invalid/audio.mp4?n=a%26b%3Dc%2Bd%2520%20e&sig=abc"
    );
}

#[test]
fn public_hls_master_skips_an_audio_stream_without_byte_ranges() {
    let playback = json!({
        "video_id": "public-video",
        "duration_seconds": 60.0,
        "formats": [
            {
                "itag": "140", "url": "https://stream.example.invalid/audio.mp4?n=challenge",
                "mime_type": "audio/mp4; codecs=\"mp4a.40.2\"", "bitrate": 128000,
                "content": "audio_only"
            },
            {
                "itag": "139", "url": "https://stream.example.invalid/audio-low.mp4",
                "mime_type": "audio/mp4; codecs=\"mp4a.40.5\"", "bitrate": 48000,
                "init_range": "0-599", "index_range": "600-899", "content_length": 900000,
                "content": "audio_only"
            },
            {
                "itag": "137", "url": "https://stream.example.invalid/video.mp4",
                "mime_type": "video/mp4; codecs=\"avc1.640028\"", "bitrate": 5000000,
                "width": 1920, "height": 1080,
                "init_range": "0-699", "index_range": "700-1199", "content_length": 5000000,
                "content": "video_only"
            }
        ],
        "watchtime_url": null
    });
    let master = call(json!({"type": "hls_master", "playback": playback}));
    assert_eq!(master["ok"], true);
    assert!(master["result"]["media"][0]["content"].as_str().unwrap().contains("audio-low.mp4"));
}

#[test]
fn public_hls_master_reports_an_audio_stream_without_byte_ranges() {
    let playback = json!({
        "video_id": "public-video",
        "duration_seconds": 60.0,
        "formats": [
            {
                "itag": "140", "url": "https://stream.example.invalid/audio.mp4",
                "mime_type": "audio/mp4; codecs=\"mp4a.40.2\"", "content": "audio_only"
            },
            {
                "itag": "137", "url": "https://stream.example.invalid/video.mp4",
                "mime_type": "video/mp4; codecs=\"avc1.640028\"", "width": 1920, "height": 1080,
                "init_range": "0-699", "index_range": "700-1199", "content_length": 5000000,
                "content": "video_only"
            }
        ],
        "watchtime_url": null
    });
    let master = call(json!({"type": "hls_master", "playback": playback}));
    assert_eq!(master["ok"], false);
    assert_eq!(master["error"]["code"], "invalid_input");
    assert!(master["error"]["message"].as_str().unwrap().contains("byte ranges"));
}

#[test]
fn public_player_parser_returns_typed_chapters_and_storyboards() {
    let answer = call(json!({
        "type": "parse_player",
        "json": {
            "videoDetails": {
                "videoId": "tutorial01",
                "lengthSeconds": "60",
                "shortDescription": "0:00 Intro\n0:20 Middle\n0:40 End",
                "thumbnail": {"thumbnails": [{"url": "https://i.ytimg.com/vi/tutorial01/cover.jpg", "width": 336, "height": 188}]}
            },
            "storyboards": {"playerStoryboardSpecRenderer": {
                "spec": "https://i.ytimg.com/sb/tutorial01/storyboard3_L$L/$N.jpg|160#90#6#3#2#10000#M$M#rs$signature"
            }}
        }
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["chapters"].as_array().unwrap().len(), 3);
    assert_eq!(answer["result"]["chapters"][0]["title"], "Intro");
    assert_eq!(answer["result"]["chapters"][0]["start_seconds"], 0.0);
    assert_eq!(answer["result"]["chapters"][0]["end_seconds"], 20.0);
    assert_eq!(
        answer["result"]["chapters"][1]["thumbnails"][0]["sprite"]["x"],
        320
    );
    assert_eq!(
        answer["result"]["chapters"][1]["thumbnails"][0]["sprite"]["y"],
        0
    );
    assert_eq!(answer["result"]["storyboard"]["interval_seconds"], 10.0);
    assert_eq!(
        answer["result"]["storyboard"]["sheets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(answer["result"]["opening_thumbnail"]["width"], 336);
}

#[test]
fn live_anonymous_typed_metadata() {
    if std::env::var_os("YOUTUBETV_LIVE_TESTS").is_none() {
        return;
    }
    let player = call(json!({"type": "player", "video_id": "rfscVS0vtbw"}));
    assert_eq!(player["ok"], true);
    let parsed = call(json!({"type": "parse_player", "json": player["result"]}));

    assert_eq!(parsed["ok"], true);
    assert!(parsed["result"]["duration_seconds"].as_f64().unwrap() > 0.0);
    assert!(parsed["result"]["chapters"].as_array().unwrap().len() >= 3);
    assert_eq!(parsed["result"]["chapters"][0]["start_seconds"], 0.0);
    assert!(
        parsed["result"]["storyboard"]["sheets"]
            .as_array()
            .is_some_and(|sheets| !sheets.is_empty())
    );
}

#[test]
fn public_player_parser_keeps_a_challenge_answer_and_its_reason() {
    let answer = call(json!({
        "type": "parse_player",
        "json": {
            "playabilityStatus": {
                "status": "LOGIN_REQUIRED",
                "errorScreen": {"playerErrorMessageRenderer": {
                    "reason": {"runs": [{"text": "Sign in to confirm you’re not a bot"}]}
                }}
            }
        }
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["playability"]["status"], "LOGIN_REQUIRED");
    assert_eq!(
        answer["result"]["playability"]["reason"],
        "Sign in to confirm you’re not a bot"
    );
    assert_eq!(answer["result"]["formats"].as_array().unwrap().len(), 0);
}

#[test]
fn public_hls_operations_include_the_manifest_challenge() {
    let playback = json!({
        "video_id": "public-video",
        "duration_seconds": 60.0,
        "formats": [],
        "watchtime_url": null,
        "hls_manifest_url": "https://manifest.example.invalid/master.m3u8?n=manifest-challenge&expire=1900000000"
    });
    let n = call(json!({"type": "n_parameters", "playback": playback}));
    assert_eq!(n["ok"], true);
    assert_eq!(n["result"], json!(["manifest-challenge"]));

    let replaced = call(json!({
        "type": "replace_n",
        "playback": playback,
        "solved": {"manifest-challenge": "solved"}
    }));
    assert_eq!(replaced["ok"], true);
    assert_eq!(
        replaced["result"]["hls_manifest_url"],
        "https://manifest.example.invalid/master.m3u8?n=solved&expire=1900000000"
    );
}

#[test]
fn public_hls_master_skips_drm_protected_streams() {
    let playback = json!({
        "video_id": "public-video",
        "duration_seconds": 60.0,
        "formats": [
            {
                "itag": "140", "url": "https://stream.example.invalid/audio.mp4",
                "mime_type": "audio/mp4; codecs=\"mp4a.40.2\"", "bitrate": 128000,
                "init_range": "0-599", "index_range": "600-899", "content_length": 900000,
                "content": "audio_only"
            },
            {
                "itag": "137", "url": "https://stream.example.invalid/video.mp4",
                "mime_type": "video/mp4; codecs=\"avc1.640028\"", "bitrate": 5000000,
                "width": 1920, "height": 1080,
                "init_range": "0-699", "index_range": "700-1199", "content_length": 5000000,
                "drm_families": ["FAIRPLAY"],
                "content": "video_only"
            },
            {
                "itag": "136", "url": "https://stream.example.invalid/video-720.mp4",
                "mime_type": "video/mp4; codecs=\"avc1.4D401F\"", "bitrate": 2500000,
                "width": 1280, "height": 720,
                "init_range": "0-699", "index_range": "700-1199", "content_length": 2500000,
                "content": "video_only"
            }
        ],
        "watchtime_url": null
    });
    let master = call(json!({"type": "hls_master", "playback": playback}));
    assert_eq!(master["ok"], true);
    assert!(master["result"]["master"].as_str().unwrap().contains("video-136.m3u8"));
    assert!(!master["result"]["master"].as_str().unwrap().contains("video-137.m3u8"));
}
