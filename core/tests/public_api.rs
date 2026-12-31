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
        (200, json!({"page": "/s/player/abc123def/"})),
        (200, json!({"script": "var s={signatureTimestamp:20802};"})),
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
        "signed_in": true,
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["authenticated"], true);
    let requests = received(&receiver, 4);
    assert!(
        requests[0].starts_with("POST /o/oauth2/token?")
            || requests[0].starts_with("POST /o/oauth2/token ")
    );
    assert!(requests[1].starts_with("GET /tv"));
    assert!(requests[2].starts_with("GET /s/player/abc123def/tv-player-ias.vflset/"));
    assert!(requests[3].starts_with("POST /youtubei/v1/player?"));
    assert!(requests[3].contains("Authorization: Bearer stored-access"));
    assert_eq!(
        request_body(&requests[3])["context"]["client"]["clientName"],
        "TVHTML5"
    );
    assert_eq!(
        request_body(&requests[3])["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"],
        20802
    );
}

#[test]
fn sabr_preserves_quality_options_and_never_sends_an_account_for_guest_playback() {
    let format = |itag: u32, mime: &str, height: u32| {
        json!({
            "itag": itag, "mimeType": mime, "height": height, "lastModified": "12345",
            "width": 1920, "fps": 60, "bitrate": 123456, "approxDurationMs": "60000",
            "initRange": {"start": "0", "end": "29"},
            "indexRange": {"start": "30", "end": "139"}, "contentLength": "20000"
        })
    };
    let mut hdr = format(701, "video/mp4; codecs=\"av01.0.13M.10\"", 2160);
    hdr["colorInfo"] =
        json!({"transferCharacteristics": "COLOR_TRANSFER_CHARACTERISTICS_SMPTEST2084"});
    let answer = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "demo", "lengthSeconds": "60"},
        "playerConfig": {"mediaCommonConfig": {"mediaUstreamerRequestConfig": {
            "videoPlaybackUstreamerConfig": "YWJj"
        }}},
        "streamingData": {
            "serverAbrStreamingUrl": "https://r1.googlevideo.com/videoplayback?n=media",
            "formats": [{"itag": 18, "url": "https://media.example.invalid/file?n=file"}],
            "adaptiveFormats": [
                hdr,
                format(137, "video/mp4; codecs=\"avc1.640028\"", 1080),
                format(315, "video/webm; codecs=\"vp9\"", 2160),
                format(140, "audio/mp4; codecs=\"mp4a.40.2\"", 0)
            ]
        }
    });
    for anonymous in [true, false] {
        let (base, receiver) = mock_server(vec![(200, answer.clone())]);
        let result = call(json!({
            "config": config(&base), "type": "player", "video_id": "demo",
            "signature_timestamp": 20802, "anonymous_sabr": anonymous, "sabr": "host",
            "credential": {"access_token": "stored-access", "expires_at": 1_900_000_000},
            "delivery_av1": !anonymous
        }));
        let player = &result["result"];
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(player["authenticated"], !anonymous);
        assert_eq!(player["delivery_transport"], "sabr");
        assert_eq!(player["delivery_n"], json!(["media"]));
        assert_eq!(
            player["delivery_max_height"],
            if anonymous { 1080 } else { 2160 }
        );
        assert_eq!(player["challenges"], json!([]));
        let request = &received(&receiver, 1)[0];
        assert_eq!(
            request.contains("Authorization: Bearer stored-access"),
            !anonymous
        );
        assert_eq!(
            request_body(request)["context"]["client"]["clientName"],
            "TVHTML5"
        );
        let master = player["delivery_manifest_url"].as_str().unwrap();
        let base = master.strip_suffix("/master.m3u8").unwrap();
        assert!(base.starts_with("http://127.0.0.1:"));
        let formats = player["playback"]["formats"].as_array().unwrap();
        assert_eq!(formats.len(), 2);
        for (i, f) in formats.iter().enumerate() {
            assert_eq!(f["url"], format!("{base}/files/{i}"));
        }
        let manifest = ureq::get(master).call().unwrap().into_string().unwrap();
        assert_eq!(manifest.contains("VIDEO-RANGE=PQ"), !anonymous);
        assert!(!manifest.contains("vp9"));
        assert!(!manifest.contains("googlevideo.com"));
        assert!(manifest.contains("avc1.640028"));
    }
}

#[test]
fn a_remote_proxy_can_keep_the_upstream_hls_manifest_and_skip_local_delivery() {
    let upstream = "https://media.example.invalid/source.m3u8";
    let (base, receiver) = mock_server(vec![(
        200,
        json!({
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {"videoId": "demo", "lengthSeconds": "60"},
            "streamingData": {"hlsManifestUrl": upstream, "adaptiveFormats": [
                {"itag": 137, "url": "https://media.example.invalid/v", "mimeType": "video/mp4; codecs=\"avc1.640028\"",
                 "initRange": {"start":"0","end":"99"}, "indexRange":{"start":"100","end":"199"}, "contentLength":"1000"},
                {"itag": 140, "url": "https://media.example.invalid/a", "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                 "initRange": {"start":"0","end":"99"}, "indexRange":{"start":"100","end":"199"}, "contentLength":"1000"}
            ]}
        }),
    )]);
    let result = call(json!({
        "type": "player", "config": config(&base), "video_id": "demo",
        "visitor_data": "test-visitor", "signed_in": false, "delivery": false
    }));
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(
        result["result"]["streamingData"]["hlsManifestUrl"],
        upstream
    );
    assert_eq!(result["result"]["playback"]["hls_manifest_url"], upstream);
    assert!(result["result"].get("delivery_manifest_url").is_none());
    assert!(!received(&receiver, 1)[0].contains("Authorization:"));
}

#[test]
fn player_defaults_to_the_account_and_explicit_sign_in_overrides_anonymous_first() {
    for explicit in [false, true] {
        let (base_url, receiver) = mock_server(vec![(
            200,
            json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
                "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
            }),
        )]);
        let mut request = json!({
            "type": "player",
            "config": config(&base_url),
            "credential": {"access_token": "stored-access", "expires_at": 1_900_000_000},
            "signature_timestamp": 20802,
            "video_id": "public-video"
        });
        if explicit {
            request["signed_in"] = json!(true);
            request["anonymous_first"] = json!(true);
        }
        let answer = call(request);
        assert_eq!(answer["ok"], true, "{answer}");
        assert_eq!(answer["result"]["authenticated"], true);
        let requests = received(&receiver, 1);
        assert!(requests[0].starts_with("POST /youtubei/v1/player?"));
        assert!(requests[0].contains("Authorization: Bearer stored-access"));
        assert_eq!(
            request_body(&requests[0])["context"]["client"]["clientName"],
            "TVHTML5"
        );
    }
}

#[test]
fn player_can_try_anonymous_first_with_a_credential() {
    let (base_url, receiver) = mock_server(vec![
        (200, json!({"responseContext": {"visitorData": "anonymous-visitor"}})),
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
        "anonymous_first": true,
        "video_id": "public-video"
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["authenticated"], false);
    assert_eq!(
        answer["result"]["streamingData"]["hlsManifestUrl"],
        "https://media.example.invalid/master.m3u8"
    );
    let requests = received(&receiver, 2);
    assert!(requests[0].starts_with("POST /youtubei/v1/visitor_id"));
    assert!(requests[1].starts_with("POST /youtubei/v1/player?"));
    assert!(requests.iter().all(|request| !request.contains("Authorization:")));
    assert!(requests.iter().all(|request| !request.contains("/tv")));
    assert_eq!(
        request_body(&requests[1])["context"]["client"]["clientName"],
        "VISIONOS"
    );
}

#[test]
fn explicit_anonymous_playback_never_uses_the_account_even_at_a_gate() {
    let (base_url, receiver) = mock_server(vec![
        (200, json!({"responseContext": {"visitorData": "anonymous-visitor"}})),
        (
            200,
            json!({
                "playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"}
            }),
        ),
    ]);
    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "credential": {"access_token": "stored-access", "expires_at": 1_900_000_000},
        "signed_in": false,
        "anonymous_first": true,
        "video_id": "public-video"
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["authenticated"], false);
    assert_eq!(answer["result"]["playabilityStatus"]["status"], "LOGIN_REQUIRED");
    let requests = received(&receiver, 2);
    assert!(requests.iter().all(|request| !request.contains("Authorization:")));
}

#[test]
fn player_uses_the_credential_when_the_anonymous_answer_is_gated() {
    // After the gate, Core fetches the TV script timestamp and requests signed-in playback.
    let gate = (
        200,
        json!({
            "playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm"},
            "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"}
        }),
    );
    // Each anonymous challenge retry asks for a fresh visitor first.
    let visitor = (200, json!({"responseContext": {"visitorData": "anonymous-visitor"}}));
    let (base_url, receiver) = mock_server(vec![
        visitor.clone(),
        gate.clone(),
        visitor.clone(),
        gate.clone(),
        visitor,
        gate,
        (200, json!({"page": "/s/player/abc123def/"})),
        (200, json!({"script": "var s={signatureTimestamp:20802};"})),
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
        "anonymous_first": true,
        "video_id": "public-video"
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["authenticated"], true);
    // The anonymous answer is retried with fresh visitors, then the account is asked.
    let requests = received(&receiver, 9);
    assert!(requests[0].starts_with("POST /youtubei/v1/visitor_id"));
    assert!(requests[1].starts_with("POST /youtubei/v1/player?"));
    assert!(requests[3].starts_with("POST /youtubei/v1/player?"));
    assert!(requests[5].starts_with("POST /youtubei/v1/player?"));
    assert!(requests[6].starts_with("GET /tv"));
    assert!(requests[7].starts_with("GET /s/player/abc123def/tv-player-ias.vflset/"));
    assert!(requests[8].contains("Authorization: Bearer stored-access"));
    assert_eq!(
        request_body(&requests[8])["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"],
        20802
    );
}

#[test]
fn player_keeps_an_unplayable_anonymous_verdict_without_asking_the_account() {
    // UNPLAYABLE is the verdict on the video, not a sign-in gate: the account is not asked.
    let (base_url, receiver) = mock_server(vec![
        (200, json!({"responseContext": {"visitorData": "anonymous-visitor"}})),
        (
            200,
            json!({
                "playabilityStatus": {"status": "UNPLAYABLE", "reason": "This video is unavailable"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"}
            }),
        ),
    ]);
    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "credential": {"access_token": "stored-access", "expires_at": 1_900_000_000},
        "anonymous_first": true,
        "video_id": "public-video"
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["authenticated"], false);
    assert_eq!(answer["result"]["playabilityStatus"]["status"], "UNPLAYABLE");
    let requests = received(&receiver, 2);
    assert!(requests.iter().all(|request| !request.contains("Authorization:")));
    assert!(requests.iter().all(|request| !request.contains("/tv")));
}

#[test]
fn player_propagates_a_refused_credential_from_the_gated_fallback() {
    // The anonymous answer is gated and the account's credential is expired: the core returns
    // `auth_required` (with its status) so the host renews the credential and retries.
    let gate = (
        200,
        json!({
            "playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm"},
            "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"}
        }),
    );
    let visitor = (200, json!({"responseContext": {"visitorData": "anonymous-visitor"}}));
    let (base_url, receiver) = mock_server(vec![
        visitor.clone(),
        gate.clone(),
        visitor.clone(),
        gate.clone(),
        visitor,
        gate,
        (200, json!({"page": "/s/player/abc123def/"})),
        (200, json!({"script": "var s={signatureTimestamp:20802};"})),
        (401, json!({"error": {"message": "expired"}})),
    ]);
    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "credential": {"access_token": "expired-access", "expires_at": 1_700_000_000},
        "anonymous_first": true,
        "video_id": "public-video"
    }));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "auth_required", "{answer}");
    assert_eq!(answer["error"]["status"], 401, "{answer}");
    let requests = received(&receiver, 9);
    assert!(requests[8].contains("Authorization: Bearer expired-access"));
}

#[test]
fn player_uses_the_account_when_the_gated_fallback_is_cipher_only() {
    // An age-restricted video: the anonymous answer is a sign-in gate, the account answer is
    // OK with only ciphered formats. That is still the account serving the video; `resolve`
    // completes it with the TV player script.
    let gate = (
        200,
        json!({
            "playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm your age"},
            "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"}
        }),
    );
    let visitor = (200, json!({"responseContext": {"visitorData": "anonymous-visitor"}}));
    let (base_url, receiver) = mock_server(vec![
        visitor.clone(),
        gate.clone(),
        visitor.clone(),
        gate.clone(),
        visitor,
        gate,
        (200, json!({"page": "/s/player/abc123def/"})),
        (200, json!({"script": "var s={signatureTimestamp:20802};"})),
        (
            200,
            json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
                "streamingData": {"adaptiveFormats": [
                    {"itag": 137, "signatureCipher": "s=abc&sp=sig&url=https%3A%2F%2Fstream.example.invalid%2Fv.mp4%3Fn%3Dxyz", "mimeType": "video/mp4"}
                ]}
            }),
        ),
    ]);
    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "credential": {"access_token": "stored-access", "expires_at": 1_900_000_000},
        "anonymous_first": true,
        "video_id": "public-video"
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["authenticated"], true, "{answer}");
    assert_eq!(answer["result"]["playabilityStatus"]["status"], "OK");
    let requests = received(&receiver, 9);
    assert!(requests[8].contains("Authorization: Bearer stored-access"));
    assert_eq!(
        request_body(&requests[8])["playbackContext"]["contentPlaybackContext"]["signatureTimestamp"],
        20802
    );
}

#[test]
fn a_signed_in_verdict_never_falls_through_to_public_playback() {
    let (base_url, receiver) = mock_server(vec![
        (200, json!({"page": "/s/player/abc123def/"})),
        (200, json!({"script": "var s={signatureTimestamp:20802};"})),
        (
            200,
            json!({
                "playabilityStatus": {"status": "UNPLAYABLE"},
                "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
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
        "signed_in": true,
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(
        answer["result"]["playabilityStatus"]["status"],
        "UNPLAYABLE"
    );
    assert_eq!(answer["result"]["authenticated"], true);
    let requests = received(&receiver, 3);
    assert!(requests[2].contains("Authorization: Bearer stored-access"));
    assert!(receiver.try_recv().is_err());
}

#[test]
fn cipher_only_playback_is_resolved_in_the_same_account() {
    let (base_url, receiver) = mock_server(vec![
        (200, json!({"page": "/s/player/abc123def/"})),
        (200, json!({"script": "var s={signatureTimestamp:20802};"})),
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
        "signed_in": true,
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["authenticated"], true);
    assert_eq!(
        answer["result"]["streamingData"]["adaptiveFormats"][0]["signatureCipher"],
        "cipher"
    );
    let requests = received(&receiver, 3);
    assert!(requests[2].contains("Authorization: Bearer stored-access"));
    assert!(receiver.try_recv().is_err());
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
    let (base_url, receiver) = mock_server(vec![
        (200, json!({"page": "/s/player/abc123def/"})),
        (200, json!({"script": "var s={signatureTimestamp:20802};"})),
        (401, json!({"error": {"message": "expired"}})),
    ]);
    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "credential": {"access_token": "expired-access", "expires_at": 1_700_000_000},
        "signed_in": true,
        "video_id": "public-video"
    }));

    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "auth_required");
    assert_eq!(answer["error"]["status"], 401);
    received(&receiver, 3);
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
    assert_eq!(
        answer["result"]["playabilityStatus"]["status"],
        "LOGIN_REQUIRED"
    );
    assert_eq!(
        answer["result"]["playabilityStatus"]["reason"],
        "Please sign in"
    );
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
    assert_eq!(
        answer["result"]["playabilityStatus"]["status"],
        "LOGIN_REQUIRED"
    );
    assert_eq!(
        answer["result"]["playabilityStatus"]["reason"],
        "Please sign in"
    );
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
    assert!(
        master["result"]["media"][0]["content"]
            .as_str()
            .unwrap()
            .contains("audio-low.mp4")
    );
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
    assert!(
        master["error"]["message"]
            .as_str()
            .unwrap()
            .contains("byte ranges")
    );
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
    // A live test, ignored unless `YOUTUBETV_LIVE_TESTS` is set; run with `-- --ignored`.
    if std::env::var_os("YOUTUBETV_LIVE_TESTS").is_none() {
        eprintln!("skipped: set YOUTUBETV_LIVE_TESTS=1 to run the live metadata test");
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
    assert!(
        master["result"]["master"]
            .as_str()
            .unwrap()
            .contains("video-136.m3u8")
    );
    assert!(
        !master["result"]["master"]
            .as_str()
            .unwrap()
            .contains("video-137.m3u8")
    );
}

fn page(name: &str, value: &Value) -> String {
    format!("<html><script>var {name} = {};</script></html>", value)
}

#[test]
fn content_kind_comes_from_player_signals_only() {
    // A live stream: isLiveContent in video details.
    let live = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "public-video", "lengthSeconds": "0", "isLiveContent": true}
    }}));
    assert_eq!(live["result"]["content_kind"]["kind"], "stream");
    assert_eq!(live["result"]["content_kind"]["source"], "is_live_content");

    // Upcoming: microformat live-broadcast details say not live yet.
    let upcoming = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "LIVE_STREAM_OFFLINE"},
        "videoDetails": {"videoId": "public-video", "lengthSeconds": "0", "isLiveContent": true},
        "microformat": {"playerMicroformatRenderer": {"liveBroadcastDetails": {"isLiveNow": false, "startTimestamp": "2027-01-02T03:04:05+00:00"}}}
    }}));
    assert_eq!(upcoming["result"]["content_kind"]["kind"], "stream");
    assert_eq!(upcoming["result"]["is_upcoming"], true);
    assert_eq!(upcoming["result"]["scheduled_start"], 1798859045_u64);

    // A movie: watch-page category "Movies".
    let movie = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "public-video", "lengthSeconds": "5690"},
        "microformat": {"playerMicroformatRenderer": {"category": "Movies", "publishDate": "2026-09-10T21:00:32-07:00"}}
    }}));
    assert_eq!(movie["result"]["content_kind"]["kind"], "movie");
    assert_eq!(movie["result"]["content_kind"]["source"], "category");
    assert_eq!(
        movie["result"]["published_date"],
        "2026-09-10T21:00:32-07:00"
    );
    assert_eq!(movie["result"]["published_at"], 1789099232_u64);

    // A Short: eligible and portrait formats.
    let short = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "public-video", "lengthSeconds": "17"},
        "microformat": {"playerMicroformatRenderer": {"category": "Entertainment", "isShortsEligible": true}},
        "streamingData": {"adaptiveFormats": [{"itag": 137, "url": "https://stream.example.invalid/v.mp4", "mimeType": "video/mp4", "width": 1080, "height": 1920}]}
    }}));
    assert_eq!(short["result"]["content_kind"]["kind"], "short");
    assert_eq!(short["result"]["content_kind"]["source"], "shorts_eligible");

    // A plain video with details only, no microformat: unknown, never guessed.
    let plain = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "public-video", "lengthSeconds": "213"}
    }}));
    assert_eq!(plain["result"]["content_kind"]["kind"], "unknown");
    assert!(plain["result"]["content_kind"].get("source").is_none());
}

#[test]
fn missing_duration_keeps_chapters_and_storyboards() {
    let parsed = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "public-video", "lengthSeconds": "0", "shortDescription": "0:00 Intro\n0:20 Middle\n0:40 End"},
        "storyboards": {"playerStoryboardSpecRenderer": {"spec": "https://i.ytimg.com/sb/public-video/storyboard3_L$L/$N.jpg|160#90#6#3#2#10000#M$M#rs$signature"}},
        "streamingData": {"adaptiveFormats": [{"itag": 140, "url": "https://stream.example.invalid/a.mp4", "mimeType": "audio/mp4", "approxDurationMs": "60000"}]}
    }}));
    assert_eq!(parsed["result"]["duration_seconds"], 60.0);
    assert_eq!(parsed["result"]["chapters"].as_array().unwrap().len(), 3);
    assert_eq!(parsed["result"]["chapters"][2]["end_seconds"], 60.0);
    assert!(
        parsed["result"]["storyboard"]["sheets"]
            .as_array()
            .unwrap()
            .len()
            == 1
    );
}

#[test]
fn cipher_only_formats_are_kept_with_their_dimensions_and_n() {
    let parsed = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "public-video", "lengthSeconds": "60"},
        "streamingData": {"adaptiveFormats": [{
            "itag": 137,
            "signatureCipher": "s=abc%3D&sp=sig&url=https%3A%2F%2Fstream.example.invalid%2Fv.mp4%3Fn%3Dchallenge%26expire%3D1800000000",
            "mimeType": "video/mp4; codecs=\"avc1.640028\"",
            "width": 1920, "height": 1080
        }]}
    }}));
    assert_eq!(parsed["result"]["formats"].as_array().unwrap().len(), 1);
    assert_eq!(
        parsed["result"]["formats"][0]["cipher"]["url"],
        "https://stream.example.invalid/v.mp4?n=challenge&expire=1800000000"
    );
    assert_eq!(parsed["result"]["formats"][0]["cipher"]["s"], "abc=");
    assert!(parsed["result"]["formats"][0].get("url").is_none());
    let n = call(json!({"type": "n_parameters", "playback": parsed["result"]}));
    assert_eq!(n["result"], json!(["challenge"]));
    let replaced = call(
        json!({"type": "replace_n", "playback": parsed["result"], "solved": {"challenge": "solved"}}),
    );
    assert_eq!(
        replaced["result"]["formats"][0]["cipher"]["url"],
        "https://stream.example.invalid/v.mp4?n=solved&expire=1800000000"
    );
}

#[test]
fn malformed_storyboard_from_a_host_does_not_panic() {
    let playback = json!({
        "video_id": "public-video",
        "duration_seconds": 60.0,
        "formats": [],
        "watchtime_url": null,
        "storyboard": {"level": 0, "duration_seconds": 60.0, "interval_seconds": 10.0, "count": 999,
            "width": 160, "height": 90, "columns": 3, "rows": 2, "sheets": ["https://i.ytimg.com/sb/x/M0.jpg"]}
    });
    let answer = call(json!({"type": "hls_master", "playback": playback}));
    assert_eq!(answer["ok"], false);
}

#[test]
fn parser_uses_the_fallback_video_id_for_a_refused_answer() {
    let answer = call(json!({"type": "parse_player", "video_id": "dQw4w9WgXcQ",
        "json": {"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in"}}}));
    assert_eq!(answer["result"]["video_id"], "dQw4w9WgXcQ");
    assert_eq!(answer["result"]["content_kind"]["kind"], "unknown");
}

#[test]
fn parse_cards_reads_tv_lockups_tiles_and_web_cards() {
    let answer = json!({"contents": [
        {"shelfRenderer": {"title": {"simpleText": "Recommended"}, "tvhtml5ShelfRendererType": "TVHTML5_SHELF_RENDERER_TYPE_SHORTS", "content": {"horizontalListRenderer": {"items": [
            {"tileRenderer": {"contentType": "TILE_CONTENT_TYPE_SHORTS", "contentId": "short000001", "onSelectCommand": {"reelWatchEndpoint": {"videoId": "short000001"}}, "metadata": {"tileMetadataRenderer": {"title": {"simpleText": "A Short"}}}}}
        ]}}}},
        {"shelfRenderer": {"title": {"simpleText": "Shows"}, "content": {"horizontalListRenderer": {"items": [
            {"lockupViewModel": {"contentType": "LOCKUP_CONTENT_TYPE_MOVIE", "contentId": "movie000001", "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"watchEndpoint": {"videoId": "movie000001"}}}}}, "contentImage": {"thumbnailViewModel": {"image": {"sources": []}, "overlays": []}}, "metadata": {"lockupMetadataViewModel": {"title": {"content": "A Movie"}}}}},
            {"lockupViewModel": {"contentType": "LOCKUP_CONTENT_TYPE_VIDEO", "contentId": "video000001", "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"watchEndpoint": {"videoId": "video000001"}}}}}, "contentImage": {"thumbnailViewModel": {"image": {"sources": []}, "overlays": [{"thumbnailBottomOverlayViewModel": {"badges": [{"thumbnailBadgeViewModel": {"badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_LIVE", "text": "LIVE"}}]}}]}}, "metadata": {"lockupMetadataViewModel": {"title": {"content": "Live Now"}}}}},
            {"lockupViewModel": {"contentType": "LOCKUP_CONTENT_TYPE_SHOW", "contentId": "PLshow", "metadata": {"lockupMetadataViewModel": {"title": {"content": "A Show"}}}, "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"browseEndpoint": {"browseId": "VLPLshow"}}}}}}}
        ]}}}},
        {"videoRenderer": {"videoId": "video000002", "title": {"runs": [{"text": "Plain"}]}, "thumbnailOverlays": [{"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "3:00"}, "style": "DEFAULT"}}]}},
        {"movieRenderer": {"videoId": "movie000002", "title": {"runs": [{"text": "Movie card"}]}, "lengthText": {"simpleText": "1:34:50"}}},
        {"shortsLockupViewModel": {"entityId": "shorts-shelf-item-short000002", "onTap": {"innertubeCommand": {"reelWatchEndpoint": {"videoId": "short000002"}}}}}
    ]});
    let cards = call(json!({"type": "parse_cards", "json": answer}));
    assert_eq!(cards["ok"], true);
    let items = cards["result"].as_array().unwrap();
    let kinds = items
        .iter()
        .map(|card| {
            (
                card["id"].as_str().unwrap(),
                card["content_kind"]["kind"].as_str().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        vec![
            ("short000001", "short"),
            ("movie000001", "movie"),
            ("video000001", "stream"),
            ("video000002", "video"),
            ("movie000002", "movie"),
            ("short000002", "short")
        ]
    );
    assert_eq!(
        items[0]["shelf"]["kind"],
        "TVHTML5_SHELF_RENDERER_TYPE_SHORTS"
    );
    assert_eq!(items[0]["shelf"]["title"], "Recommended");
    assert_eq!(items[1]["shelf"]["title"], "Shows");
    assert_eq!(items[1]["content_type"], "LOCKUP_CONTENT_TYPE_MOVIE");
    assert_eq!(items[1]["shelf"]["kind"], Value::Null);
    assert_eq!(items[2]["duration_seconds"], Value::Null);
    assert_eq!(items[3]["duration_seconds"], 180.0);
    assert_eq!(items[4]["duration_seconds"], 5690.0);
    // The playlist lockup is not a video card.
    assert!(items.iter().all(|card| card["id"] != "PLshow"));
}

#[test]
fn parse_cards_leaves_untyped_cards_unknown() {
    // A lockup with no content type, no badge style and no reel endpoint gives no kind.
    let cards = call(
        json!({"type": "parse_cards", "json": {"lockupViewModel": {"contentId": "video000001",
        "metadata": {"lockupMetadataViewModel": {"title": {"content": "Untyped"}}},
        "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"watchEndpoint": {"videoId": "video000001"}}}}}}}}),
    );
    assert_eq!(cards["result"][0]["content_kind"]["kind"], "unknown");
    assert!(cards["result"][0]["content_kind"].get("source").is_none());
    // A plain videoRenderer is YouTube's ordinary-video card.
    let cards = call(
        json!({"type": "parse_cards", "json": {"videoRenderer": {"videoId": "video000001", "title": {"simpleText": "Plain"}}}}),
    );
    assert_eq!(cards["result"][0]["content_kind"]["kind"], "video");
    assert_eq!(cards["result"][0]["content_kind"]["source"], "renderer");
}

fn mixed_server(responses: Vec<(u16, &'static str, String)>) -> (String, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for (status, content_type, body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            sender.send(request).unwrap();
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    (format!("http://{address}"), receiver)
}

#[test]
fn video_merges_watch_page_publish_date_chapters_and_kind() {
    let watch_html = format!(
        "{}{}",
        page(
            "ytInitialPlayerResponse",
            &json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "dQw4w9WgXcQ", "lengthSeconds": "213"},
                "microformat": {"playerMicroformatRenderer": {"category": "Music", "publishDate": "2009-10-24T23:57:33-07:00"}}
            })
        ),
        page(
            "ytInitialData",
            &json!({
                "playerOverlays": {"playerOverlayRenderer": {"decoratedPlayerBarRenderer": {"decoratedPlayerBarRenderer": {"playerBar": {"multiMarkersPlayerBarRenderer": {"markersMap": [{"key": "DESCRIPTION_CHAPTERS", "value": {"chapters": [
                    {"chapterRenderer": {"title": {"simpleText": "Intro"}, "timeRangeStartMillis": 0}},
                    {"chapterRenderer": {"title": {"simpleText": "Middle"}, "timeRangeStartMillis": 60000}},
                    {"chapterRenderer": {"title": {"simpleText": "End"}, "timeRangeStartMillis": 120000}}
                ]}}]}}}}}}
            })
        )
    );
    let (base_url, receiver) = mixed_server(vec![
        (200, "application/json", json!({"responseContext": {"visitorData": "anonymous-visitor"}}).to_string()),
        (200, "application/json", json!({
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {"videoId": "dQw4w9WgXcQ", "lengthSeconds": "213", "title": "A Video", "channelId": "UCuAXFkgsw1L7xaCfnd5JJOw", "author": "A Channel"},
            "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
        }).to_string()),
        (200, "text/html", watch_html),
    ]);
    let answer =
        call(json!({"type": "video", "config": config(&base_url), "video_id": "dQw4w9WgXcQ"}));
    assert_eq!(answer["ok"], true);
    let video = &answer["result"];
    assert_eq!(video["id"], "dQw4w9WgXcQ");
    assert_eq!(video["title"], "A Video");
    assert_eq!(video["channel_id"], "UCuAXFkgsw1L7xaCfnd5JJOw");
    assert_eq!(video["channel_title"], "A Channel");
    assert_eq!(video["duration_seconds"], 213.0);
    assert_eq!(video["published_date"], "2009-10-24T23:57:33-07:00");
    assert_eq!(video["published_at"], 1256453853_u64);
    assert_eq!(video["content_kind"]["kind"], "video");
    assert_eq!(video["content_kind"]["source"], "video_details");
    assert_eq!(video["chapters"].as_array().unwrap().len(), 3);
    assert_eq!(video["chapters"][0]["title"], "Intro");
    assert_eq!(video["chapters"][0]["end_seconds"], 60.0);
    assert_eq!(video["sources"], json!(["player", "watch_page"]));
    assert_eq!(video["authenticated"], false);
    let requests = received(&receiver, 3);
    assert!(requests[2].starts_with("GET /watch?v=dQw4w9WgXcQ&hl=en"));
    assert!(
        requests
            .iter()
            .all(|request| !request.contains("Authorization:"))
    );
}

#[test]
fn video_can_skip_the_watch_page_and_keep_the_player_answer_only() {
    let watch_html = format!(
        "{}{}",
        page(
            "ytInitialPlayerResponse",
            &json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "dQw4w9WgXcQ", "lengthSeconds": "213"},
                "microformat": {"playerMicroformatRenderer": {"category": "Music", "publishDate": "2009-10-24T23:57:33-07:00"}}
            })
        ),
        page(
            "ytInitialData",
            &json!({"playerOverlays": {"playerOverlayRenderer": {"decoratedPlayerBarRenderer": {"decoratedPlayerBarRenderer": {"playerBar": {"multiMarkersPlayerBarRenderer": {"markersMap": [{"key": "DESCRIPTION_CHAPTERS", "value": {"chapters": [
                {"chapterRenderer": {"title": {"simpleText": "Intro"}, "timeRangeStartMillis": 0}},
                {"chapterRenderer": {"title": {"simpleText": "Middle"}, "timeRangeStartMillis": 60000}},
                {"chapterRenderer": {"title": {"simpleText": "End"}, "timeRangeStartMillis": 120000}}
            ]}}]}}}}}}})
        )
    );
    let visitor = (
        200,
        "application/json",
        json!({"responseContext": {"visitorData": "anonymous-visitor"}}).to_string(),
    );
    let player = (
        200,
        "application/json",
        json!({
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {"videoId": "dQw4w9WgXcQ", "lengthSeconds": "213", "title": "A Video"},
            "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
        })
        .to_string(),
    );
    let (base_url, _receiver) = mixed_server(vec![
        visitor.clone(),
        player.clone(),
        (200, "text/html", watch_html.clone()),
        visitor,
        player,
        (200, "text/html", watch_html),
    ]);
    let answer = call(
        json!({"type": "video", "config": config(&base_url), "video_id": "dQw4w9WgXcQ", "parts": ["details"]}),
    );
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["title"], "A Video");
    // The publish date is still read from the watch page; chapters follow the parts.
    assert_eq!(
        answer["result"]["published_date"],
        "2009-10-24T23:57:33-07:00"
    );
    assert_eq!(answer["result"]["chapters"], json!([]));
    assert_eq!(answer["result"]["sources"], json!(["player", "watch_page"]));

    // `["player"]` never fetches the watch page, even for the publish date.
    let (base_url, receiver) = mock_server(vec![
        (
            200,
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}),
        ),
        (
            200,
            json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "dQw4w9WgXcQ", "lengthSeconds": "213", "title": "A Video"},
                "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
            }),
        ),
    ]);
    let answer = call(
        json!({"type": "video", "config": config(&base_url), "video_id": "dQw4w9WgXcQ", "parts": ["player"]}),
    );
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["title"], "A Video");
    assert!(answer["result"]["published_date"].is_null());
    assert_eq!(answer["result"]["sources"], json!(["player"]));
    received(&receiver, 2);
}

#[test]
fn video_answers_with_the_refusal_when_youtube_refuses_the_video() {
    let (base_url, _receiver) = mock_server(vec![
        (
            200,
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}),
        ),
        (
            200,
            json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in", "messages": ["Private video"]}}),
        ),
        (
            200,
            json!({"responseContext": {"visitorData": "second-visitor"}}),
        ),
        (
            200,
            json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in", "messages": ["Private video"]}}),
        ),
        (
            200,
            json!({"responseContext": {"visitorData": "third-visitor"}}),
        ),
        (
            200,
            json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in", "messages": ["Private video"]}}),
        ),
    ]);
    let answer =
        call(json!({"type": "video", "config": config(&base_url), "video_id": "dQw4w9WgXcQ"}));
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["id"], "dQw4w9WgXcQ");
    assert_eq!(answer["result"]["availability"]["status"], "LOGIN_REQUIRED");
    assert_eq!(
        answer["result"]["availability"]["messages"],
        json!(["Private video"])
    );
    assert_eq!(answer["result"]["content_kind"]["kind"], "unknown");
}

#[test]
fn channel_reads_a_tv_browse_answer() {
    let browse = json!({"contents": [{"tvSurfaceContentRenderer": {"content": {"sectionListRenderer": {"contents": [{"tvhtml5ShelfRenderer": {"content": {"horizontalListRenderer": {"items": [{"channelHeaderRenderer": {
        "title": {"simpleText": "A Channel"},
        "subtitle": {"runs": [{"text": "@achannel"}, {"text": "•"}, {"text": "1.2M subscribers"}]},
        "avatar": {"thumbnails": [{"url": "https://yt3.ggpht.com/a=s88", "width": 88, "height": 88}]},
        "backgroundImage": {"sources": [{"url": "https://yt3.ggpht.com/banner", "width": 1280, "height": 720}]},
        "selectableDescription": {"selectableTextRenderer": {"compactDescription": {"runs": [{"text": "About this channel ...more"}]}}}
    }}]}}}}]}}}}]});
    let (base_url, receiver) = mock_server(vec![(200, browse)]);
    let answer = call(
        json!({"type": "channel", "config": config(&base_url), "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw"}),
    );
    assert_eq!(answer["ok"], true);
    let channel = &answer["result"];
    assert_eq!(channel["id"], "UCuAXFkgsw1L7xaCfnd5JJOw");
    assert_eq!(channel["title"], "A Channel");
    assert_eq!(channel["handle"], "@achannel");
    assert_eq!(channel["subscriber_label"], "1.2M subscribers");
    assert_eq!(channel["description"], "About this channel");
    assert_eq!(
        channel["thumbnails"][0]["url"],
        "https://yt3.ggpht.com/a=s88"
    );
    assert_eq!(channel["banner"]["url"], "https://yt3.ggpht.com/banner");
    assert_eq!(
        channel["url"],
        "https://www.youtube.com/channel/UCuAXFkgsw1L7xaCfnd5JJOw"
    );
    assert_eq!(channel["sources"], json!(["browse"]));
    let requests = received(&receiver, 1);
    let body = request_body(&requests[0]);
    assert_eq!(body["browseId"], "UCuAXFkgsw1L7xaCfnd5JJOw");
    assert_eq!(body["params"], "EgZ2aWRlb3pyBgQKAjoA");
}

#[test]
fn uploads_lists_the_channel_videos_tab_newest_first_with_its_continuation() {
    // The channel Videos tab: a rich grid of lockup cards (no shelves), newest first, ending
    // in a continuation item. The Shorts and Home tabs are present but not selected.
    let lockup = |id: &str, title: &str| {
        json!({"richItemRenderer": {"content": {"lockupViewModel": {"contentId": id, "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "metadata": {"lockupMetadataViewModel": {"title": {"content": title}}},
            "contentImage": {"thumbnailViewModel": {"image": {"sources": [{"url": format!("https://i.ytimg.com/vi/{id}/hq.jpg"), "width": 336, "height": 188}]}}},
            "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"watchEndpoint": {"videoId": id}}}}}}}}})
    };
    let grid = json!([
        lockup("_1BPya25E08", "Newest upload"),
        lockup("MDqZzH7ORN4", "Second upload"),
        {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "next-page-token"}}}}
    ]);
    let answer = json!({"contents": {"twoColumnBrowseResultsRenderer": {"tabs": [
        {"tabRenderer": {"title": "Home", "content": {"sectionListRenderer": {"contents": [{"shelfRenderer": {"title": {"simpleText": "For You"}}}]}}}},
        {"tabRenderer": {"title": "Videos", "selected": true, "content": {"richGridRenderer": {"contents": grid}}}},
        {"tabRenderer": {"title": "Shorts", "content": {"richGridRenderer": {"contents": [{"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "shorts-token"}}}}]}}}}
    ]}}});
    let (base_url, receiver) = mock_server(vec![(200, answer.clone()), (200, answer)]);
    let first = call(json!({"type": "uploads", "config": config(&base_url), "channel_id": "UCjq9ElqnV7Df6NLb4oDHKqQ"}));
    assert_eq!(first["ok"], true, "{first}");
    let result = &first["result"];
    assert_eq!(result["channel_id"], "UCjq9ElqnV7Df6NLb4oDHKqQ");
    let cards = result["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 2, "{cards:?}");
    assert_eq!(cards[0]["id"], "_1BPya25E08");
    assert_eq!(cards[0]["title"], "Newest upload");
    assert_eq!(cards[1]["id"], "MDqZzH7ORN4");
    assert!(cards[0]["shelf"].is_null(), "Videos tab cards have no shelf");
    assert_eq!(result["continuation"], "next-page-token");
    let requests = received(&receiver, 1);
    let body = request_body(&requests[0]);
    assert_eq!(body["browseId"], "UCjq9ElqnV7Df6NLb4oDHKqQ");
    assert_eq!(body["params"], "EgZ2aWRlb3PyBgQKAjoA");
    assert_eq!(body["context"]["client"]["clientName"], "WEB");

    // The continuation page asks with the token and returns the next page's cards.
    let second = call(json!({"type": "uploads", "config": config(&base_url), "channel_id": "UCjq9ElqnV7Df6NLb4oDHKqQ", "continuation": "next-page-token"}));
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(second["result"]["cards"][0]["id"], "_1BPya25E08");
    let requests = received(&receiver, 1);
    let body = request_body(&requests[0]);
    assert_eq!(body["continuation"], "next-page-token");
    assert!(body["browseId"].is_null());

    // An invalid channel id is invalid input.
    let bad = call(json!({"type": "uploads", "channel_id": "not-a-channel"}));
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["error"]["code"], "invalid_input");
}

#[test]
fn uploads_rejects_a_non_object_answer_and_ignores_other_tabs_continuations() {
    // A non-object top level is an unreadable answer, not empty success.
    let (base_url, _receiver) = mock_server(vec![(200, json!([]))]);
    let answer = call(json!({"type": "uploads", "config": config(&base_url), "channel_id": "UCjq9ElqnV7Df6NLb4oDHKqQ"}));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "invalid_response");

    // A Suggested shelf before the Videos tab carries its own token; only the selected
    // Videos tab's grid token is returned.
    let answer = json!({"contents": {"twoColumnBrowseResultsRenderer": {"tabs": [
        {"tabRenderer": {"title": "Home", "content": {"sectionListRenderer": {"contents": [
            {"shelfRenderer": {"title": {"simpleText": "Suggested"}, "content": {"horizontalListRenderer": {"items": [
                {"lockupViewModel": {"contentId": "sug00000001", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                    "metadata": {"lockupMetadataViewModel": {"title": {"content": "Suggested video"}}},
                    "contentImage": {"thumbnailViewModel": {"image": {"sources": []}}},
                    "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"watchEndpoint": {"videoId": "sug00000001"}}}}}}},
                {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "more-suggestions"}}}}
            ]}}}}
        ]}}}},
        {"tabRenderer": {"title": "Videos", "selected": true, "content": {"richGridRenderer": {"contents": [
            {"richItemRenderer": {"content": {"lockupViewModel": {"contentId": "vid00000001", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                "metadata": {"lockupMetadataViewModel": {"title": {"content": "Videos item"}}},
                "contentImage": {"thumbnailViewModel": {"image": {"sources": []}}},
                "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"watchEndpoint": {"videoId": "vid00000001"}}}}}}}}},
            {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "more-uploads"}}}}
        ]}}}}
    ]}}});
    let (base_url, _receiver) = mock_server(vec![(200, answer)]);
    let first = call(json!({"type": "uploads", "config": config(&base_url), "channel_id": "UCjq9ElqnV7Df6NLb4oDHKqQ"}));
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["result"]["continuation"], "more-uploads");
    assert_eq!(first["result"]["cards"].as_array().unwrap().len(), 1);
    assert_eq!(first["result"]["cards"][0]["id"], "vid00000001");
}

#[test]
fn channel_falls_back_to_the_channel_page_when_tv_browse_is_refused() {
    let html = page(
        "ytInitialData",
        &json!({
            "metadata": {"channelMetadataRenderer": {"externalId": "UCuAXFkgsw1L7xaCfnd5JJOw", "title": "A Channel", "description": "About this channel",
                "avatar": {"thumbnails": [{"url": "https://yt3.ggpht.com/a=s88", "width": 88, "height": 88}]},
                "vanityChannelUrl": "https://www.youtube.com/@achannel"}}
        }),
    );
    let (base_url, receiver) = mixed_server(vec![
        (
            400,
            "application/json",
            json!({"error": {"message": "Precondition check failed."}}).to_string(),
        ),
        (200, "text/html", html),
    ]);
    let answer = call(
        json!({"type": "channel", "config": config(&base_url), "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw"}),
    );
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["title"], "A Channel");
    assert_eq!(answer["result"]["handle"], "@achannel");
    assert_eq!(answer["result"]["description"], "About this channel");
    assert_eq!(answer["result"]["sources"], json!(["channel_page"]));
    let requests = received(&receiver, 2);
    assert!(requests[0].starts_with("POST /youtubei/v1/browse"));
    assert!(requests[1].starts_with("GET /channel/UCuAXFkgsw1L7xaCfnd5JJOw?hl=en"));
}

#[test]
fn video_rejects_an_invalid_id_and_answers_without_a_credential() {
    let answer = call(json!({"type": "video", "video_id": "not an id"}));
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "invalid_input");
    let answer = call(json!({"type": "channel", "channel_id": "nope"}));
    assert_eq!(answer["error"]["code"], "invalid_input");
    let answer = call(json!({"type": "video"}));
    assert_eq!(answer["error"]["code"], "invalid_input");
}

#[test]
fn parse_cards_skips_tiles_whose_content_type_is_not_a_video() {
    let cards = call(json!({"type": "parse_cards", "json": {"contents": [
        {"tileRenderer": {"contentId": "UCabcdefghijklmnopqrstuv", "contentType": "TILE_CONTENT_TYPE_CHANNEL"}},
        {"tileRenderer": {"contentId": "PLexample", "contentType": "TILE_CONTENT_TYPE_PLAYLIST"}},
        {"tileRenderer": {"contentId": "video000001", "contentType": "TILE_CONTENT_TYPE_VIDEO"}}
    ]}}));
    assert_eq!(cards["ok"], true);
    let items = cards["result"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], "video000001");
    assert_eq!(items[0]["content_kind"]["kind"], "video");
}

#[test]
fn parse_cards_excludes_ad_subtrees() {
    let cards = call(
        json!({"type": "parse_cards", "json": {"adSlotRenderer": {"inFeedAdLayoutRenderer": {"tileRenderer": {"contentId": "advertisement123"}}}}}),
    );
    assert_eq!(cards["ok"], true);
    assert_eq!(cards["result"], json!([]));

    // An ad tile inside an ordinary shelf is skipped while the organic cards stay.
    let organic = |id: &str, title: &str| {
        json!({"tileRenderer": {"contentId": id, "contentType": "TILE_CONTENT_TYPE_VIDEO",
            "metadata": {"tileMetadataRenderer": {"title": {"simpleText": title}}}}})
    };
    let ad = json!({"adSlotRenderer": {"fulfillmentContent": {"fulfilledLayout": {"inFeedAdLayoutRenderer": {
        "renderingContent": {"tileRenderer": {"contentId": "advertisement123", "contentType": "TILE_CONTENT_TYPE_VIDEO",
            "metadata": {"tileMetadataRenderer": {"title": {"simpleText": "Sponsored"}}}}}}}}}});
    let answer = json!({"contents": [{"shelfRenderer": {"title": {"simpleText": "Results"},
        "content": {"horizontalListRenderer": {"items": [organic("video000001", "One"), ad, organic("video000002", "Two")]}}}}]});
    let cards = call(json!({"type": "parse_cards", "json": answer}));
    let items = cards["result"].as_array().unwrap();
    let ids = items
        .iter()
        .map(|card| card["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["video000001", "video000002"]);
    assert!(items.iter().all(|card| card["shelf"]["title"] == "Results"));
}

#[test]
fn parse_cards_keeps_an_unknown_kind_video() {
    // A tile with no content type and no watch endpoint still names a video by content id.
    let cards = call(
        json!({"type": "parse_cards", "json": {"tileRenderer": {"contentId": "video000001",
        "metadata": {"tileMetadataRenderer": {"title": {"simpleText": "No type"}}}}}}),
    );
    assert_eq!(cards["result"].as_array().unwrap().len(), 1);
    assert_eq!(cards["result"][0]["id"], "video000001");
    assert_eq!(cards["result"][0]["content_kind"]["kind"], "unknown");
    assert!(cards["result"][0]["content_kind"].get("source").is_none());
}

#[test]
fn channel_reads_the_banner_from_background_image_thumbnails_and_drops_the_more_prompt() {
    // The TV header names its banner under `thumbnails`, and its compact description ends in
    // the UI's " ...more" prompt. The largest valid banner wins and the prompt is removed.
    let browse = json!({"contents": {"channelHeaderRenderer": {
        "title": {"simpleText": "Example"},
        "backgroundImage": {"thumbnails": [
            {"url": "https://example.invalid/banner-small", "width": 320, "height": 180},
            {"url": "https://example.invalid/banner", "width": 1920, "height": 1080},
            {"url": "http://example.invalid/banner-http", "width": 3840, "height": 2160},
            {"url": "https://example.invalid/banner-nodims"}
        ]},
        "selectableDescription": {"selectableTextRenderer": {"compactDescription": {"runs": [{"text": "About"}, {"text": " ...more"}]}}}
    }}});
    let (base_url, _receiver) = mock_server(vec![(200, browse)]);
    let answer = call(
        json!({"type": "channel", "config": config(&base_url), "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw"}),
    );
    assert_eq!(answer["ok"], true);
    let channel = &answer["result"];
    assert_eq!(channel["banner"]["url"], "https://example.invalid/banner");
    assert_eq!(channel["banner"]["width"], 1920);
    assert_eq!(channel["banner"]["height"], 1080);
    assert_eq!(channel["description"], "About");
}

#[test]
fn channel_reads_a_banner_from_sources_and_keeps_a_description_without_the_prompt() {
    let browse = json!({"contents": {"channelHeaderRenderer": {
        "title": {"simpleText": "Example"},
        "backgroundImage": {"sources": [
            {"url": "https://example.invalid/banner-small", "width": 640, "height": 360},
            {"url": "https://example.invalid/banner", "width": 1280, "height": 720}
        ]},
        "selectableDescription": {"selectableTextRenderer": {"compactDescription": {"runs": [{"text": "About this channel"}]}}}
    }}});
    let (base_url, _receiver) = mock_server(vec![(200, browse)]);
    let answer = call(
        json!({"type": "channel", "config": config(&base_url), "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw"}),
    );
    assert_eq!(
        answer["result"]["banner"]["url"],
        "https://example.invalid/banner"
    );
    assert_eq!(answer["result"]["description"], "About this channel");
}

#[test]
fn channel_fixture_from_the_apple_bindings_reads_its_banner_and_description() {
    let path = std::path::Path::new(
        "/Users/vovko/Projects/youtube-tv-apple/Tests/YouTubeTVKitTests/Fixtures/channel.json",
    );
    if !path.exists() {
        return;
    }
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let (base_url, _receiver) = mock_server(vec![(200, fixture)]);
    let answer = call(
        json!({"type": "channel", "config": config(&base_url), "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw"}),
    );
    let channel = &answer["result"];
    assert!(
        channel["banner"]["url"]
            .as_str()
            .is_some_and(|url| url.starts_with("https://yt3.googleusercontent.com/"))
    );
    assert!(channel["banner"]["width"].as_i64().unwrap() >= 1280);
    assert!(
        channel["description"]
            .as_str()
            .is_some_and(|description| !description.contains("...more"))
    );
    assert!(
        channel["description"]
            .as_str()
            .is_some_and(|description| description.starts_with("WWE on YouTube"))
    );
}

#[test]
fn parse_cards_reads_a_video_card_renderer() {
    let cards = call(
        json!({"type": "parse_cards", "json": {"contents": [{"videoCardRenderer": {
            "videoId": "abcdefghij3",
            "title": {"simpleText": "Card"},
            "metadataText": {"simpleText": "5.6K watching"},
            "bylineText": {"simpleText": "Card Channel"}
        }}]}}),
    );
    let items = cards["result"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], "abcdefghij3");
    assert_eq!(items[0]["title"], "Card");
    assert_eq!(items[0]["channel_title"], "Card Channel");
    assert_eq!(items[0]["view_count_label"], "5.6K watching");
    assert_eq!(items[0]["content_kind"]["kind"], "stream");
    assert_eq!(items[0]["content_kind"]["source"], "watching_label");

    // A card with no watching label and no badge keeps its video kind, and with no signal at
    // all stays unknown.
    let cards = call(
        json!({"type": "parse_cards", "json": {"contents": [{"videoCardRenderer": {
            "videoId": "abcdefghij4", "title": {"simpleText": "Plain"}, "metadataText": {"simpleText": "1.2M views"}
        }}]}}),
    );
    assert_eq!(cards["result"][0]["content_kind"]["kind"], "video");
    assert_eq!(cards["result"][0]["content_kind"]["source"], "renderer");
}

#[test]
fn parse_cards_marks_a_shorts_url_and_a_watching_label_on_a_video_renderer() {
    let cards = call(json!({"type": "parse_cards", "json": {"contents": [
        {"videoRenderer": {"videoId": "abcdefghij6", "title": {"simpleText": "A Short"},
            "navigationEndpoint": {"commandMetadata": {"webCommandMetadata": {"url": "/shorts/abcdefghij6"}}}}},
        {"videoRenderer": {"videoId": "abcdefghij2", "title": {"simpleText": "Live"},
            "viewCountText": {"simpleText": "1,124 watching"}}},
        {"videoRenderer": {"videoId": "abcdefghij5", "title": {"simpleText": "Plain"},
            "viewCountText": {"simpleText": "33 views"}}}
    ]}}));
    let items = cards["result"].as_array().unwrap();
    assert_eq!(items[0]["content_kind"]["kind"], "short");
    assert_eq!(items[0]["content_kind"]["source"], "shorts_url");
    assert_eq!(items[1]["content_kind"]["kind"], "stream");
    assert_eq!(items[1]["content_kind"]["source"], "watching_label");
    assert_eq!(items[2]["content_kind"]["kind"], "video");
    assert_eq!(items[2]["content_kind"]["source"], "renderer");
}

#[test]
fn parse_cards_reads_playlist_video_length_seconds() {
    let cards = call(
        json!({"type": "parse_cards", "json": {"contents": [{"playlistVideoRenderer": {
            "videoId": "abcdefghij7", "title": {"simpleText": "Episode"}, "lengthSeconds": "63"
        }}]}}),
    );
    assert_eq!(cards["result"][0]["duration_seconds"], 63.0);
    // A playlist entry with a lengthText still works.
    let cards = call(
        json!({"type": "parse_cards", "json": {"contents": [{"playlistVideoRenderer": {
            "videoId": "abcdefghij8", "title": {"simpleText": "Episode"}, "lengthText": {"simpleText": "1:03"}
        }}]}}),
    );
    assert_eq!(cards["result"][0]["duration_seconds"], 63.0);
}

#[test]
fn parse_cards_reads_owner_avatar_and_owner_id_from_the_thumbnail_renderer() {
    let avatar = "https://yt3.ggpht.com/avatar=s88-c-k-c0x00ffffff-no-rj";
    let cards = call(
        json!({"type": "parse_cards", "json": {"contents": [{"videoRenderer": {
            "videoId": "abcdefghijk", "title": {"simpleText": "Example video"},
            "ownerText": {"runs": [{"text": "Example Owner"}]},
            "channelThumbnailSupportedRenderers": {"channelThumbnailWithLinkRenderer": {
                "thumbnail": {"thumbnails": [{"url": avatar, "width": 68, "height": 68}]},
                "navigationEndpoint": {"browseEndpoint": {"browseId": "UCabcdefghijklmnopqrstuv"}}
            }},
            "viewCountText": {"simpleText": "33 watching"}
        }}]}}),
    );
    let card = &cards["result"][0];
    assert_eq!(card["channel_id"], "UCabcdefghijklmnopqrstuv");
    assert_eq!(card["channel_title"], "Example Owner");
    assert_eq!(card["owner_avatar"]["url"], avatar);
    assert_eq!(card["owner_avatar"]["width"], 68);
    assert_eq!(card["content_kind"]["kind"], "stream");

    // An owner avatar on a lockup's decorated avatar, with its channel id.
    let cards = call(json!({"type": "parse_cards", "json": {"lockupViewModel": {
        "contentId": "video000001", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
        "contentImage": {"thumbnailViewModel": {"image": {"sources": [{"url": "https://i.ytimg.com/vi/video000001/hq.jpg", "width": 480, "height": 270}]}, "overlays": []}},
        "metadata": {"lockupMetadataViewModel": {"title": {"content": "Lockup"},
            "image": {"decoratedAvatarViewModel": {"avatar": {"avatarViewModel": {"image": {"sources": [{"url": avatar, "width": 68, "height": 68}]}}},
                "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"browseEndpoint": {"browseId": "UCabcdefghijklmnopqrstuv"}}}}}}},
            "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [{"text": {"content": "Example Owner"}}]}]}}}},
        "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"watchEndpoint": {"videoId": "video000001"}}}}}
    }}}));
    let card = &cards["result"][0];
    assert_eq!(card["channel_id"], "UCabcdefghijklmnopqrstuv");
    assert_eq!(card["owner_avatar"]["url"], avatar);
}

#[test]
fn archived_stream_is_not_upcoming_and_keeps_its_date_in_every_part() {
    // A saved stream: live content with an end time. The player answer carries the date via
    // microformat on the watch page; with `parts: ["player"]` the watch page is still read
    // for the publish date.
    let watch_html = format!(
        "{}{}",
        page(
            "ytInitialPlayerResponse",
            &json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "GODPh96F0M0", "lengthSeconds": "13221", "isLiveContent": true},
                "microformat": {"playerMicroformatRenderer": {"category": "Science & Technology", "publishDate": "2026-01-23T21:25:29-08:00",
                    "liveBroadcastDetails": {"isLiveNow": false, "startTimestamp": "2026-01-24T01:34:34+00:00", "endTimestamp": "2026-01-24T05:15:17+00:00"}}}
            })
        ),
        page("ytInitialData", &json!({"playerOverlays": {}}))
    );
    let visitor = (
        200,
        "application/json",
        json!({"responseContext": {"visitorData": "anonymous-visitor"}}).to_string(),
    );
    let player = (200, "application/json", json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "GODPh96F0M0", "lengthSeconds": "13221", "isLiveContent": true, "title": "Archived stream"},
        "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
    }).to_string());
    let watch = (200, "text/html", watch_html);
    // The second call reuses the accepted anonymous visitor, so it skips the visitor
    // request; its `parts: ["player"]` needs only the player answer, not the watch page.
    let (base_url, receiver) = mixed_server(vec![
        visitor.clone(),
        player.clone(),
        watch.clone(),
        player,
    ]);
    let answer =
        call(json!({"type": "video", "config": config(&base_url), "video_id": "GODPh96F0M0"}));
    let video = &answer["result"];
    assert_eq!(video["is_live_content"], true);
    assert_eq!(video["is_live"], false);
    assert_eq!(video["is_upcoming"], false);
    assert_eq!(video["scheduled_start"], 1769218474_u64);
    assert_eq!(video["published_at"], 1769232329_u64);
    assert_eq!(video["content_kind"]["kind"], "stream");
    assert_eq!(video["duration_seconds"], 13221.0);

    // The player-only parts never fetch the watch page: the player answer alone, with the
    // archived stream still not upcoming and no publish date (it lives only on the page).
    let answer = call(
        json!({"type": "video", "config": config(&base_url), "video_id": "GODPh96F0M0", "parts": ["player"]}),
    );
    let video = &answer["result"];
    assert_eq!(video["is_upcoming"], false);
    assert_eq!(video["is_live_content"], true);
    assert!(video["published_at"].is_null());
    assert_eq!(video["sources"], json!(["player"]));
    assert_eq!(video["content_kind"]["kind"], "stream");
}

#[test]
fn video_routes_its_player_direct_and_its_watch_page_through_the_proxy() {
    // A proxy that records the absolute URL it receives and answers with a watch page.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_address = listener.local_addr().unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for _ in 0..1 {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            sender.send(request).unwrap();
            let body = page(
                "ytInitialPlayerResponse",
                &json!({
                    "playabilityStatus": {"status": "OK"},
                    "videoDetails": {"videoId": "dQw4w9WgXcQ", "lengthSeconds": "213"},
                    "microformat": {"playerMicroformatRenderer": {"category": "Music", "publishDate": "2009-10-24T23:57:33-07:00"}}
                }),
            );
            let response = format!(
                "HTTP/1.1 200 Test\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    let (player_url, player_receiver) = mock_server(vec![
        (
            200,
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}),
        ),
        (
            200,
            json!({"playabilityStatus": {"status": "OK"}, "videoDetails": {"videoId": "dQw4w9WgXcQ", "lengthSeconds": "213", "title": "A Video"}}),
        ),
    ]);
    let answer = call(json!({"type": "video", "video_id": "dQw4w9WgXcQ",
        "config": {"auth_base_url": player_url, "proxy_url": format!("http://{proxy_address}")}}));
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["published_at"], 1256453853_u64);
    // The player and visitor requests went straight to the player host, not the proxy.
    let player_requests = received(&player_receiver, 2);
    assert!(player_requests[0].starts_with("POST /youtubei/v1/visitor_id"));
    assert!(player_requests[1].starts_with("POST /youtubei/v1/player"));
    // The watch page went through the proxy as an absolute-form request.
    let proxied = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(proxied.starts_with("GET http://"), "{proxied}");
    assert!(proxied.contains("/watch?v=dQw4w9WgXcQ&hl=en"));
}

#[test]
fn channel_routes_both_browse_and_page_through_the_proxy_with_no_direct_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_address = listener.local_addr().unwrap();
    let (sender, receiver) = mpsc::channel();
    let page_html = page(
        "ytInitialData",
        &json!({
            "metadata": {"channelMetadataRenderer": {"externalId": "UCuAXFkgsw1L7xaCfnd5JJOw", "title": "A Channel"}}
        }),
    );
    thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            let is_get = request.starts_with("GET ");
            sender.send(request).unwrap();
            let (status, content_type, body) = if is_get {
                (200, "text/html", page_html.clone())
            } else {
                (
                    400,
                    "application/json",
                    json!({"error": {"message": "Precondition check failed."}}).to_string(),
                )
            };
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    let answer = call(
        json!({"type": "channel", "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw",
        "config": {"auth_base_url": "http://127.0.0.1:9", "proxy_url": format!("http://{proxy_address}")}}),
    );
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["result"]["title"], "A Channel");
    let requests = received(&receiver, 2);
    assert!(
        requests[0].starts_with("POST http://127.0.0.1:9/youtubei/v1/browse"),
        "{}",
        requests[0]
    );
    assert!(
        requests[1].starts_with("GET http://127.0.0.1:9/channel/UCuAXFkgsw1L7xaCfnd5JJOw"),
        "{}",
        requests[1]
    );

    // With the proxy down there is no direct fallback: the call fails.
    let answer = call(
        json!({"type": "channel", "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw",
        "config": {"auth_base_url": "http://127.0.0.1:9", "proxy_url": format!("http://{proxy_address}")}}),
    );
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "network");
}

#[test]
fn playback_stays_direct_when_a_proxy_is_configured() {
    let (player_url, receiver) = mock_server(vec![
        (
            200,
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}),
        ),
        (
            200,
            json!({"playabilityStatus": {"status": "OK"}, "videoDetails": {"videoId": "dQw4w9WgXcQ", "lengthSeconds": "60"},
            "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}}),
        ),
    ]);
    // A proxy address nothing listens on: if playback used it, the call would fail.
    let answer = call(json!({"type": "player", "video_id": "dQw4w9WgXcQ",
        "config": {"auth_base_url": player_url, "proxy_url": "http://127.0.0.1:9"}}));
    assert_eq!(answer["ok"], true);
    received(&receiver, 2);
}

#[test]
fn parse_video_and_parse_channel_are_network_free() {
    let answer = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "dQw4w9WgXcQ", "lengthSeconds": "213", "title": "A Video"}
    });
    let html = format!(
        "{}{}",
        page(
            "ytInitialPlayerResponse",
            &json!({
                "playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "dQw4w9WgXcQ", "lengthSeconds": "213"},
                "microformat": {"playerMicroformatRenderer": {"category": "Music", "publishDate": "2009-10-24T23:57:33-07:00"}}
            })
        ),
        page(
            "ytInitialData",
            &json!({"playerOverlays": {"playerOverlayRenderer": {"decoratedPlayerBarRenderer": {"decoratedPlayerBarRenderer": {"playerBar": {"multiMarkersPlayerBarRenderer": {"markersMap": [{"key": "DESCRIPTION_CHAPTERS", "value": {"chapters": [
                {"chapterRenderer": {"title": {"simpleText": "Intro"}, "timeRangeStartMillis": 0}},
                {"chapterRenderer": {"title": {"simpleText": "Middle"}, "timeRangeStartMillis": 60000}},
                {"chapterRenderer": {"title": {"simpleText": "End"}, "timeRangeStartMillis": 120000}}
            ]}}]}}}}}}})
        )
    );
    let video = call(
        json!({"type": "parse_video", "json": answer, "html": html, "config": {"auth_base_url": "http://127.0.0.1:9"}}),
    );
    assert_eq!(video["ok"], true);
    assert_eq!(video["result"]["id"], "dQw4w9WgXcQ");
    assert_eq!(video["result"]["title"], "A Video");
    assert_eq!(
        video["result"]["published_date"],
        "2009-10-24T23:57:33-07:00"
    );
    assert_eq!(video["result"]["chapters"].as_array().unwrap().len(), 3);
    assert_eq!(video["result"]["sources"], json!(["player", "watch_page"]));

    // Without HTML the supplied player answer alone is read.
    let video = call(json!({"type": "parse_video", "json": answer}));
    assert_eq!(video["result"]["sources"], json!(["player"]));
    assert!(video["result"]["published_date"].is_null());

    let browse = json!({"contents": {"channelHeaderRenderer": {
        "title": {"simpleText": "Example"},
        "backgroundImage": {"thumbnails": [{"url": "https://example.invalid/banner", "width": 1920, "height": 1080}]},
        "selectableDescription": {"selectableTextRenderer": {"compactDescription": {"runs": [{"text": "About"}, {"text": " ...more"}]}}}
    }}});
    let channel = call(
        json!({"type": "parse_channel", "json": browse, "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw"}),
    );
    assert_eq!(channel["ok"], true);
    assert_eq!(channel["result"]["title"], "Example");
    assert_eq!(channel["result"]["banner"]["width"], 1920);
    assert_eq!(channel["result"]["description"], "About");
    assert_eq!(channel["result"]["sources"], json!(["browse"]));

    // A browse answer that names no channel falls back to the supplied page HTML.
    let html = page(
        "ytInitialData",
        &json!({
            "metadata": {"channelMetadataRenderer": {"externalId": "UCuAXFkgsw1L7xaCfnd5JJOw", "title": "From page"}}
        }),
    );
    let channel = call(
        json!({"type": "parse_channel", "json": {"contents": {}}, "html": html, "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw"}),
    );
    assert_eq!(channel["result"]["title"], "From page");
    assert_eq!(channel["result"]["sources"], json!(["channel_page"]));
    // Neither answer nor HTML: an invalid response, and an invalid id is invalid input.
    let channel = call(json!({"type": "parse_channel", "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw"}));
    assert_eq!(channel["error"]["code"], "invalid_response");
    let channel = call(json!({"type": "parse_channel", "json": browse, "channel_id": "nope"}));
    assert_eq!(channel["error"]["code"], "invalid_input");
}

#[test]
fn description_chapters_must_be_ascending_in_supplied_order() {
    // "0:00 Intro\n0:40 Middle\n0:20 End": sorting would invent a chapter list, so no
    // fallback chapters are produced.
    let player = json!({
        "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60", "shortDescription": "0:00 Intro\n0:40 Middle\n0:20 End"}
    });
    let parsed = call(json!({"type": "parse_player", "json": player}));
    assert_eq!(parsed["result"]["chapters"], json!([]));
    let parsed = call(json!({"type": "parse_video", "json": player, "video_id": "abcdefghijk"}));
    assert_eq!(parsed["result"]["chapters"], json!([]));

    // A duplicate marker is also not increasing.
    let duplicate = json!({
        "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60", "shortDescription": "0:00 Intro\n0:20 Middle\n0:20 Again"}
    });
    let parsed = call(json!({"type": "parse_player", "json": duplicate}));
    assert_eq!(parsed["result"]["chapters"], json!([]));

    // Ascending description chapters still work, in supplied order.
    let ascending = json!({
        "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60", "shortDescription": "0:00 Intro\n0:20 Middle\n0:40 End"}
    });
    let parsed = call(json!({"type": "parse_player", "json": ascending}));
    let chapters = parsed["result"]["chapters"].as_array().unwrap();
    assert_eq!(chapters.len(), 3);
    assert_eq!(chapters[0]["title"], "Intro");
    assert_eq!(chapters[1]["start_seconds"], 20.0);
    assert_eq!(chapters[2]["start_seconds"], 40.0);

    // Explicit renderer chapters keep their normalization, which sorts them.
    let marker = |title: &str, millis: i64| json!({"chapterRenderer": {"title": {"simpleText": title}, "timeRangeStartMillis": millis}});
    let renderer = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60"},
        "playerOverlays": {"playerOverlayRenderer": {"decoratedPlayerBarRenderer": {"decoratedPlayerBarRenderer": {"playerBar": {"multiMarkersPlayerBarRenderer": {"markersMap": [{"key": "DESCRIPTION_CHAPTERS", "value": {"chapters": [
            marker("Intro", 0), marker("End", 40000), marker("Middle", 20000)
        ]}}]}}}}}}
    });
    let parsed = call(json!({"type": "parse_player", "json": renderer}));
    let chapters = parsed["result"]["chapters"].as_array().unwrap();
    let titles = chapters
        .iter()
        .map(|chapter| chapter["title"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(titles, vec!["Intro", "Middle", "End"]);
}

#[test]
fn video_surfaces_a_failed_watch_page_through_a_refused_proxy() {
    // The proxy refuses every request. The player request stays direct and succeeds; the
    // watch page, needed for the publish date, fails through the proxy and the call errors
    // rather than returning a partial answer.
    for video_id in ["KeLmi62DmjU", "H4iECWYllc4"] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_address = listener.local_addr().unwrap();
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            sender.send(request).unwrap();
            let body = json!({"error": {"message": "Bad Gateway"}}).to_string();
            let response = format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            stream.write_all(response.as_bytes()).unwrap();
        });
        let (player_url, player_receiver) = mock_server(vec![
            (
                200,
                json!({"responseContext": {"visitorData": "anonymous-visitor"}}),
            ),
            (
                200,
                json!({"playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": video_id, "lengthSeconds": "17"},
                "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}}),
            ),
        ]);
        let answer = call(json!({"type": "video", "video_id": video_id,
            "config": {"auth_base_url": player_url, "proxy_url": format!("http://{proxy_address}")}}));
        assert_eq!(answer["ok"], false, "{video_id}: {answer}");
        assert_eq!(
            answer["error"]["code"], "request_failed",
            "{video_id}: {answer}"
        );
        assert_eq!(answer["error"]["status"], 502, "{video_id}: {answer}");
        let player_requests = received(&player_receiver, 2);
        assert!(player_requests[1].starts_with("POST /youtubei/v1/player"));
        let proxied = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(proxied.starts_with("GET http://"), "{proxied}");
        assert!(proxied.contains(&format!("/watch?v={video_id}&hl=en")));
    }
}

#[test]
fn video_errors_when_the_watch_page_answers_with_an_http_error() {
    // A failed watch-page request is the caller's error whether or not a proxy is set.
    let (base_url, _receiver) = mixed_server(vec![
        (
            200,
            "application/json",
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}).to_string(),
        ),
        (
            200,
            "application/json",
            json!({"playabilityStatus": {"status": "OK"},
            "videoDetails": {"videoId": "KeLmi62DmjU", "lengthSeconds": "17"},
            "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}})
            .to_string(),
        ),
        (500, "text/html", "error".into()),
    ]);
    let answer =
        call(json!({"type": "video", "config": config(&base_url), "video_id": "KeLmi62DmjU"}));
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "request_failed");
    assert_eq!(answer["error"]["status"], 500);
}

#[test]
fn explicit_private_refusal_sets_is_private_and_generic_refusals_do_not() {
    // An explicit private refusal with no videoDetails is private.
    let private = json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "This video is private",
        "messages": ["Sign in to see this private video."]}});
    let parsed = call(json!({"type": "parse_video", "json": private, "video_id": "abcdefghijk"}));
    assert_eq!(parsed["result"]["id"], "abcdefghijk");
    assert_eq!(parsed["result"]["is_private"], true);
    assert_eq!(parsed["result"]["availability"]["status"], "LOGIN_REQUIRED");
    let parsed = call(json!({"type": "parse_player", "json": private, "video_id": "abcdefghijk"}));
    assert_eq!(parsed["result"]["is_private"], true);
    // A private message alone is enough too.
    let parsed = call(
        json!({"type": "parse_player", "json": {"playabilityStatus": {"status": "UNPLAYABLE", "reason": "Private video"}}}),
    );
    assert_eq!(parsed["result"]["is_private"], true);

    // A generic sign-in, age or bot refusal stays false.
    for refusal in [
        json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you're not a bot"}}),
        json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm your age", "messages": ["This video may be inappropriate for some users."]}}),
        json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Join this channel to get access to members-only content"}}),
        json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to view this video"}}),
    ] {
        let parsed = call(json!({"type": "parse_player", "json": refusal}));
        assert_eq!(parsed["result"]["is_private"], false, "{refusal}");
    }

    // The raw video-details flag still marks a private video.
    let parsed = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60", "isPrivate": true}
    }}));
    assert_eq!(parsed["result"]["is_private"], true);
}

#[test]
fn owner_avatar_skips_an_invalid_thumbnail_address() {
    let cards = call(
        json!({"type": "parse_cards", "json": {"contents": [{"videoRenderer": {
            "videoId": "abcdefghijk", "title": {"simpleText": "Example"},
            "channelThumbnailSupportedRenderers": {"channelThumbnailWithLinkRenderer": {
                "thumbnail": {"thumbnails": [
                    {"url": "https:///missing.png", "width": 144, "height": 144},
                    {"url": "https://yt3.ggpht.com/avatar=s68", "width": 120, "height": 120}
                ]},
                "navigationEndpoint": {"browseEndpoint": {"browseId": "UCabcdefghijklmnopqrstuv"}}
            }}
        }}]}}),
    );
    let card = &cards["result"][0];
    assert_eq!(
        card["owner_avatar"]["url"],
        "https://yt3.ggpht.com/avatar=s68"
    );
    assert_eq!(card["owner_avatar"]["width"], 120);
    assert_eq!(card["channel_id"], "UCabcdefghijklmnopqrstuv");
    // An avatar whose only address is invalid is omitted rather than returned broken.
    let cards = call(
        json!({"type": "parse_cards", "json": {"contents": [{"videoRenderer": {
            "videoId": "abcdefghijk", "title": {"simpleText": "Example"},
            "channelThumbnailSupportedRenderers": {"channelThumbnailWithLinkRenderer": {
                "thumbnail": {"thumbnails": [{"url": "https:///missing.png", "width": 144, "height": 144}]}
            }}
        }}]}}),
    );
    assert!(cards["result"][0].get("owner_avatar").is_none());
}

#[test]
fn parse_channel_reads_the_web_page_header_shape() {
    let html = page(
        "ytInitialData",
        &json!({
            "header": {"pageHeaderRenderer": {"content": {"pageHeaderViewModel": {
                "title": {"dynamicTextViewModel": {"text": {"content": "Alpine Frame"}}},
                "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [
                    {"text": {"content": "@alpineframe"}},
                    {"text": {"content": "420K subscribers"}}
                ]}]}},
                "image": {"decoratedAvatarViewModel": {"avatar": {"avatarViewModel": {"image": {"sources": [
                    {"url": "https://yt3.googleusercontent.com/avatar=s120", "width": 120, "height": 120}
                ]}}}}},
                "description": {"descriptionPreviewViewModel": {"description": {"content": "Small frames, big stories"}, "truncationText": {"content": "...more"}}}
            }}}},
            "metadata": {"channelMetadataRenderer": {"externalId": "UC1234567890123456789012", "title": "Alpine Frame"}}
        }),
    );
    let channel = call(
        json!({"type": "parse_channel", "json": {"contents": {}}, "html": html, "channel_id": "UC1234567890123456789012"}),
    );
    assert_eq!(channel["ok"], true);
    let result = &channel["result"];
    assert_eq!(result["title"], "Alpine Frame");
    assert_eq!(result["handle"], "@alpineframe");
    assert_eq!(result["subscriber_label"], "420K subscribers");
    assert_eq!(
        result["thumbnails"][0]["url"],
        "https://yt3.googleusercontent.com/avatar=s120"
    );
    assert_eq!(result["description"], "Small frames, big stories");
    assert_eq!(result["sources"], json!(["channel_page"]));

    // A page whose metadata carries another channel is still rejected.
    let html = page(
        "ytInitialData",
        &json!({
            "header": {"pageHeaderRenderer": {"content": {"pageHeaderViewModel": {
                "title": {"dynamicTextViewModel": {"text": {"content": "Other"}}}
            }}}},
            "metadata": {"channelMetadataRenderer": {"externalId": "UCother", "title": "Other"}}
        }),
    );
    let channel = call(
        json!({"type": "parse_channel", "html": html, "channel_id": "UC1234567890123456789012"}),
    );
    assert_eq!(channel["error"]["code"], "invalid_response");
}

#[test]
fn lockup_metadata_age_is_not_an_uploader() {
    // A channel uploads page has no channel part: views and an age. The age must not become
    // the channel title, and the channel stays absent for the app to supply.
    let cards = call(
        json!({"type": "parse_cards", "json": {"contents": [{"lockupViewModel": {
            "contentId": "fixture_001", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "metadata": {"lockupMetadataViewModel": {"title": {"content": "One"},
                "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [
                    {"text": {"content": "12 views"}}, {"text": {"content": "5 minutes ago"}}
                ]}]}}}}
        }}]}}),
    );
    let card = &cards["result"][0];
    assert_eq!(card["id"], "fixture_001");
    assert_eq!(card["title"], "One");
    assert!(card["channel_title"].is_null());
    assert!(card["channel_id"].is_null());
    assert_eq!(card["view_count_label"], "12 views");
    assert_eq!(card["published_label"], "5 minutes ago");

    // A card with a channel part keeps the channel and the age as the published label.
    let cards = call(
        json!({"type": "parse_cards", "json": {"contents": [{"lockupViewModel": {
            "contentId": "fixture_002", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "metadata": {"lockupMetadataViewModel": {"title": {"content": "Two"},
                "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [
                    {"text": {"content": "Some Channel"}, "browseEndpoint": {"browseId": "UC1234567890123456789012"}},
                    {"text": {"content": "12 views"}}, {"text": {"content": "5 minutes ago"}}
                ]}]}}}}
        }}]}}),
    );
    let card = &cards["result"][0];
    assert_eq!(card["channel_title"], "Some Channel");
    assert_eq!(card["channel_id"], "UC1234567890123456789012");
    assert_eq!(card["published_label"], "5 minutes ago");
}

/// Tile and lockup lines as YouTube TV sent them on 2026-12-28, without their tracking and images.
#[test]
fn channel_names_counts_and_dates_keep_their_places() {
    let run = |text: &str, endpoint: Value| json!({"lineItemRenderer": {"text": {"runs": [{"text": text, "navigationEndpoint": endpoint}]}}});
    let text = |text: &str| json!({"lineItemRenderer": {"text": {"simpleText": text}}});
    let icon = json!({"lineItemRenderer": {"icon": {"iconType": "VISIBILITY"}}});
    let badge = |label: &str| json!({"lineItemRenderer": {"badge": {"metadataBadgeRenderer": {"label": label}}}});
    let opens = |id: &str| json!({"browseEndpoint": {"browseId": id}});
    let sheet = |channels: &[(&str, &str)]| {
        let items = channels
            .iter()
            .map(|(name, id)| {
                json!({"listItemViewModel": {"title": {"content": name}, "rendererContext":
                    {"commandContext": {"onTap": {"innertubeCommand": opens(id)}}}}})
            })
            .collect::<Vec<_>>();
        json!({"showSheetCommand": {"panelLoadingStrategy": {"inlineContent":
            {"sheetViewModel": {"content": {"listViewModel": {"listItems": items}}}}}}})
    };
    let card = |renderer: Value| {
        call(json!({"type": "parse_cards", "json": renderer}))["result"][0].clone()
    };
    let tile = |lines: Vec<Vec<Value>>| {
        let lines = lines
            .into_iter()
            .map(|items| json!({"lineRenderer": {"items": items}}))
            .collect::<Vec<_>>();
        card(
            json!({"tileRenderer": {"contentType": "TILE_CONTENT_TYPE_VIDEO", "contentId": "fixture_001",
            "metadata": {"tileMetadataRenderer": {"title": {"simpleText": "Title"}, "lines": lines}}}}),
        )
    };
    let lockup = |rows: Value| {
        card(
            json!({"lockupViewModel": {"contentType": "LOCKUP_CONTENT_TYPE_VIDEO", "contentId": "fixture_001",
            "metadata": {"lockupMetadataViewModel": {"title": {"content": "Title"},
                "metadata": {"contentMetadataViewModel": {"metadataRows": rows}}}}}}),
        )
    };
    let check = |card: Value, name: Option<&str>, id: Option<&str>, views: &str, date: &str| {
        assert_eq!(card["channel_title"].as_str(), name, "{card}");
        assert_eq!(card["channel_id"].as_str(), id, "{card}");
        assert_eq!(card["view_count_label"].as_str(), Some(views), "{card}");
        assert_eq!(card["published_label"].as_str(), Some(date), "{card}");
    };
    let (memory, life, podcast) = (
        "UCzWnSedVeqUyze_R6M5BqwA",
        "UCZHhuQpPp8hZJd3rNCXjbiw",
        "UC2ohDbbkpfngjaeV7TBHRcg",
    );

    // On a channel's own page the first line has no channel, only its count and date.
    let own = vec![
        badge("4K"),
        badge("CC"),
        text("46M views"),
        text("•"),
        text("5 years ago"),
    ];
    check(tile(vec![own]), None, None, "46M views", "5 years ago");

    let space = || text(" \u{a0} ");
    let compact = |channel: Value| {
        vec![
            channel,
            space(),
            icon.clone(),
            text("1.9M"),
            space(),
            text("2w ago"),
        ]
    };
    check(
        tile(vec![
            compact(run("Good Work", opens(memory))),
            vec![badge("New")],
        ]),
        Some("Good Work"),
        Some(memory),
        "1.9M",
        "2w ago",
    );
    // YouTube shortens a longer list of names. The sheet they open has them all, the uploader first.
    let shared = sheet(&[
        ("Core Memory ", memory),
        ("LIFE Magazine", life),
        ("Core Memory Podcast", podcast),
    ]);
    check(
        tile(vec![compact(run("Core Memory  and 2 more", shared))]),
        Some("Core Memory, LIFE Magazine and Core Memory Podcast"),
        Some(memory),
        "1.9M",
        "2w ago",
    );
    // A film's service, genre and year, and an episode's number and title, aren't names of a shared video.
    let facts = |facts: &[&str]| {
        let mut line = vec![text(facts[0])];
        for fact in &facts[1..] {
            line.extend([space(), text(fact)]);
        }
        let card = tile(vec![line, vec![badge("Free with ads"), badge("TV-14")]]);
        (card["channel_title"].clone(), card["published_label"].clone())
    };
    assert_eq!(
        facts(&["HBO Max", "Crime", "2019"]),
        (json!("HBO Max • Crime"), json!("2019"))
    );
    assert_eq!(facts(&["Drama", "2002"]), (json!("Drama"), json!("2002")));
    assert_eq!(
        facts(&["HBO Max", "S1 E1", "Yogurt Shop/Pizzeria"]),
        (json!("HBO Max • S1 E1 • Yogurt Shop/Pizzeria"), Value::Null)
    );
    // Signed-in Home sends all the names as plain text, without their IDs.
    check(
        tile(vec![
            vec![run("Quantum Makers and Montana Haven", Value::Null)],
            vec![text("20M views"), text("•"), text("2 months ago")],
        ]),
        Some("Quantum Makers and Montana Haven"),
        None,
        "20M views",
        "2 months ago",
    );
    // Names in items of their own, which must not end up as the count or the date.
    check(
        tile(vec![
            vec![
                run("Tech Reviews", opens(life)),
                text(" and "),
                run("Core Memory", opens(memory)),
            ],
            vec![text("832K views"), text("•"), text("6 days ago")],
        ]),
        Some("Tech Reviews and Core Memory"),
        Some(life),
        "832K views",
        "6 days ago",
    );
    check(
        lockup(json!([
            {"metadataParts": [{"text": {"content": "Red Bull and Max Verstappen"}}]},
            {"metadataParts": [{"text": {"content": "26M"}, "accessibilityLabel": "26 million views"}, {"text": {"content": "2mo ago"}}]}
        ])),
        Some("Red Bull and Max Verstappen"),
        None,
        "26M",
        "2mo ago",
    );
    check(
        lockup(json!([{"metadataParts": [
            {"text": {"content": "Red Bull"}}, {"text": {"content": "Max Verstappen"}},
            {"text": {"content": "26M views"}}, {"text": {"content": "Dec 30, 2026"}}
        ]}])),
        Some("Red Bull and Max Verstappen"),
        None,
        "26M views",
        "Dec 30, 2026",
    );
    // Real channels whose names begin or read like dates and counts.
    for name in ["TODAY", "24/7 Lofi", "3 Mar Studios", "Views"] {
        check(
            lockup(json!([
                {"metadataParts": [{"text": {"content": name}}]},
                {"metadataParts": [{"text": {"content": "1.2M views"}}, {"text": {"content": "2 days ago"}}]}
            ])),
            Some(name),
            None,
            "1.2M views",
            "2 days ago",
        );
    }
    let movie = card(json!({"movieRenderer": {
        "videoId": "fixture_001", "title": {"simpleText": "Title"},
        "longBylineText": {"runs": [{"text": "Studio", "navigationEndpoint": opens(life)}]},
        "viewCountText": {"simpleText": "1M views"}, "publishedTimeText": {"simpleText": "3 years ago"}
    }}));
    assert_eq!(movie["content_kind"]["kind"], "movie");
    check(movie, Some("Studio"), Some(life), "1M views", "3 years ago");
}

/// Tiles as signed-in Home sent them on 2026-12-31, without their menus, tracking and images.
#[test]
fn a_show_tile_reads_as_its_episode_and_a_paid_episode_does_not() {
    let read = |title: &str, facts: &[&str], length: Value, badges: Value, select: Value| {
        let mut items = Vec::new();
        for fact in facts {
            items.push(json!({"lineItemRenderer": {"text": {"simpleText": fact}}}));
            items.push(json!({"lineItemRenderer": {"text": {"simpleText": " \u{a0} "}}}));
        }
        items.pop();
        let cards = call(
            json!({"type": "parse_cards", "json": {"tileRenderer": {
                "contentType": "TILE_CONTENT_TYPE_VIDEO", "contentId": "dLED8z8tMhQ", "style": "TILE_STYLE_YTLR_DEFAULT",
                "header": {"tileHeaderRenderer": {"thumbnailOverlays": [
                    {"thumbnailOverlayTimeStatusRenderer": {"style": "DEFAULT", "text": length}}
                ]}},
                "metadata": {"tileMetadataRenderer": {"title": {"simpleText": title},
                    "lines": [{"lineRenderer": {"items": items}}, {"lineRenderer": {"items": badges}}]}},
                "onSelectCommand": select
            }}}),
        );
        cards["result"][0].clone()
    };
    let show = json!({"browseEndpoint": {"browseId": "VLPL9Un5sKEFR9HqVWRzi3z4c_mKvDo_7Pb8",
        "pageAnimation": {"preloadPageConfig": {"ghostState": "GHOST_STATE_EPISODIC_SHOW_PAGE"}}}});
    let episodes = json!({"runs": [{"text": "56"}, {"text": " episodes"}]});
    // An episode's title is a title whatever it reads like.
    for title in ["Is big law cooked?", "S1 E1", "2020", "No views"] {
        let facts = ["Good Work", title];
        let card = read("Good Work", &facts, episodes.clone(), json!([]), show.clone());
        assert_eq!(card["id"], "dLED8z8tMhQ");
        assert_eq!(card["title"], title);
        assert_eq!(card["channel_title"], "Good Work");
        assert_eq!(
            card["show_playlist_id"],
            "PL9Un5sKEFR9HqVWRzi3z4c_mKvDo_7Pb8"
        );
        for field in ["view_count_label", "published_label", "duration_seconds"] {
            assert_eq!(card[field], Value::Null, "{card}");
        }
    }
    let paid = read(
        "Nathan for You",
        &["HBO Max", "S1 E1", "Yogurt Shop/Pizzeria"],
        json!({"simpleText": "21:15"}),
        json!([
            {"lineItemRenderer": {"badge": {"metadataBadgeRenderer": {"label": "HBO Max",
                "style": "BADGE_STYLE_TYPE_SIMPLE_BLUE_ICON", "icon": {"iconType": "LOCK"}}}}},
            {"lineItemRenderer": {"badge": {"metadataBadgeRenderer": {"label": "TV-14", "style": "BADGE_STYLE_TYPE_MEDIA"}}}}
        ]),
        json!({"commandExecutorCommand": {"commands": [
            {"browseEndpoint": {"browseId": "SCxCNsUWI6heRQC47lQ6jEYw"}},
            {"feedbackEndpoint": {"uiActions": {"hideEnclosingContainer": true}}}
        ]}}),
    );
    assert_eq!(paid["title"], "Nathan for You");
    assert_eq!(
        paid["channel_title"],
        "HBO Max • S1 E1 • Yogurt Shop/Pizzeria"
    );
    assert_eq!(paid["duration_seconds"], 1275.0);
    assert_eq!(paid["show_playlist_id"], Value::Null);
    assert_eq!(paid["access"], "offer");
}

#[test]
fn header_subscriber_label_needs_a_subscriber_count() {
    let header = |parts: Value| {
        json!({"header": {"pageHeaderRenderer": {"content": {"pageHeaderViewModel": {
        "title": {"dynamicTextViewModel": {"text": {"content": "Alpine Frame"}}},
        "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": parts}]}}
    }}}}, "metadata": {"channelMetadataRenderer": {"externalId": "UC1234567890123456789012", "title": "Alpine Frame"}}})
    };
    let parse = |parts: Value| {
        let html = page("ytInitialData", &header(parts));
        call(
            json!({"type": "parse_channel", "html": html, "channel_id": "UC1234567890123456789012"}),
        )
    };
    let channel =
        parse(json!([{"text": {"content": "@example"}}, {"text": {"content": "15 videos"}}]));
    assert_eq!(channel["result"]["handle"], "@example");
    assert!(channel["result"]["subscriber_label"].is_null());
    let channel =
        parse(json!([{"text": {"content": "@example"}}, {"text": {"content": "42K subscribers"}}]));
    assert_eq!(channel["result"]["subscriber_label"], "42K subscribers");
}

#[test]
fn owner_link_survives_every_supported_card_shape() {
    // videoRenderer: the link only under the channel thumbnail renderer.
    let cards = call(
        json!({"type": "parse_cards", "json": {"contents": [{"videoRenderer": {
            "videoId": "fixture_001", "title": {"simpleText": "Two"}, "ownerText": {"runs": [{"text": "Channel"}]},
            "channelThumbnailSupportedRenderers": {"channelThumbnailWithLinkRenderer": {
                "navigationEndpoint": {"browseEndpoint": {"browseId": "UC1234567890123456789012"}},
                "thumbnail": {"thumbnails": [{"url": "https://yt3.ggpht.com/UC_late", "width": 96, "height": 96}]}
            }}
        }}]}}),
    );
    assert_eq!(cards["result"][0]["channel_id"], "UC1234567890123456789012");
    assert_eq!(cards["result"][0]["channel_title"], "Channel");

    // lockupViewModel: the link in the decorated avatar's renderer context.
    let lockup = |id: &str, image: Value| {
        json!({"type": "parse_cards", "json": {"contents": [{"lockupViewModel": {
            "contentId": id, "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "contentImage": {"thumbnailViewModel": {"image": {"sources": []}, "overlays": []}},
            "metadata": {"lockupMetadataViewModel": {"title": {"content": "Three"}, "image": image,
                "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [{"text": {"content": "Channel"}}]}]}}}},
            "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"watchEndpoint": {"videoId": id}}}}}
        }}]}})
    };
    let cards = call(lockup(
        "fixture_003",
        json!({"decoratedAvatarViewModel": {"avatar": {"avatarViewModel": {"image": {"sources": []}}},
        "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"browseEndpoint": {"browseId": "UC1234567890123456789012"}}}}}}}),
    ));
    assert_eq!(cards["result"][0]["channel_id"], "UC1234567890123456789012");
    let cards = call(lockup(
        "fixture_004",
        json!({"decoratedAvatarViewModel": {"avatar": {"avatarViewModel": {"image": {"sources": []}}},
        "browseEndpoint": {"browseId": "UC1234567890123456789012"}}}),
    ));
    assert_eq!(cards["result"][0]["channel_id"], "UC1234567890123456789012");
    // An unrelated nested link is not the owner: no avatar link leaves the id absent.
    let cards = call(lockup(
        "fixture_005",
        json!({"decoratedAvatarViewModel": {"avatar": {"avatarViewModel": {"image": {"sources": []}}}}}),
    ));
    assert!(cards["result"][0]["channel_id"].is_null());
}

#[test]
fn parse_channel_reads_a_direct_web_data_answer_with_header_precedence() {
    let header = json!({"header": {"pageHeaderRenderer": {"content": {"pageHeaderViewModel": {
        "title": {"dynamicTextViewModel": {"text": {"content": "Alpine Frame"}}},
        "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [
            {"text": {"content": "@alpineframe"}}, {"text": {"content": "420K subscribers"}}
        ]}]}}
    }}}}});
    // Header alone, with no metadata renderer.
    let channel = call(
        json!({"type": "parse_channel", "json": header, "channel_id": "UC1234567890123456789012"}),
    );
    assert_eq!(channel["ok"], true);
    assert_eq!(channel["result"]["title"], "Alpine Frame");
    assert_eq!(channel["result"]["handle"], "@alpineframe");
    assert_eq!(channel["result"]["subscriber_label"], "420K subscribers");
    assert_eq!(channel["result"]["sources"], json!(["web"]));

    // The header wins over the metadata renderer's title and description.
    let with_metadata = json!({
        "header": header["header"],
        "metadata": {"channelMetadataRenderer": {"externalId": "UC1234567890123456789012", "title": "Old Title", "description": "Metadata description"}}
    });
    let channel = call(
        json!({"type": "parse_channel", "json": with_metadata, "channel_id": "UC1234567890123456789012"}),
    );
    assert_eq!(channel["result"]["title"], "Alpine Frame");
    assert_eq!(channel["result"]["description"], "Metadata description");
    assert_eq!(channel["result"]["sources"], json!(["web"]));

    // A metadata renderer naming another channel rejects the answer.
    let mismatched = json!({
        "header": header["header"],
        "metadata": {"channelMetadataRenderer": {"externalId": "UCother", "title": "Other"}}
    });
    let channel = call(
        json!({"type": "parse_channel", "json": mismatched, "channel_id": "UC1234567890123456789012"}),
    );
    assert_eq!(channel["error"]["code"], "invalid_response");

    // TV browse still wins over the web data shape when both are present.
    let tv = json!({"contents": {"channelHeaderRenderer": {"title": {"simpleText": "TV Title"}}},
        "header": header["header"]});
    let channel = call(
        json!({"type": "parse_channel", "json": tv, "channel_id": "UC1234567890123456789012"}),
    );
    assert_eq!(channel["result"]["title"], "TV Title");
    assert_eq!(channel["result"]["sources"], json!(["browse"]));
}

#[test]
fn parse_channel_reads_the_web_header_banner_from_html_and_direct_json() {
    // The web header names its banner under banner.imageBannerViewModel.image.
    let data = json!({"header": {"pageHeaderRenderer": {"content": {"pageHeaderViewModel": {
        "title": {"dynamicTextViewModel": {"text": {"content": "Alpine Frame"}}},
        "banner": {"imageBannerViewModel": {"image": {"sources": [
            {"url": "https://yt3.googleusercontent.com/test.png", "width": 1280, "height": 720}
        ]}}}
    }}}}});
    let html = page("ytInitialData", &data);
    let channel = call(
        json!({"type": "parse_channel", "html": html, "channel_id": "UC1234567890123456789012"}),
    );
    assert_eq!(channel["ok"], true);
    assert_eq!(
        channel["result"]["banner"]["url"],
        "https://yt3.googleusercontent.com/test.png"
    );
    assert_eq!(channel["result"]["banner"]["width"], 1280);
    assert_eq!(channel["result"]["banner"]["height"], 720);
    assert_eq!(channel["result"]["title"], "Alpine Frame");

    // The same header through the direct WEB JSON path.
    let channel = call(
        json!({"type": "parse_channel", "json": data, "channel_id": "UC1234567890123456789012"}),
    );
    assert_eq!(
        channel["result"]["banner"]["url"],
        "https://yt3.googleusercontent.com/test.png"
    );
    assert_eq!(channel["result"]["sources"], json!(["web"]));

    // The largest valid banner wins across the shapes.
    let data = json!({"header": {"pageHeaderRenderer": {"content": {"pageHeaderViewModel": {
        "title": {"dynamicTextViewModel": {"text": {"content": "Alpine Frame"}}},
        "banner": {"imageBannerViewModel": {"image": {"sources": [
            {"url": "https://yt3.googleusercontent.com/small.png", "width": 1060, "height": 175},
            {"url": "https://yt3.googleusercontent.com/big.png", "width": 2560, "height": 423}
        ]}}}
    }}}}});
    let channel = call(
        json!({"type": "parse_channel", "json": data, "channel_id": "UC1234567890123456789012"}),
    );
    assert_eq!(
        channel["result"]["banner"]["url"],
        "https://yt3.googleusercontent.com/big.png"
    );
}

#[test]
fn parse_channel_reads_the_banner_from_both_web_header_banner_shapes() {
    let parse = |banner: Value| {
        let data = json!({"header": {"pageHeaderRenderer": {"content": {"pageHeaderViewModel": {
            "title": {"dynamicTextViewModel": {"text": {"content": "Alpine Frame"}}},
            "banner": banner
        }}}}});
        let html = page("ytInitialData", &data);
        call(
            json!({"type": "parse_channel", "html": html, "channel_id": "UC1234567890123456789012"}),
        )
    };
    let source = json!([{"url": "https://yt3.googleusercontent.com/wide.png", "width": 1920, "height": 240}]);
    // banner.imageBannerViewModel.image.sources
    let channel = parse(json!({"imageBannerViewModel": {"image": {"sources": source}}}));
    assert_eq!(
        channel["result"]["banner"]["url"],
        "https://yt3.googleusercontent.com/wide.png"
    );
    assert_eq!(channel["result"]["banner"]["width"], 1920);
    assert_eq!(channel["result"]["banner"]["height"], 240);
    // banner.image.sources
    let channel = parse(json!({"image": {"sources": source}}));
    assert_eq!(
        channel["result"]["banner"]["url"],
        "https://yt3.googleusercontent.com/wide.png"
    );
    assert_eq!(channel["result"]["banner"]["width"], 1920);
}

#[test]
fn subscriber_label_carries_only_the_subscriber_count() {
    // The web header runs the subscriber and upload counts together with an icon between
    // them: text "10.1M126K", attachment at 5, accessibility "10.1 million subscribers, 126K videos".
    let data = json!({"header": {"pageHeaderRenderer": {"content": {"pageHeaderViewModel": {
        "title": {"dynamicTextViewModel": {"text": {"content": "MS NOW"}}},
        "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [
            {"text": {"content": "@msnow"}},
            {"text": {"content": "10.1M126K", "attachmentRuns": [{"startIndex": 5, "length": 0}]},
                "accessibilityLabel": "10.1 million subscribers, 126K videos"}
        ]}]}}
    }}}}, "metadata": {"channelMetadataRenderer": {"externalId": "UCaXkIU1QidjPwiAYu6GcHjg", "title": "MS NOW"}}});
    let html = page("ytInitialData", &data);
    for request in [
        json!({"type": "parse_channel", "html": html, "channel_id": "UCaXkIU1QidjPwiAYu6GcHjg"}),
        json!({"type": "parse_channel", "json": data, "channel_id": "UCaXkIU1QidjPwiAYu6GcHjg"}),
    ] {
        let channel = call(request);
        assert_eq!(channel["result"]["handle"], "@msnow");
        assert_eq!(channel["result"]["subscriber_label"], "10.1M subscribers");
    }

    // A plain subscriber part is kept as it is.
    let data = json!({"header": {"pageHeaderRenderer": {"content": {"pageHeaderViewModel": {
        "title": {"dynamicTextViewModel": {"text": {"content": "Alpine Frame"}}},
        "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [
            {"text": {"content": "@example"}}, {"text": {"content": "42K subscribers"}}
        ]}]}}
    }}}}});
    let channel = call(
        json!({"type": "parse_channel", "json": data, "channel_id": "UC1234567890123456789012"}),
    );
    assert_eq!(channel["result"]["subscriber_label"], "42K subscribers");

    // The TV header path: the subscriber part is kept, a "15 videos" part is not the label.
    let tv = json!({"contents": {"channelHeaderRenderer": {
        "title": {"simpleText": "TV Channel"},
        "subtitle": {"lineRenderer": {"items": [
            {"lineItemRenderer": {"text": {"runs": [{"text": "@tvchannel"}]}}},
            {"lineItemRenderer": {"text": {"simpleText": "•"}}},
            {"lineItemRenderer": {"text": {"simpleText": "114M subscribers"}}}
        ]}}
    }}});
    let channel = call(
        json!({"type": "parse_channel", "json": tv, "channel_id": "UC1234567890123456789012"}),
    );
    assert_eq!(channel["result"]["handle"], "@tvchannel");
    assert_eq!(channel["result"]["subscriber_label"], "114M subscribers");
    let tv = json!({"contents": {"channelHeaderRenderer": {
        "title": {"simpleText": "TV Channel"},
        "subtitle": {"lineRenderer": {"items": [
            {"lineItemRenderer": {"text": {"simpleText": "@tvchannel"}}},
            {"lineItemRenderer": {"text": {"simpleText": "15 videos"}}}
        ]}}
    }}});
    let channel = call(
        json!({"type": "parse_channel", "json": tv, "channel_id": "UC1234567890123456789012"}),
    );
    assert!(channel["result"]["subscriber_label"].is_null());
}

#[test]
fn tile_with_uc_video_id_is_kept_and_channel_tiles_are_excluded() {
    // An 11-character video id can start with UC: the endpoint-less tile is a video card.
    let cards = call(
        json!({"type": "parse_cards", "json": {"contents": [{"tileRenderer": {
            "contentId": "UCabcdefghi", "contentType": "TILE_CONTENT_TYPE_VIDEO"
        }}]}}),
    );
    let items = cards["result"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], "UCabcdefghi");
    assert_eq!(items[0]["content_kind"]["kind"], "video");

    // The control tile is kept too.
    let cards = call(
        json!({"type": "parse_cards", "json": {"contents": [{"tileRenderer": {
            "contentId": "ABabcdefghi", "contentType": "TILE_CONTENT_TYPE_VIDEO"
        }}]}}),
    );
    assert_eq!(cards["result"][0]["id"], "ABabcdefghi");

    // A channel tile: an actual channel id (UC plus 22 characters), with or without a type.
    for tile in [
        json!({"tileRenderer": {"contentId": "UCabcdefghijklmnopqrstuv", "contentType": "TILE_CONTENT_TYPE_CHANNEL"}}),
        json!({"tileRenderer": {"contentId": "UCabcdefghijklmnopqrstuv"}}),
        json!({"tileRenderer": {"contentId": "UCabcdefghijklmnopqrstuv", "onSelectCommand": {"browseEndpoint": {"browseId": "UCabcdefghijklmnopqrstuv"}}}}),
    ] {
        let cards = call(json!({"type": "parse_cards", "json": {"contents": [tile]}}));
        assert_eq!(cards["result"], json!([]));
    }
    // A channel id under browseEndpoint excludes the tile even with a video content type.
    let cards = call(json!({"type": "parse_cards", "json": {"tileRenderer": {
        "contentId": "video000001", "contentType": "TILE_CONTENT_TYPE_VIDEO",
        "onSelectCommand": {"browseEndpoint": {"browseId": "UCabcdefghijklmnopqrstuv"}}
    }}}));
    assert_eq!(cards["result"], json!([]));
}

#[test]
fn channel_description_keeps_the_full_metadata_description_over_the_header_preview() {
    let id = format!("UC{}", "A".repeat(22));
    let data = json!({
        "header": {"pageHeaderRenderer": {"content": {"pageHeaderViewModel": {
            "title": {"dynamicTextViewModel": {"text": {"content": "Title"}}},
            "description": {"descriptionPreviewViewModel": {"description": {"content": "Preview"}}}
        }}}},
        "metadata": {"channelMetadataRenderer": {"externalId": id, "title": "Title",
            "description": "This is the full description, including the last sentence."}}
    });
    let html = page("ytInitialData", &data);
    let channel = call(json!({"type": "parse_channel", "html": html, "channel_id": id}));
    assert_eq!(channel["ok"], true);
    assert_eq!(
        channel["result"]["description"],
        "This is the full description, including the last sentence."
    );
    assert_eq!(channel["result"]["sources"], json!(["channel_page"]));
    let channel = call(json!({"type": "parse_channel", "json": data, "channel_id": id}));
    assert_eq!(
        channel["result"]["description"],
        "This is the full description, including the last sentence."
    );

    // With no metadata description the header preview is used.
    let preview_only = json!({"header": {"pageHeaderRenderer": {"content": {"pageHeaderViewModel": {
        "title": {"dynamicTextViewModel": {"text": {"content": "Title"}}},
        "description": {"descriptionPreviewViewModel": {"description": {"content": "Preview"}}}
    }}}}});
    let channel = call(json!({"type": "parse_channel", "json": preview_only, "channel_id": id}));
    assert_eq!(channel["result"]["description"], "Preview");
}

#[test]
fn proxy_connect_sends_basic_scheme_and_surfaces_407() {
    // A CONNECT recorder that answers 407. It records each CONNECT request so the
    // Proxy-Authorization scheme can be checked.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_address = listener.local_addr().unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            sender.send(request).unwrap();
            let response = "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    let expected = base64_standard("test:test");
    let proxy_url = format!("http://test:test@127.0.0.1:{}", proxy_address.port());
    let check = |request: &str, host: &str| {
        assert!(
            request.starts_with(&format!("CONNECT {host}:443")),
            "{request}"
        );
        assert!(
            request.contains(&format!("Proxy-Authorization: Basic {expected}\r\n")),
            "{request}"
        );
        assert!(!request.contains("Proxy-Authorization: basic"), "{request}");
    };

    // channel: the browse and then the channel page fallback both go through the proxy, and
    // the 407 comes back with its status.
    let answer = call(
        json!({"type": "channel", "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw",
        "config": {"auth_base_url": "https://www.youtube.com", "proxy_url": proxy_url}}),
    );
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "request_failed", "{answer}");
    assert_eq!(answer["error"]["status"], 407, "{answer}");
    for _ in 0..2 {
        let request = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        check(&request, "www.youtube.com");
    }

    // video: the player request stays direct and succeeds; the watch page goes through the
    // proxy with the same scheme and 407.
    let (base_url, _player) = mock_server(vec![
        (
            200,
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}),
        ),
        (
            200,
            json!({"playabilityStatus": {"status": "OK"},
            "videoDetails": {"videoId": "EktGMkJeTlM", "lengthSeconds": "60"},
            "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}}),
        ),
    ]);
    let answer = call(json!({"type": "video", "video_id": "EktGMkJeTlM",
        "config": {"auth_base_url": base_url, "proxy_url": proxy_url}}));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "request_failed", "{answer}");
    assert_eq!(answer["error"]["status"], 407, "{answer}");
    // The watch page is plain HTTP here, so the proxy receives it as an absolute-form GET.
    let request = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(request.starts_with("GET http://127.0.0.1:"), "{request}");
    assert!(request.contains("/watch?v=EktGMkJeTlM&hl=en"), "{request}");
}

fn base64_standard(text: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes = text.as_bytes();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        out.push(TABLE[(b[0] >> 2) as usize] as char);
        out.push(TABLE[(((b[0] & 0x03) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b[1] & 0x0f) << 2) | (b[2] >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b[2] & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[test]
fn watch_page_without_microformat_recovers_date_and_kind_from_the_page_head() {
    // A proxied watch page whose player response carries no microformat: the page head
    // still names the publish date, and a Short's canonical URL is /shorts/{id}.
    let player = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "rYmRDYC1N1A", "lengthSeconds": "17"},
        "streamingData": {"adaptiveFormats": [{"itag": 137, "url": "https://stream.example.invalid/v.mp4", "mimeType": "video/mp4", "width": 1080, "height": 1920}]}
    });
    let shorts_html = format!(
        "<html><head><link rel=\"canonical\" href=\"https://www.youtube.com/shorts/rYmRDYC1N1A\"><meta itemprop=\"datePublished\" content=\"2026-11-19T05:00:00-08:00\"><meta itemprop=\"uploadDate\" content=\"2026-11-19T05:00:00-08:00\"></head><body><script>var ytInitialPlayerResponse = {};</script></body></html>",
        player
    );
    let page = youtube_tv_core::metadata::watch_page(&shorts_html, "rYmRDYC1N1A").unwrap();
    assert_eq!(
        page.published_date.as_deref(),
        Some("2026-11-19T05:00:00-08:00")
    );
    assert_eq!(page.published_at, Some(1795093200));
    assert_eq!(page.content_kind.kind, "short");
    assert_eq!(page.content_kind.source.as_deref(), Some("shorts_url"));

    // A regular upload without microformat: date from the head, kind from the page metadata.
    let player = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "EktGMkJeTlM", "lengthSeconds": "2416"}
    });
    let video_html = format!(
        "<html><head><link rel=\"canonical\" href=\"https://www.youtube.com/watch?v=EktGMkJeTlM\"><meta itemprop=\"datePublished\" content=\"2026-12-21T08:00:16-08:00\"></head><body><script>var ytInitialPlayerResponse = {};</script></body></html>",
        player
    );
    let page = youtube_tv_core::metadata::watch_page(&video_html, "EktGMkJeTlM").unwrap();
    assert_eq!(
        page.published_date.as_deref(),
        Some("2026-12-21T08:00:16-08:00")
    );
    assert_eq!(page.published_at, Some(1797868816));
    assert_eq!(page.content_kind.kind, "video");
    assert_eq!(page.content_kind.source.as_deref(), Some("page_metadata"));

    // A page whose head only has the JSON-LD video object still yields its upload date.
    let ld_html = "<html><head></head><body><script type=\"application/ld+json\">{\"@type\":\"VideoObject\",\"uploadDate\":\"2026-12-22T12:12:56-08:00\"}</script></body></html>";
    let page = youtube_tv_core::metadata::watch_page(ld_html, "aPqG5OIbiJo").unwrap();
    assert_eq!(
        page.published_date.as_deref(),
        Some("2026-12-22T12:12:56-08:00")
    );
    assert_eq!(page.content_kind.kind, "video");

    // A page with no date and no /shorts URL stays unknown.
    let bare = "<html><head><link rel=\"canonical\" href=\"https://www.youtube.com/watch?v=aPqG5OIbiJo\"></head><body><script>var ytInitialPlayerResponse = {\"videoDetails\":{\"videoId\":\"aPqG5OIbiJo\",\"lengthSeconds\":\"60\"}};</script></body></html>";
    let page = youtube_tv_core::metadata::watch_page(bare, "aPqG5OIbiJo").unwrap();
    assert!(page.published_date.is_none());
    assert_eq!(page.content_kind.kind, "unknown");
}

#[test]
fn watch_page_ignores_a_page_for_another_video_and_unrelated_upload_dates() {
    let player = json!({"playabilityStatus": {"status": "OK"}, "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60"}});
    let embedded = format!("<script>var ytInitialPlayerResponse = {};</script>", player);
    // A page whose canonical address names another video, even with a date, belongs to that
    // video and is rejected.
    let other = format!(
        "<html><head><link rel=\"canonical\" href=\"https://www.youtube.com/watch?v=01234567890\"><meta itemprop=\"datePublished\" content=\"2026-01-01T00:00:00Z\"></head><body>{embedded}</body></html>"
    );
    assert!(youtube_tv_core::metadata::watch_page(&other, "abcdefghijk").is_none());
    let og_other = format!(
        "<html><head><meta property=\"og:url\" content=\"https://www.youtube.com/shorts/01234567890\"><meta itemprop=\"datePublished\" content=\"2026-01-01T00:00:00Z\"></head><body>{embedded}</body></html>"
    );
    assert!(youtube_tv_core::metadata::watch_page(&og_other, "abcdefghijk").is_none());

    // An uploadDate that only appears inside ytInitialData.related belongs to a related video.
    let unrelated = format!(
        "<html><head></head><body>{embedded}<script>var ytInitialData = {{\"related\":[{{\"videoId\":\"01234567890\",\"uploadDate\":\"2026-01-01T00:00:00Z\"}}]}};</script></body></html>"
    );
    let page = youtube_tv_core::metadata::watch_page(&unrelated, "abcdefghijk").unwrap();
    assert!(page.published_date.is_none());
    assert_eq!(page.content_kind.kind, "unknown");

    // A JSON-LD VideoObject for another video is not this video's date; one for this video is.
    let other_object = format!(
        "<html><head></head><body>{embedded}<script type=\"application/ld+json\">{{\"@type\":\"VideoObject\",\"@id\":\"https://www.youtube.com/watch?v=01234567890\",\"uploadDate\":\"2026-01-01T00:00:00Z\"}}</script></body></html>"
    );
    assert!(
        youtube_tv_core::metadata::watch_page(&other_object, "abcdefghijk")
            .unwrap()
            .published_date
            .is_none()
    );
    let own_object = format!(
        "<html><head></head><body>{embedded}<script type=\"application/ld+json\">{{\"@type\":\"VideoObject\",\"@id\":\"https://www.youtube.com/watch?v\\u003dabcdefghijk\",\"uploadDate\":\"2026-01-01T00:00:00Z\"}}</script></body></html>"
    );
    assert_eq!(
        youtube_tv_core::metadata::watch_page(&own_object, "abcdefghijk")
            .unwrap()
            .published_date
            .as_deref(),
        Some("2026-01-01T00:00:00Z")
    );

    // A page with a date but no address for any video is not conflicting and still gives its date.
    let date_only = format!(
        "<html><head><meta itemprop=\"datePublished\" content=\"2026-01-01T00:00:00Z\"></head><body>{embedded}</body></html>"
    );
    assert_eq!(
        youtube_tv_core::metadata::watch_page(&date_only, "abcdefghijk")
            .unwrap()
            .published_date
            .as_deref(),
        Some("2026-01-01T00:00:00Z")
    );
}

#[test]
fn watch_page_diag_returns_only_structural_flags_and_public_facts() {
    // A proxied variant: the player answer has no microformat, the page head has the date,
    // and the canonical URL names the Short.
    let player = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "H4iECWYllc4", "lengthSeconds": "95"},
        "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
    });
    let page_html = format!(
        "<html><head><link rel=\"canonical\" href=\"https://www.youtube.com/shorts/H4iECWYllc4\"><meta itemprop=\"datePublished\" content=\"2026-12-20T10:00:00-08:00\"></head><body><script>var ytInitialPlayerResponse = {};</script></body></html>",
        player
    );
    let visitor = (
        200,
        "application/json",
        json!({"responseContext": {"visitorData": "anonymous-visitor"}}).to_string(),
    );
    let player_response = (200, "application/json", player.to_string());
    let (base_url, _receiver) = mixed_server(vec![
        visitor.clone(),
        player_response.clone(),
        (200, "text/html", page_html.clone()),
        visitor,
        player_response,
        (200, "text/html", page_html),
    ]);
    let answer = call(
        json!({"type": "watch_page_diag", "config": config(&base_url), "video_id": "H4iECWYllc4"}),
    );
    assert_eq!(answer["ok"], true, "{answer}");
    let diag = &answer["result"];
    assert_eq!(diag["video_id"], "H4iECWYllc4");
    assert_eq!(diag["sources"], json!(["player", "watch_page"]));
    assert_eq!(diag["published_date"], "2026-12-20T10:00:00-08:00");
    assert_eq!(diag["content_kind"]["kind"], "short");
    assert_eq!(diag["content_kind"]["source"], "shorts_url");
    assert_eq!(diag["date_source"], "itemprop_date_published");
    assert_eq!(diag["player_has_microformat"], false);
    assert_eq!(diag["page_canonical_is_shorts"], true);
    assert_eq!(diag["page_accepted"], true);
    // Only allowlisted keys: no URLs, visitor data or media addresses anywhere in the result.
    let text = diag.to_string();
    assert!(!text.contains("http"), "{text}");
    assert!(!text.contains("anonymous-visitor"), "{text}");
    assert!(!text.contains("media.example"), "{text}");
    let keys = diag
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    for key in keys {
        assert!(
            matches!(
                key,
                "video_id"
                    | "sources"
                    | "published_date"
                    | "published_at"
                    | "content_kind"
                    | "html_bytes"
                    | "date_source"
                    | "page_accepted"
            ) || key.starts_with("player_")
                || key.starts_with("microformat_")
                || key.starts_with("data_")
                || key.starts_with("page_")
                || key.starts_with("web_microformat_")
                || key.starts_with("page_ld_json"),
            "unexpected key {key}"
        );
    }
}

#[test]
fn watch_page_matches_the_json_ld_video_object_for_this_video_in_a_graph() {
    let player = json!({"playabilityStatus": {"status": "OK"}, "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60"}});
    let embedded = format!("<script>var ytInitialPlayerResponse = {};</script>", player);
    // An @graph whose first VideoObject belongs to another video and whose second is this one.
    let graph = format!(
        "<html><head></head><body>{embedded}<script type=\"application/ld+json\">{{\"@context\":\"https://schema.org\",\"@graph\":[{{\"@type\":\"VideoObject\",\"@id\":\"https://www.youtube.com/watch?v=01234567890\",\"uploadDate\":\"2026-01-01T00:00:00Z\"}},{{\"@type\":\"VideoObject\",\"@id\":\"https://www.youtube.com/watch?v=abcdefghijk\",\"uploadDate\":\"2026-02-02T00:00:00Z\"}}]}}</script></body></html>"
    );
    let page = youtube_tv_core::metadata::watch_page(&graph, "abcdefghijk").unwrap();
    assert_eq!(page.published_date.as_deref(), Some("2026-02-02T00:00:00Z"));
    assert_eq!(page.published_at, Some(1769990400));

    // Only the other video's object: no date for this one.
    let other_only = format!(
        "<html><head></head><body>{embedded}<script type=\"application/ld+json\">{{\"@graph\":[{{\"@type\":\"VideoObject\",\"@id\":\"https://www.youtube.com/watch?v=01234567890\",\"uploadDate\":\"2026-01-01T00:00:00Z\"}}]}}</script></body></html>"
    );
    let page = youtube_tv_core::metadata::watch_page(&other_only, "abcdefghijk").unwrap();
    assert!(page.published_date.is_none());
    assert_eq!(page.content_kind.kind, "unknown");

    // This video's object first with a Shorts @id.
    let shorts_graph = format!(
        "<html><head></head><body>{embedded}<script type=\"application/ld+json\">{{\"@graph\":[{{\"@type\":\"VideoObject\",\"@id\":\"https://www.youtube.com/shorts/abcdefghijk\",\"uploadDate\":\"2026-03-03T00:00:00Z\"}},{{\"@type\":\"VideoObject\",\"@id\":\"https://www.youtube.com/watch?v=01234567890\",\"uploadDate\":\"2026-01-01T00:00:00Z\"}}]}}</script></body></html>"
    );
    let page = youtube_tv_core::metadata::watch_page(&shorts_graph, "abcdefghijk").unwrap();
    assert_eq!(page.published_date.as_deref(), Some("2026-03-03T00:00:00Z"));
}

#[test]
fn watch_page_ignores_a_data_microformat_whose_canonical_names_another_video() {
    // The initial data's microformatDataRenderer names another video: its date and category
    // are that video's, so this video gets neither.
    let data = json!({"microformat": {"microformatDataRenderer": {
        "publishDate": "2026-03-04T05:06:07Z",
        "category": "Gaming",
        "urlCanonical": "https://www.youtube.com/shorts/01234567890"
    }}});
    let html = format!("<html><body>{}</body></html>", page("ytInitialData", &data));
    let watch = youtube_tv_core::metadata::watch_page(&html, "abcdefghijk").unwrap();
    assert!(watch.published_date.is_none());
    assert!(watch.published_at.is_none());
    assert_eq!(watch.content_kind.kind, "unknown");

    // A renderer whose canonical names this video, or has none, still counts.
    let own = json!({"microformat": {"microformatDataRenderer": {
        "publishDate": "2026-03-04T05:06:07Z",
        "category": "Gaming",
        "urlCanonical": "https://www.youtube.com/watch?v=abcdefghijk"
    }}});
    let html = format!("<html><body>{}</body></html>", page("ytInitialData", &own));
    let watch = youtube_tv_core::metadata::watch_page(&html, "abcdefghijk").unwrap();
    assert_eq!(
        watch.published_date.as_deref(),
        Some("2026-03-04T05:06:07Z")
    );
    assert_eq!(watch.published_at, Some(1772600767));
    assert_eq!(watch.content_kind.kind, "video");
}

#[test]
fn watch_page_matches_a_json_ld_object_on_any_video_identity_it_carries() {
    let player = json!({"playabilityStatus": {"status": "OK"}, "videoDetails": {"videoId": "short_clip1", "lengthSeconds": "60"}});
    let embedded = format!("<script>var ytInitialPlayerResponse = {};</script>", player);
    let canonical = "<link rel=\"canonical\" href=\"https://www.youtube.com/watch?v=short_clip1\">";
    let page_for = |objects: &str| {
        let html = format!(
            "<html><head>{canonical}</head><body>{embedded}<script type=\"application/ld+json\">{{\"@context\":\"https://schema.org\",\"@graph\":[{objects}]}}</script></body></html>"
        );
        youtube_tv_core::metadata::watch_page(&html, "short_clip1").unwrap()
    };
    let other_first = r#"{"@type":"VideoObject","embedUrl":"https://www.youtube.com/embed/other_clip1","uploadDate":"2020-05-07T09:00:00Z"},{"@type":"VideoObject","embedUrl":"https://www.youtube.com/embed/short_clip1","uploadDate":"2026-11-23T09:00:00Z"}"#;
    let this_first = r#"{"@type":"VideoObject","embedUrl":"https://www.youtube.com/embed/short_clip1","uploadDate":"2026-11-23T09:00:00Z"},{"@type":"VideoObject","embedUrl":"https://www.youtube.com/embed/other_clip1","uploadDate":"2020-05-07T09:00:00Z"}"#;
    assert_eq!(
        page_for(other_first).published_date.as_deref(),
        Some("2026-11-23T09:00:00Z")
    );
    assert_eq!(
        page_for(this_first).published_date.as_deref(),
        Some("2026-11-23T09:00:00Z")
    );
    assert_eq!(page_for(this_first).published_at, Some(1795424400));

    // The same for a contentUrl watch address and for a bare identifier.
    let content_url = r#"{"@type":"VideoObject","contentUrl":"https://www.youtube.com/watch?v=other_clip1","uploadDate":"2020-05-07T09:00:00Z"},{"@type":"VideoObject","contentUrl":"https://www.youtube.com/watch?v=short_clip1","uploadDate":"2026-11-23T09:00:00Z"}"#;
    assert_eq!(
        page_for(content_url).published_date.as_deref(),
        Some("2026-11-23T09:00:00Z")
    );
    let bare_id = r#"{"@type":"VideoObject","@id":"other_clip1","uploadDate":"2020-05-07T09:00:00Z"},{"@type":"VideoObject","@id":"short_clip1","uploadDate":"2026-11-23T09:00:00Z"}"#;
    assert_eq!(
        page_for(bare_id).published_date.as_deref(),
        Some("2026-11-23T09:00:00Z")
    );
    let bare_identifier = r#"{"@type":"VideoObject","identifier":"other_clip1","uploadDate":"2020-05-07T09:00:00Z"},{"@type":"VideoObject","identifier":"short_clip1","uploadDate":"2026-11-23T09:00:00Z"}"#;
    assert_eq!(
        page_for(bare_identifier).published_date.as_deref(),
        Some("2026-11-23T09:00:00Z")
    );

    // Only another video's object: no date. Two objects for this video that disagree: no date.
    let other_only = r#"{"@type":"VideoObject","embedUrl":"https://www.youtube.com/embed/other_clip1","uploadDate":"2020-05-07T09:00:00Z"}"#;
    assert!(page_for(other_only).published_date.is_none());
    let conflicting = r#"{"@type":"VideoObject","url":"https://www.youtube.com/watch?v=short_clip1","uploadDate":"2020-05-07T09:00:00Z"},{"@type":"VideoObject","url":"https://www.youtube.com/watch?v=short_clip1","uploadDate":"2026-11-23T09:00:00Z"}"#;
    assert!(page_for(conflicting).published_date.is_none());

    // A date-only JSON-LD value is not a timestamped publish date, so it is not used.
    let date_only = r#"{"@type":"VideoObject","embedUrl":"https://www.youtube.com/embed/short_clip1","uploadDate":"2026-11-23"}"#;
    assert!(page_for(date_only).published_date.is_none());
}

#[test]
fn video_retries_once_when_the_page_arrives_without_chapters() {
    // The first page carries no chapter markers; the second does. One retry recovers them.
    let tv_player = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "EktGMkJeTlM", "lengthSeconds": "2416"},
        "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}
    });
    let chapters_data = json!({
        "playerOverlays": {"playerOverlayRenderer": {"decoratedPlayerBarRenderer": {"decoratedPlayerBarRenderer": {"playerBar": {"multiMarkersPlayerBarRenderer": {"markersMap": [{"key": "DESCRIPTION_CHAPTERS", "value": {"chapters": [
            {"chapterRenderer": {"title": {"simpleText": "Intro"}, "timeRangeStartMillis": 0}},
            {"chapterRenderer": {"title": {"simpleText": "Body"}, "timeRangeStartMillis": 60000}}
        ]}}]}}}}}}
    });
    let bare = format!(
        "<html><body>{}{}</body></html>",
        page("ytInitialPlayerResponse", &tv_player),
        page("ytInitialData", &json!({"playerOverlays": {}}))
    );
    let full = format!(
        "<html><body>{}{}</body></html>",
        page("ytInitialPlayerResponse", &tv_player),
        page("ytInitialData", &chapters_data)
    );
    let (base_url, receiver) = mixed_server(vec![
        (200, "application/json", json!({"responseContext": {"visitorData": "anonymous-visitor"}}).to_string()),
        (200, "application/json", tv_player.to_string()),
        (200, "text/html", bare),
        (200, "text/html", full),
        (200, "application/json", json!({
            "playabilityStatus": {"status": "UNPLAYABLE"},
            "videoDetails": {"videoId": "EktGMkJeTlM"},
            "microformat": {"playerMicroformatRenderer": {"externalVideoId": "EktGMkJeTlM", "publishDate": "2026-12-21T08:00:16-08:00", "category": "Gaming"}}
        }).to_string()),
    ]);
    let answer =
        call(json!({"type": "video", "config": config(&base_url), "video_id": "EktGMkJeTlM"}));
    assert_eq!(answer["ok"], true, "{answer}");
    let video = &answer["result"];
    assert_eq!(video["chapters"].as_array().unwrap().len(), 2, "{video}");
    assert_eq!(video["chapters"][0]["title"], "Intro");
    let requests = received(&receiver, 5);
    assert!(
        requests[3].starts_with("GET /watch?v=EktGMkJeTlM"),
        "{}",
        requests[3]
    );

    // A page that still carries none leaves the chapters empty after the one retry.
    let (base_url, receiver) = mixed_server(vec![
        (200, "application/json", json!({"responseContext": {"visitorData": "anonymous-visitor"}}).to_string()),
        (200, "application/json", tv_player.to_string()),
        (200, "text/html", format!("<html><body>{}{}</body></html>", page("ytInitialPlayerResponse", &tv_player), page("ytInitialData", &json!({"playerOverlays": {}})))),
        (200, "text/html", format!("<html><body>{}{}</body></html>", page("ytInitialPlayerResponse", &tv_player), page("ytInitialData", &json!({"playerOverlays": {}})))),
        (200, "application/json", json!({"playabilityStatus": {"status": "UNPLAYABLE"}, "videoDetails": {"videoId": "EktGMkJeTlM"}, "microformat": {"playerMicroformatRenderer": {"externalVideoId": "EktGMkJeTlM", "publishDate": "2026-12-21T08:00:16-08:00", "category": "Gaming"}}}).to_string()),
    ]);
    let answer =
        call(json!({"type": "video", "config": config(&base_url), "video_id": "EktGMkJeTlM"}));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["chapters"].as_array().unwrap().len(), 0);
    let _ = received(&receiver, 5);
}

#[test]
fn video_fills_the_proxy_variant_from_the_web_microformat() {
    // The TV answer has no microformat and a portrait format; the proxied page shows only the
    // visible date; the WEB answer carries the microformat that names the Short and its time.
    let tv_player = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "H4iECWYllc4", "lengthSeconds": "95"},
        "streamingData": {"adaptiveFormats": [
            {"itag": 137, "url": "https://stream.example.invalid/v.mp4", "mimeType": "video/mp4", "width": 1080, "height": 1920}
        ]}
    });
    let page_html = format!(
        "<html><body>{}{}</body></html>",
        page("ytInitialPlayerResponse", &tv_player),
        page(
            "ytInitialData",
            &json!({
                "playerOverlays": {"playerOverlayRenderer": {"videoPrimaryInfoRenderer": {"dateText": {"simpleText": "Jan 27, 2026"}}}}
            })
        )
    );
    let web_player = json!({
        "playabilityStatus": {"status": "UNPLAYABLE"},
        "videoDetails": {"videoId": "H4iECWYllc4", "lengthSeconds": "95"},
        "microformat": {"playerMicroformatRenderer": {
            "externalVideoId": "H4iECWYllc4",
            "publishDate": "2026-01-27T10:25:34-08:00",
            "uploadDate": "2026-01-27T10:25:34-08:00",
            "category": "News & Politics",
            "isShortsEligible": true
        }}
    });
    let (base_url, receiver) = mixed_server(vec![
        (
            200,
            "application/json",
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}).to_string(),
        ),
        (200, "application/json", tv_player.to_string()),
        (200, "text/html", page_html.clone()),
        (200, "text/html", page_html),
        (200, "application/json", web_player.to_string()),
    ]);
    let answer =
        call(json!({"type": "video", "config": config(&base_url), "video_id": "H4iECWYllc4"}));
    assert_eq!(answer["ok"], true, "{answer}");
    let video = &answer["result"];
    assert_eq!(video["published_date"], "2026-01-27T10:25:34-08:00");
    assert_eq!(video["published_at"], 1769538334_u64);
    assert_eq!(video["content_kind"]["kind"], "short");
    assert_eq!(video["content_kind"]["source"], "shorts_eligible");
    assert_eq!(
        video["sources"],
        json!(["player", "watch_page", "web_microformat"])
    );
    let requests = received(&receiver, 5);
    assert!(
        requests[4].contains("\"clientName\":\"WEB\""),
        "{}",
        requests[4]
    );

    // `parts: ["player"]` stays on the TV answer alone.
    let (base_url, receiver) = mixed_server(vec![
        (
            200,
            "application/json",
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}).to_string(),
        ),
        (200, "application/json", tv_player.to_string()),
    ]);
    let answer = call(
        json!({"type": "video", "config": config(&base_url), "video_id": "H4iECWYllc4", "parts": ["player"]}),
    );
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["content_kind"]["kind"], "unknown");
    assert_eq!(answer["result"]["published_date"], Value::Null);
    assert_eq!(answer["result"]["sources"], json!(["player"]));
    let _ = received(&receiver, 2);
}

#[test]
fn video_ignores_a_web_answer_that_names_another_video() {
    // The WEB answer is UNPLAYABLE with no videoDetails and names another video in its
    // microformat: its publish date and category are that video's, not this one's.
    let tv_player = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "95"},
        "streamingData": {"adaptiveFormats": [
            {"itag": 137, "url": "https://stream.example.invalid/v.mp4", "mimeType": "video/mp4", "width": 1080, "height": 1920}
        ]}
    });
    let page_html = format!(
        "<html><body>{}{}</body></html>",
        page("ytInitialPlayerResponse", &tv_player),
        page(
            "ytInitialData",
            &json!({
                "playerOverlays": {"playerOverlayRenderer": {"videoPrimaryInfoRenderer": {"dateText": {"simpleText": "Jan 27, 2026"}}}}
            })
        )
    );
    let other_web = json!({
        "playabilityStatus": {"status": "UNPLAYABLE"},
        "microformat": {"playerMicroformatRenderer": {
            "externalVideoId": "01234567890",
            "publishDate": "2020-05-07T09:00:00Z",
            "category": "News & Politics",
            "isShortsEligible": true
        }}
    });
    let conflicting_web = json!({
        "playabilityStatus": {"status": "UNPLAYABLE"},
        "videoDetails": {"videoId": "abcdefghijk"},
        "microformat": {"playerMicroformatRenderer": {
            "externalVideoId": "01234567890",
            "publishDate": "2020-05-07T09:00:00Z",
            "category": "News & Politics",
            "isShortsEligible": true
        }}
    });
    let anonymous_web = json!({
        "playabilityStatus": {"status": "UNPLAYABLE"},
        "microformat": {"playerMicroformatRenderer": {
            "publishDate": "2020-05-07T09:00:00Z",
            "category": "News & Politics",
            "isShortsEligible": true
        }}
    });
    for web in [other_web, conflicting_web, anonymous_web] {
        let (base_url, _receiver) = mixed_server(vec![
            (
                200,
                "application/json",
                json!({"responseContext": {"visitorData": "anonymous-visitor"}}).to_string(),
            ),
            (200, "application/json", tv_player.to_string()),
            (200, "text/html", page_html.clone()),
            (200, "application/json", web.to_string()),
        ]);
        let answer =
            call(json!({"type": "video", "config": config(&base_url), "video_id": "abcdefghijk"}));
        assert_eq!(answer["ok"], true, "{answer}");
        let video = &answer["result"];
        assert_eq!(video["published_date"], "2026-01-27", "{web}");
        assert_eq!(video["published_at"], Value::Null);
        assert_eq!(video["content_kind"]["kind"], "video");
        assert_eq!(video["content_kind"]["source"], "page_metadata");
        assert_eq!(video["sources"], json!(["player", "watch_page"]));
    }

    // A WEB answer that names this video (both identities agreeing) fills the date and kind.
    let own_web = json!({
        "playabilityStatus": {"status": "UNPLAYABLE"},
        "videoDetails": {"videoId": "abcdefghijk"},
        "microformat": {"playerMicroformatRenderer": {
            "externalVideoId": "abcdefghijk",
            "publishDate": "2020-05-07T09:00:00Z",
            "category": "News & Politics",
            "isShortsEligible": true
        }}
    });
    let (base_url, _receiver) = mixed_server(vec![
        (
            200,
            "application/json",
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}).to_string(),
        ),
        (200, "application/json", tv_player.to_string()),
        (200, "text/html", page_html.clone()),
        (200, "text/html", page_html),
        (200, "application/json", own_web.to_string()),
    ]);
    let answer =
        call(json!({"type": "video", "config": config(&base_url), "video_id": "abcdefghijk"}));
    assert_eq!(answer["ok"], true, "{answer}");
    let video = &answer["result"];
    assert_eq!(video["published_date"], "2020-05-07T09:00:00Z");
    assert_eq!(video["published_at"], 1588842000_u64);
    assert_eq!(video["content_kind"]["kind"], "short");
    assert_eq!(video["content_kind"]["source"], "shorts_eligible");
    assert_eq!(
        video["sources"],
        json!(["player", "watch_page", "web_microformat"])
    );
}

#[test]
fn watch_page_diag_reports_the_web_microformat_for_the_proxy_variant() {
    let tv_player = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "H4iECWYllc4", "lengthSeconds": "95"},
        "streamingData": {"adaptiveFormats": [
            {"itag": 137, "url": "https://stream.example.invalid/v.mp4", "mimeType": "video/mp4", "width": 1080, "height": 1920}
        ]}
    });
    let page_html = format!(
        "<html><body>{}{}</body></html>",
        page("ytInitialPlayerResponse", &tv_player),
        page(
            "ytInitialData",
            &json!({
                "playerOverlays": {"playerOverlayRenderer": {"videoPrimaryInfoRenderer": {"dateText": {"simpleText": "Jan 27, 2026"}}}}
            })
        )
    );
    let web_player = json!({
        "playabilityStatus": {"status": "UNPLAYABLE"},
        "videoDetails": {"videoId": "H4iECWYllc4", "lengthSeconds": "95"},
        "microformat": {"playerMicroformatRenderer": {
            "externalVideoId": "H4iECWYllc4",
            "publishDate": "2026-01-27T10:25:34-08:00",
            "uploadDate": "2026-01-27T10:25:34-08:00",
            "category": "News & Politics",
            "isShortsEligible": true
        }}
    });
    let (base_url, _receiver) = mixed_server(vec![
        (
            200,
            "application/json",
            json!({"responseContext": {"visitorData": "anonymous-visitor"}}).to_string(),
        ),
        (200, "application/json", tv_player.to_string()),
        (200, "text/html", page_html),
        (200, "application/json", web_player.to_string()),
    ]);
    let answer = call(
        json!({"type": "watch_page_diag", "config": config(&base_url), "video_id": "H4iECWYllc4"}),
    );
    assert_eq!(answer["ok"], true, "{answer}");
    let diag = &answer["result"];
    assert_eq!(diag["date_source"], "web_microformat");
    assert_eq!(diag["published_at"], 1769538334_u64);
    assert_eq!(diag["content_kind"]["kind"], "short");
    assert_eq!(diag["content_kind"]["source"], "shorts_eligible");
    assert_eq!(diag["web_microformat_used"], true);
    assert_eq!(diag["web_microformat_has_publish_date"], true);
    assert_eq!(diag["web_microformat_has_category"], true);
    assert_eq!(diag["web_microformat_has_shorts_eligible"], true);
    assert_eq!(
        diag["sources"],
        json!(["player", "watch_page", "web_microformat"])
    );
}

#[test]
fn storyboard_keeps_a_derived_interval_sheet_when_the_duration_is_unknown() {
    let spec = "https://i.ytimg.com/sb/abcdefghijk/storyboard3_L$L/$N.jpg|48#27#100#10#10#0#default#rs$combined";
    let parsed = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "abcdefghijk"},
        "storyboards": {"playerStoryboardSpecRenderer": {"spec": spec}}
    }}));
    let board = &parsed["result"]["storyboard"];
    assert_eq!(board["count"], 100);
    assert_eq!(board["interval_seconds"], 0.0);
    assert_eq!(board["sheets"].as_array().unwrap().len(), 1);

    // With the duration the interval is derived as before.
    let parsed = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "123"},
        "storyboards": {"playerStoryboardSpecRenderer": {"spec": spec}}
    }}));
    let board = &parsed["result"]["storyboard"];
    assert_eq!(board["count"], 100);
    assert!((board["interval_seconds"].as_f64().unwrap() - 1.23).abs() < 1e-9);

    // A fixed 2000 ms interval survives either way.
    let fixed = "https://i.ytimg.com/sb/abcdefghijk/storyboard3_L$L/$N.jpg|48#27#100#10#10#2000#default#rs$combined";
    let parsed = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "abcdefghijk"},
        "storyboards": {"playerStoryboardSpecRenderer": {"spec": fixed}}
    }}));
    assert_eq!(parsed["result"]["storyboard"]["interval_seconds"], 2.0);
}

#[test]
fn storyboard_prefers_a_timed_level_over_an_untimed_one() {
    // No duration: the 48px level derives its interval from the duration (unknown), the 32px
    // level has a fixed 5000 ms interval. The timed level wins.
    let mixed = "https://i.ytimg.com/sb/abcdefghijk/storyboard3_L$L/$N.jpg|48#27#100#10#10#0#default#rs$combined|32#18#100#10#10#5000#M$M#test";
    let parsed = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "abcdefghijk"},
        "storyboards": {"playerStoryboardSpecRenderer": {"spec": mixed}}
    }}));
    let board = &parsed["result"]["storyboard"];
    assert_eq!(board["level"], 1);
    assert_eq!(board["width"], 32);
    assert_eq!(board["interval_seconds"], 5.0);
    assert_eq!(board["sheets"].as_array().unwrap().len(), 1);

    // Only the untimed level: it is kept with interval 0.
    let untimed = "https://i.ytimg.com/sb/abcdefghijk/storyboard3_L$L/$N.jpg|48#27#100#10#10#0#default#rs$combined";
    let parsed = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "abcdefghijk"},
        "storyboards": {"playerStoryboardSpecRenderer": {"spec": untimed}}
    }}));
    let board = &parsed["result"]["storyboard"];
    assert_eq!(board["width"], 48);
    assert_eq!(board["interval_seconds"], 0.0);
    assert_eq!(board["sheets"].as_array().unwrap().len(), 1);

    // With a duration both are timed and the wider level still wins.
    let parsed = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "123"},
        "storyboards": {"playerStoryboardSpecRenderer": {"spec": mixed}}
    }}));
    assert_eq!(parsed["result"]["storyboard"]["width"], 48);
}

#[test]
fn watch_page_recovers_date_and_kind_from_initial_data_when_microformat_is_absent() {
    let player = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "H4iECWYllc4", "lengthSeconds": "95"},
        "streamingData": {"adaptiveFormats": [{"itag": 137, "url": "https://stream.example.invalid/v.mp4", "mimeType": "video/mp4", "width": 1080, "height": 1920}]}
    });
    // The proxied variant: no player microformat, no head markers; ytInitialData carries
    // microformatDataRenderer with the publish date and canonical address.
    let data = json!({
        "microformat": {"microformatDataRenderer": {
            "publishDate": "2026-12-20T10:00:00-08:00",
            "uploadDate": "2026-12-20T10:00:00-08:00",
            "category": "Entertainment",
            "urlCanonical": "https://www.youtube.com/shorts/H4iECWYllc4"
        }},
        "contents": {"videoPrimaryInfoRenderer": {"dateText": {"simpleText": "Dec 20, 2026"}}}
    });
    let html = format!(
        "<html><head></head><body><script>var ytInitialPlayerResponse = {};</script><script>var ytInitialData = {};</script></body></html>",
        player, data
    );
    let page = youtube_tv_core::metadata::watch_page(&html, "H4iECWYllc4").unwrap();
    assert_eq!(
        page.published_date.as_deref(),
        Some("2026-12-20T10:00:00-08:00")
    );
    assert_eq!(page.published_at, Some(1797789600));
    assert_eq!(page.content_kind.kind, "short");
    assert_eq!(page.content_kind.source.as_deref(), Some("shorts_url"));

    // Without a timestamped date, the visible date in videoPrimaryInfoRenderer is used as a
    // date only; published_at stays absent and the kind comes from the page.
    let data = json!({
        "contents": {"videoPrimaryInfoRenderer": {"dateText": {"simpleText": "Dec 21, 2026"}}}
    });
    let html = format!(
        "<html><head></head><body><script>var ytInitialPlayerResponse = {};</script><script>var ytInitialData = {};</script></body></html>",
        player, data
    );
    let page = youtube_tv_core::metadata::watch_page(&html, "H4iECWYllc4").unwrap();
    assert_eq!(page.published_date.as_deref(), Some("2026-12-21"));
    assert!(page.published_at.is_none());
    assert_eq!(page.content_kind.kind, "video");
    assert_eq!(page.content_kind.source.as_deref(), Some("page_metadata"));

    // A display date on a related card is not this video's date.
    let data = json!({
        "related": [{"videoPrimaryInfoRenderer": {"dateText": {"simpleText": "Jan 1, 2020"}}}]
    });
    let html = format!(
        "<html><head></head><body><script>var ytInitialPlayerResponse = {};</script><script>var ytInitialData = {};</script></body></html>",
        player, data
    );
    let page = youtube_tv_core::metadata::watch_page(&html, "H4iECWYllc4").unwrap();
    assert!(page.published_date.is_none());
    assert_eq!(page.content_kind.kind, "unknown");
}

#[test]
fn a_signed_in_player_stays_direct_while_uploads_uses_the_proxy() {
    // A proxy that records the absolute URL it receives. The signed-in player request (and
    // its visitor) must reach the player host directly; `uploads` goes through the proxy.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_address = listener.local_addr().unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream);
            sender.send(request).unwrap();
            let lockup = json!({"richItemRenderer": {"content": {"lockupViewModel": {
                "contentId": "abc12345678", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                "metadata": {"lockupMetadataViewModel": {"title": {"content": "An upload"}}},
                "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"watchEndpoint": {"videoId": "abc12345678"}}}}}
            }}}});
            let body = json!({"contents": {"twoColumnBrowseResultsRenderer": {"tabs": [
                {"tabRenderer": {"title": "Videos", "selected": true, "content": {"richGridRenderer": {"contents": [lockup]}}}}
            ]}}}).to_string();
            let response = format!(
                "HTTP/1.1 200 Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
    });
    let (player_url, player_receiver) = mock_server(vec![
        (200, json!({"page": "/s/player/abc123def/"})),
        (200, json!({"script": "var s={signatureTimestamp:20802};"})),
        (
            200,
            json!({"playabilityStatus": {"status": "OK"}, "videoDetails": {"videoId": "dQw4w9WgXcQ", "lengthSeconds": "60"},
                "streamingData": {"hlsManifestUrl": "https://media.example.invalid/master.m3u8"}}),
        ),
    ]);
    let answer = call(json!({
        "type": "player",
        "video_id": "dQw4w9WgXcQ",
        "credential": {"access_token": "stored-access", "expires_at": 1_900_000_000},
        "signed_in": true,
        "config": {"auth_base_url": player_url, "proxy_url": format!("http://{proxy_address}")}
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["authenticated"], true);
    // The TV page, its player script and the signed-in player request went straight to the
    // player host, not the proxy.
    let direct = received(&player_receiver, 3);
    assert!(direct[0].starts_with("GET /tv"), "{}", direct[0]);
    assert!(direct[1].starts_with("GET /s/player/abc123def/"), "{}", direct[1]);
    assert!(direct[2].starts_with("POST /youtubei/v1/player?"), "{}", direct[2]);
    assert!(direct[2].contains("Authorization: Bearer stored-access"));

    // uploads goes through the proxy as an absolute-form request.
    let uploads = call(json!({
        "type": "uploads",
        "channel_id": "UCjq9ElqnV7Df6NLb4oDHKqQ",
        "config": {"auth_base_url": player_url, "proxy_url": format!("http://{proxy_address}")}
    }));
    assert_eq!(uploads["ok"], true, "{uploads}");
    assert_eq!(uploads["result"]["cards"][0]["id"], "abc12345678");
    let proxied = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(proxied.starts_with("POST http://"), "{proxied}");
    assert!(proxied.contains("/youtubei/v1/browse"));
}

#[test]
fn rotating_proxy_urls_keep_a_bounded_agent_cache() {
    // Each proxy URL gets an agent; a host that rotates sessions must not keep an agent (and
    // its sockets) for every URL it ever used. The cache is bounded; the agent for the URL
    // used last is kept, so a repeat call reuses it.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for _ in 0..20 {
            let Ok((mut stream, _)) = listener.accept() else { break };
            let request = read_request(&mut stream);
            sender.send(request).unwrap();
            let body = json!({"contents": {}}).to_string();
            let response = format!(
                "HTTP/1.1 200 Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    // Twenty different proxy URLs (one listener; distinct credentials make distinct URLs).
    for index in 0..20 {
        let answer = call(json!({
            "type": "browse",
            "config": {"auth_base_url": "http://127.0.0.1:9", "proxy_url": format!("http://user{index}:pass{index}@{address}")},
            "body": {"browseId": "FEwhat_to_watch"}
        }));
        assert_eq!(answer["ok"], true, "{answer}");
    }
    let requests = received(&receiver, 20);
    assert!(requests.iter().all(|request| request.starts_with("POST http://127.0.0.1:9/")), "{requests:?}");
}

#[test]
fn an_anonymous_http_refusal_asks_the_account_before_giving_up() {
    // Anonymous player answers 403 (a rate limit on the anonymous request, not a verdict on
    // the video). With a credential the account is asked and its answer is served.
    let (base_url, receiver) = mock_server(vec![
        (200, json!({"responseContext": {"visitorData": "anonymous-visitor"}})),
        (403, json!({"error": {"message": "rate limited"}})),
        (200, json!({"page": "/s/player/abc123def/"})),
        (200, json!({"script": "var s={signatureTimestamp:20802};"})),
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
        "anonymous_first": true,
        "video_id": "public-video"
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["authenticated"], true);
    let requests = received(&receiver, 5);
    assert!(requests[1].starts_with("POST /youtubei/v1/player?"));
    assert!(requests[4].starts_with("POST /youtubei/v1/player?"));
    assert!(requests[4].contains("Authorization: Bearer stored-access"));

    // A 404 is returned without asking the account.
    let (base_url, receiver) = mock_server(vec![
        (200, json!({"responseContext": {"visitorData": "anonymous-visitor"}})),
        (404, json!({"error": {"message": "not found"}})),
    ]);
    let answer = call(json!({
        "type": "player",
        "config": config(&base_url),
        "credential": {"access_token": "stored-access", "expires_at": 1_900_000_000},
        "anonymous_first": true,
        "video_id": "public-video"
    }));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "request_failed");
    assert_eq!(answer["error"]["status"], 404);
    let requests = received(&receiver, 2);
    assert_eq!(requests.len(), 2, "a 404 did not ask the account");
}

mod recommendation {
    use super::*;

    fn request(base: &str, operation: &str) -> Value {
        let mut input = json!({
            "type": operation, "config": config(base), "timeout_ms": 2000,
            "credential": {"access_token":"test-access", "page_id":"page","expires_at":4_000_000_000u64},
            "visitor_data": "test-visitor", "client_version": "7.test", "user_agent": "test-agent",
        });
        if operation == "recommendation_menu" {
            input["panel_params"] = json!("opaque-panel+/=");
        } else {
            input["feedback_token"] = json!("opaque-token+/=");
        }
        input
    }

    fn panel(items: Value) -> Value {
        json!({"content":{"engagementPanelSectionListRenderer":{"content":{
            "listViewModel":{"listItems":items}
        }}}})
    }

    fn item(title: &str, token: &str) -> Value {
        json!({"listItemViewModel":{
            "title":{"content":title},
            "rendererContext":{"commandContext":{"onTap":{"innertubeCommand":{
                "feedbackEndpoint":{
                    "feedbackToken":token,
                    "actions":[{"openClientOverlayAction":{
                        "type":"CLIENT_OVERLAY_TYPE_DISMISSAL_FOLLOW_UP",
                        "feedbackEndpoint":{"feedbackToken":"nested-channel-token"}
                    }}]
                }
            }}}}
        }})
    }

    fn check(operation: &str, status: u16, answer: Value) -> Value {
        let (base, requests) = mock_server(vec![(status, answer)]);
        let result = call(request(&base, operation));
        received(&requests, 1);
        result
    }

    #[test]
    fn menu_and_feedback_use_only_the_direct_video_command_and_account() {
        let items = json!([
            item("Don't recommend channel", "wrong"),
            item("Not interested", "opaque-token+/=")
        ]);
        let (base, requests) = mock_server(vec![
            (200, panel(items)),
            (
                200,
                json!({"feedbackResponses":[{"isProcessed":true,"feedbackToken":"do-not-echo"}]}),
            ),
        ]);
        let menu = call(request(&base, "recommendation_menu"));
        assert_eq!(
            menu,
            json!({"ok":true,"result":{"feedback_token":"opaque-token+/="}})
        );
        let mut dismiss = request(&base, "not_interested");
        dismiss["feedback_token"] = menu["result"]["feedback_token"].clone();
        assert_eq!(
            call(dismiss),
            json!({"ok":true,"result":{"processed":true}})
        );
        let requests = received(&requests, 2);
        for (wire, endpoint) in requests.iter().zip(["get_panel", "feedback"]) {
            assert!(wire.starts_with(&format!(
                "POST /youtubei/v1/{endpoint}?prettyPrint=false HTTP/1.1"
            )));
            for header in [
                "Authorization: Bearer test-access",
                "X-Goog-Pageid: page",
                "X-Goog-Visitor-Id: test-visitor",
                "X-YouTube-Client-Version: 7.test",
                "User-Agent: test-agent",
            ] {
                assert!(wire.lines().any(|line| line.eq_ignore_ascii_case(header)));
            }
            let mut body = request_body(wire);
            let ctx = body.as_object_mut().unwrap().remove("context").unwrap();
            assert_eq!(ctx["client"]["clientName"], "TVHTML5");
            assert_eq!(ctx["client"]["clientVersion"], "7.test");
            assert_eq!(ctx["client"]["userAgent"], "test-agent");
            assert_eq!(ctx["client"]["visitorData"], "test-visitor");
            if endpoint == "get_panel" {
                assert_eq!(
                    body,
                    json!({"panelId":"PAcontext_menu","params":"opaque-panel+/="})
                );
            } else {
                assert_eq!(body, json!({"feedbackTokens":["opaque-token+/="]}));
            }
        }
    }

    #[test]
    fn unrelated_nested_and_ambiguous_commands_never_produce_tokens() {
        let valid = item("Not interested", "choice");
        let mut other = valid.clone();
        other["listItemViewModel"]["rendererContext"]["commandContext"]["onTap"]["innertubeCommand"]
            ["feedbackEndpoint"]["actions"][0]["openClientOverlayAction"]["type"] = json!("OTHER");
        for items in [
            json!([]),
            json!([item("Don't recommend channel", "wrong")]),
            json!([other]),
            json!([item("Not interested", "")]),
            json!([{"nested":valid}]),
        ] {
            assert_eq!(
                check("recommendation_menu", 200, panel(items)),
                json!({"ok":true,"result":{"feedback_token":null}})
            );
        }
        for invalid in [
            json!({}),
            panel(json!([valid, item("Not interested", "other")])),
        ] {
            assert_eq!(
                check("recommendation_menu", 200, invalid)["error"]["code"],
                "invalid_response"
            );
        }
    }

    #[test]
    fn feedback_requires_an_explicit_acknowledgment_on_the_first_response() {
        for body in [
            json!({}),
            json!({"feedbackResponses":[]}),
            json!({"feedbackResponses":[{"isProcessed":"true"}]}),
        ] {
            assert_eq!(
                check("not_interested", 200, body)["error"]["code"],
                "invalid_response"
            );
        }
        let refusal = json!({"feedbackResponses":[{"isProcessed":false},{"isProcessed":true}]});
        assert_eq!(
            check("not_interested", 200, refusal)["error"]["code"],
            "request_failed"
        );
    }

    #[test]
    fn rejects_wrong_surface_missing_auth_and_invalid_values_before_sending() {
        for (operation, field) in [
            ("recommendation_menu", "panel_params"),
            ("not_interested", "feedback_token"),
        ] {
            let input = request("http://127.0.0.1:1", operation);
            assert_eq!(
                call_on(input.clone(), true)["error"]["code"],
                "invalid_input"
            );
            for credential in [json!(null), json!({"access_token":"  ","expires_at":0})] {
                let mut bad = input.clone();
                bad["credential"] = credential;
                assert_eq!(call(bad)["error"]["code"], "auth_required");
            }
            for value in [
                json!(null),
                json!(false),
                json!(""),
                json!("  "),
                json!("opaque-\nvalue"),
            ] {
                let mut bad = input.clone();
                bad[field] = value;
                assert_eq!(call(bad)["error"]["code"], "invalid_input");
            }
            let mut invalid = input;
            invalid["credential"]["expires_at"] = json!("opaque-secret");
            let result = call(invalid);
            assert_eq!(result["error"]["code"], "invalid_input");
            assert!(!result.to_string().contains("opaque-"));
        }
    }

    #[test]
    fn action_uses_the_catalog_proxy_and_accepts_a_stored_credential() {
        let (proxy, requests) = mock_server(vec![(200, panel(json!([])))]);
        let mut input = request("http://127.0.0.1:9", "recommendation_menu");
        input["config"]["proxy_url"] = json!(proxy);
        input["credential"] = call(json!({
            "type":"credential_encode", "credential":input["credential"]
        }))["result"]["encoded"]
            .clone();
        assert_eq!(call(input)["ok"], true);
        let wire = &received(&requests, 1)[0];
        assert!(wire.starts_with("POST http://127.0.0.1:9/youtubei/v1/get_panel?"));
        assert!(wire.contains("Authorization: Bearer test-access"));
    }

    #[test]
    fn never_echoes_refusals_or_account_values() {
        for operation in ["recommendation_menu", "not_interested"] {
            for status in [200, 401, 403, 429] {
                let body =
                    json!({"error":{"message":"opaque-panel+/= opaque-token+/= test-access"}});
                let result = check(operation, status, body);
                assert_eq!(result["error"]["status"], status);
                assert_eq!(
                    result["error"]["code"],
                    if status == 401 {
                        "auth_required"
                    } else {
                        "request_failed"
                    }
                );
                assert!(!result.to_string().contains("opaque-"));
                assert!(!result.to_string().contains("test-access"));
            }
        }
    }
}
