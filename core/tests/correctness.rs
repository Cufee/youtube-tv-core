use serde_json::{Value, json};
use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::net::TcpListener;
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
                | "hls_media"
                | "resolve"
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

fn format(itag: &str, content: &str, mime: &str) -> Value {
    json!({
        "itag": itag,
        "url": format!("https://stream.example.invalid/{itag}.mp4"),
        "mime_type": mime,
        "content": content,
        "bitrate": 128_000,
        "init_range": "0-599",
        "index_range": "600-899",
        "content_length": 900_000
    })
}

fn hls(formats: Value, duration: f64) -> Value {
    call(json!({
        "type": "hls_master",
        "playback": {
            "video_id": "v1",
            "duration_seconds": duration,
            "formats": formats,
            "watchtime_url": null
        }
    }))
}

#[test]
fn hls_chooses_the_default_audio_and_skips_broken_ranges() {
    let mut german = format("141", "audio_only", "audio/mp4");
    german["audio_track"] = json!({"id": "de.4", "language_code": "de", "label": "German",
        "is_default": false, "is_original": false, "is_dubbed": true});
    let mut english = format("140", "audio_only", "audio/mp4");
    english["audio_track"] = json!({"id": "en.4", "language_code": "en", "label": "English",
        "is_default": true, "is_original": true, "is_dubbed": false});
    let mut broken = format("139", "audio_only", "audio/mp4");
    broken["init_range"] = json!("1@0");
    let mut video = format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"");
    video["width"] = json!(1920);
    video["height"] = json!(1080);
    let mut duplicate = format("137", "video_only", "video/mp4; codecs=\"avc1.4D401F\"");
    duplicate["width"] = json!(1280);
    duplicate["height"] = json!(720);
    let mut sparse = format("136", "video_only", "video/mp4");
    sparse["width"] = Value::Null;
    sparse["height"] = Value::Null;
    sparse["codecs"] = Value::Null;

    let master = hls(
        json!([german, english, broken, video, duplicate, sparse]),
        60.0,
    );
    assert_eq!(master["ok"], true, "{master}");
    let master_text = master["result"]["master"].as_str().unwrap();
    let media = master["result"]["media"].as_array().unwrap();
    let english_rendition = master_text
        .lines()
        .find(|line| line.starts_with("#EXT-X-MEDIA") && line.contains("NAME=\"English\""))
        .expect("English is an audio rendition");
    assert!(
        english_rendition.contains("DEFAULT=YES"),
        "{english_rendition}"
    );
    let german_rendition = master_text
        .lines()
        .find(|line| line.starts_with("#EXT-X-MEDIA") && line.contains("NAME=\"German\""))
        .expect("German is an audio rendition");
    assert!(
        german_rendition.contains("DEFAULT=NO"),
        "{german_rendition}"
    );
    assert!(
        german_rendition.contains("LANGUAGE=\"de\""),
        "{german_rendition}"
    );
    let english_name = english_rendition
        .split("URI=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let english_media = media
        .iter()
        .find(|item| item["name"] == english_name)
        .unwrap();
    assert!(
        english_media["content"]
            .as_str()
            .unwrap()
            .contains("140.mp4"),
        "default English audio chosen: {}",
        english_media["content"]
    );
    // Both audio tracks are offered.
    let audio_renditions = master_text
        .lines()
        .filter(|line| line.starts_with("#EXT-X-MEDIA"))
        .count();
    assert_eq!(audio_renditions, 2, "{master_text}");
    let names = media
        .iter()
        .map(|item| item["name"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    let unique = names.iter().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(unique.len(), names.len(), "{names:?}");
    // A missing optional attribute is omitted rather than written as 0 or empty.
    assert!(
        master_text.contains("RESOLUTION=1920x1080"),
        "{master_text}"
    );
    let sparse_line = master_text
        .lines()
        .find(|line| {
            line.contains("BANDWIDTH")
                && !line.contains("RESOLUTION=1920x1080")
                && !line.contains("RESOLUTION=1280x720")
        })
        .unwrap();
    assert!(!sparse_line.contains("RESOLUTION="), "{sparse_line}");
    assert!(!sparse_line.contains("CODECS=\"\""), "{sparse_line}");
}

#[test]
fn hls_rejects_a_missing_or_nonpositive_duration() {
    let audio = format("140", "audio_only", "audio/mp4");
    let mut video = format("137", "video_only", "video/mp4");
    video["width"] = json!(1920);
    video["height"] = json!(1080);
    assert_eq!(hls(json!([audio.clone(), video.clone()]), 0.0)["ok"], false);
    assert_eq!(hls(json!([audio, video]), f64::NAN)["ok"], false);
}

#[test]
fn a_started_stream_with_an_end_is_not_upcoming() {
    // Live content, not live now, no end time, but its start is already in the past.
    let answer = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "v1", "lengthSeconds": "3600", "isLiveContent": true},
        "microformat": {"playerMicroformatRenderer": {"liveBroadcastDetails": {
            "isLiveNow": false,
            "startTimestamp": "2025-01-01T00:00:00+00:00"
        }}}
    }}));
    assert_eq!(answer["result"]["is_upcoming"], false, "{answer}");
    assert_eq!(answer["result"]["is_live_content"], true);
    // A future broadcast with no end time is upcoming.
    let answer = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "LIVE_STREAM_OFFLINE"},
        "videoDetails": {"videoId": "v1", "lengthSeconds": "0", "isLiveContent": true},
        "microformat": {"playerMicroformatRenderer": {"liveBroadcastDetails": {
            "isLiveNow": false, "startTimestamp": "2099-01-01T00:00:00+00:00"
        }}}
    }}));
    assert_eq!(answer["result"]["is_upcoming"], true, "{answer}");
}

#[test]
fn a_zero_duration_candidate_does_not_block_a_valid_one() {
    let answer = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "v1", "lengthSeconds": "0"},
        "microformat": {"playerMicroformatRenderer": {"lengthSeconds": "60"}}
    }}));
    assert_eq!(answer["result"]["duration_seconds"], 60.0);
}

#[test]
fn identity_mismatches_are_not_reported_as_the_requested_video() {
    // The answer names another video.
    let answer = call(
        json!({"type": "parse_player", "video_id": "abcdefghijk", "json": {
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {"videoId": "zzzzzzzzzzz", "lengthSeconds": "60"}
        }}),
    );
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "invalid_response");
    // An answer that is not an object is not a player answer.
    let answer = call(json!({"type": "parse_player", "video_id": "abcdefghijk", "json": []}));
    assert_eq!(answer["ok"], false);
    // An OK answer with no id and a fallback is accepted as that video.
    let answer = call(
        json!({"type": "parse_player", "video_id": "abcdefghijk", "json": {
            "playabilityStatus": {"status": "OK"}, "videoDetails": {"lengthSeconds": "60"}
        }}),
    );
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["video_id"], "abcdefghijk");
}

#[test]
fn a_channel_only_tile_is_not_a_video_card() {
    let answer = call(json!({"type": "parse_cards", "json": {"contents": [
        {"tileRenderer": {
            "contentId": "UCabcdefghijklmnopqrstuv",
            "onSelectCommand": {"browseEndpoint": {"browseId": "UCabcdefghijklmnopqrstuv"}},
            "metadata": {"tileMetadataRenderer": {"title": {"simpleText": "A Channel"}}}
        }},
        {"tileRenderer": {
            "contentId": "abcdefghijk",
            "onSelectCommand": {"watchEndpoint": {"videoId": "abcdefghijk"}},
            "metadata": {"tileMetadataRenderer": {"title": {"simpleText": "A Video"}}}
        }}
    ]}}));
    assert_eq!(answer["ok"], true);
    let cards = answer["result"].as_array().unwrap();
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["id"], "abcdefghijk");
}

#[test]
fn tv_movie_destinations_identify_ordinary_and_featured_tiles() {
    let tile = |id: &str, command: Value| {
        json!({"tileRenderer": {
            "contentType": "TILE_CONTENT_TYPE_VIDEO", "contentId": id,
            "onSelectCommand": command
        }})
    };
    let movie = json!({"browseEndpoint": {"browseId": "MVmovie000001"}});
    let mut featured = tile(
        "movie000002",
        json!({"commandExecutorCommand": {"commands": [
            {"feedbackEndpoint": {}}, {"browseEndpoint": {"browseId": "MVmovie000002"}}
        ]}}),
    );
    featured["tileRenderer"]["metadata"] = json!({"tileMetadataRenderer": {"lines": [
        {"lineRenderer": {"items": [
            {"lineItemRenderer": {"badge": {"metadataBadgeRenderer": {
                "style": "BADGE_STYLE_TYPE_YPC", "label": "Free with ads"
            }}}}
        ]}}
    ]}});
    let mut review = tile(
        "review00001",
        json!({"watchEndpoint": {"videoId": "review00001"}}),
    );
    review["tileRenderer"]["metadata"] = featured["tileRenderer"]["metadata"].clone();
    review["tileRenderer"]["menu"] = json!({"browseEndpoint": {"browseId": "MVreview00001"}});
    let mut episode = tile("movie000001", movie.clone());
    episode["tileRenderer"]["contentType"] = json!("TILE_CONTENT_TYPE_EPISODE");
    let mut live = tile("movie000001", movie.clone());
    live["tileRenderer"]["header"] = json!({"tileHeaderRenderer": {"thumbnailOverlays": [
        {"thumbnailOverlayTimeStatusRenderer": {"style": "LIVE"}}
    ]}});
    let answer = call(json!({"type": "parse_cards", "json": {"contents": [
        tile("movie000001", movie.clone()), featured, review, episode,
        tile("other000001", movie),
        tile("short", json!({"browseEndpoint": {"browseId": "MVshort"}})),
        tile("movie000003", json!({"browseEndpoint": {"browseId": "VLmovie000003"}})),
        live
    ]}}));
    let cards = answer["result"].as_array().unwrap();
    assert_eq!(cards.len(), 8);
    for card in &cards[..2] {
        assert_eq!(card["content_type"], "TILE_CONTENT_TYPE_VIDEO");
        assert_eq!(
            card["content_kind"],
            json!({"kind":"movie","source":"movie_endpoint"})
        );
    }
    assert_eq!(cards[1]["badge_labels"], json!(["Free with ads"]));
    assert_eq!(cards[7]["content_kind"]["kind"], "stream");
    for card in &cards[2..] {
        assert_ne!(card["content_kind"]["kind"], "movie", "{card}");
    }
}

#[test]
fn catalog_offers_and_membership_are_independent_of_video_kind() {
    let badge = |style: &str, label: &str| json!({"metadataBadgeRenderer": {"style": style, "label": label}});
    let tile = |id: &str, badge: Value| {
        json!({"tileRenderer": {
            "contentId": id, "contentType": "TILE_CONTENT_TYPE_VIDEO",
            "onSelectCommand": {"watchEndpoint": {"videoId": id}},
            "metadata": {"tileMetadataRenderer": {"lines": [{"lineRenderer": {"items": [
                {"lineItemRenderer": {"badge": badge}}
            ]}}]}}
        }})
    };
    let lockup = |id: &str, style: &str| {
        json!({"lockupViewModel": {"contentId": id, "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "metadata": {"lockupMetadataViewModel": {"metadata": {"contentMetadataViewModel": {
                "metadataRows": [{"badges": [{"badgeViewModel": {"badgeStyle": style}}]}]
            }}}}
        }})
    };
    let mut episode = tile("episode0001", badge("BADGE_STYLE_TYPE_YPC", "Try now"));
    episode["tileRenderer"]["contentType"] = json!("TILE_CONTENT_TYPE_EPISODE");
    let mut header = tile("episode0002", Value::Null);
    header["tileRenderer"]["header"] = json!({"tileHeaderRenderer": {"thumbnailOverlays": [
        {"tileMetadataRenderer": {"lines": [{"lineRenderer": {"items": [
            {"lineItemRenderer": {"badge": badge("BADGE_STYLE_TYPE_YPC", "Subscribe")}}
        ]}}]}}
    ]}});
    let mut flow = tile("episode0003", Value::Null);
    flow["tileRenderer"]["onSelectCommand"] = json!({"commandExecutorCommand": {"commands": [
        {"logFlowLoggingEventCommand": {"flowEventMetadata": {"ypcCujContext": {}}}},
        {"getFlowCommand": {}}
    ]}});
    let mut member = tile(
        "exclusive01",
        badge("BADGE_STYLE_TYPE_MEMBERS_ONLY", "Mitglieder"),
    );
    member["tileRenderer"]["isPlayable"] = json!(true);
    let mut review = tile(
        "ordinary001",
        badge("BADGE_STYLE_TYPE_SIMPLE", "Includes paid promotion"),
    );
    review["tileRenderer"]["menu"] = episode["tileRenderer"]["metadata"].clone();
    review["tileRenderer"]["metadata"]["tileMetadataRenderer"]["title"] =
        json!({"simpleText":"Members only: buy or rent?"});
    let answer = call(json!({"type":"parse_cards", "json":{"contents":[
        episode, header, flow,
        {"videoRenderer": {"videoId":"paid0000001", "badges":[badge("BADGE_STYLE_TYPE_SIMPLE", "Buy or rent")]}},
        lockup("series00001", "BADGE_YPC"),
        member, lockup("exclusive02", "BADGE_MEMBERS_ONLY"),
        {"videoRenderer": {"videoId":"exclusive03", "isPlayable":false,
            "badges":[badge("BADGE_STYLE_TYPE_MEMBERS_ONLY", "Members only")]}},
        review, lockup("ordinary002", "BADGE_MEDIA"),
        {"videoRenderer":{"videoId":"ordinary003","title":{"simpleText":"Free with ads"},"isPlayable":true}},
        {"tileRenderer":{"contentId":"ordinary004","contentType":"TILE_CONTENT_TYPE_EPISODE"}}
    ]}}));
    let cards = answer["result"].as_array().unwrap();
    assert_eq!(cards.len(), 12);
    assert_ne!(cards[0]["content_kind"]["kind"], "movie");
    for card in &cards[..5] {
        assert_eq!(card["access"], "offer", "{card}");
    }
    for card in &cards[5..8] {
        assert_eq!(card["access"], "members_only", "{card}");
    }
    assert_eq!(cards[5]["is_playable"], true);
    assert!(cards[6]["is_playable"].is_null());
    assert_eq!(cards[7]["is_playable"], false);
    for card in &cards[8..] {
        assert!(card.get("access").is_none(), "{card}");
    }
}

#[test]
fn offers_take_precedence_over_membership_in_any_badge_order() {
    let member = json!({"metadataBadgeRenderer": {"style": "BADGE_STYLE_TYPE_MEMBERS_ONLY"}});
    let offer = json!({"metadataBadgeRenderer": {"style": "BADGE_STYLE_TYPE_YPC"}});
    let answer = call(json!({"type":"parse_cards", "json":{"contents":[
        {"videoRenderer":{"videoId":"overlap0001","badges":[member, offer]}},
        {"videoRenderer":{"videoId":"overlap0002","badges":[offer, member]}},
        {"videoRenderer":{"videoId":"overlap0003","isMembersOnly":true,"badges":[offer]}}
    ]}}));
    let cards = answer["result"].as_array().unwrap();
    assert_eq!(cards.len(), 3);
    for card in cards {
        assert_eq!(card["access"], "offer");
    }
}

#[test]
fn an_empty_watch_page_does_not_erase_a_known_kind() {
    let player = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "v1", "lengthSeconds": "60"},
        "microformat": {"playerMicroformatRenderer": {"category": "Science & Technology"}}
    });
    let html = "<html><script>var ytInitialData = {};</script></html>";
    let answer =
        call(json!({"type": "parse_video", "json": player, "html": html, "video_id": "v1"}));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(
        answer["result"]["content_kind"]["kind"], "video",
        "{answer}"
    );
}

#[test]
fn sign_in_states_keep_stable_codes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let responses = [
            (200, json!({"error": "authorization_pending"})),
            (428, json!({"error": "slow_down"})),
            (400, json!({"error": "invalid_grant"})),
        ];
        for (status, body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            let mut bytes = [0; 4096];
            let _ = stream.read(&mut bytes);
            let body = body.to_string();
            let text = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(text.as_bytes()).unwrap();
            stream.flush().unwrap();
            // Let the client read the answer before the connection closes.
            thread::sleep(std::time::Duration::from_millis(30));
        }
    });
    let config = json!({"auth_base_url": format!("http://{address}"), "site_base_url": format!("http://{address}")});
    let pending = call(json!({"type": "exchange", "config": config, "device_code": "code"}));
    assert_eq!(
        pending["error"]["code"], "authorization_pending",
        "{pending}"
    );
    let slow = call(json!({"type": "exchange", "config": config, "device_code": "code"}));
    assert_eq!(slow["error"]["code"], "slow_down", "{slow}");
    let refused = call(json!({
        "type": "credential_renew", "config": config,
        "credential": {"access_token": "a", "refresh_token": "r", "expires_at": 1}
    }));
    assert_eq!(refused["error"]["code"], "auth_required", "{refused}");
    assert_eq!(refused["error"]["status"], 400);
}

#[test]
fn a_player_embedded_in_the_watch_page_keeps_its_chapters_without_initial_data() {
    let player = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "v1", "lengthSeconds": "60",
            "shortDescription": "0:00 Intro\n0:20 Middle\n0:40 End"},
        "microformat": {"playerMicroformatRenderer": {"publishDate": "2025-01-01T00:00:00Z"}},
        "storyboards": {"playerStoryboardSpecRenderer": {"spec": "https://i.ytimg.com/sb/v1/storyboard3_L$L/$N.jpg?sqp=x|48#27#100#10#10#0#default#sig|80#45#10#10#10#1000#sig"}}
    });
    let html = format!("<html><script>var ytInitialPlayerResponse = {player};</script></html>");
    let answer =
        call(json!({"type": "parse_video", "json": player, "html": html, "video_id": "v1"}));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(
        answer["result"]["chapters"].as_array().unwrap().len(),
        3,
        "{answer}"
    );
    assert!(answer["result"]["storyboard"].is_object(), "{answer}");
}

#[test]
fn embedded_json_reads_the_value_before_trailing_script_text() {
    let html = r#"<html><script>var ytInitialData = {"a": {"b": 1}};</script></html>"#;
    let value = youtube_tv_core::metadata::embedded_json(html, "ytInitialData").unwrap();
    assert_eq!(value["a"]["b"], 1);
}

#[test]
fn a_lockup_channel_part_wins_over_view_text_and_bad_durations_are_rejected() {
    // "Tech Reviews" opens a channel; it is the channel, not a view count.
    let card = call(json!({"type": "parse_cards", "json": {"contents": [
        {"lockupViewModel": {
            "contentId": "abcdefghijk",
            "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {
                "watchEndpoint": {"videoId": "abcdefghijk"}}}}},
            "contentImage": {"thumbnailViewModel": {"image": {"sources": [
                {"url": "https://i.ytimg.com/vi/abcdefghijk/hq.jpg", "width": 320, "height": 180}]},
                "overlays": [{"thumbnailOverlayBadgeViewModel": {"thumbnailBadges": [
                    {"thumbnailBadgeViewModel": {"text": "1:99"}}]}}]}},
            "metadata": {"lockupMetadataViewModel": {"title": {"content": "A video"},
                "metadata": {"contentMetadataViewModel": {"metadataRows": [{"metadataParts": [
                    {"text": {"content": "Tech Reviews"},
                     "accessibilityLabel": "Tech Reviews",
                     "browseEndpoint": {"browseId": "UCabcdefghijklmnopqrstuv"}},
                    {"text": {"content": "1M views"}},
                    {"text": {"content": "2 days ago"}}
                ]}]}}}}
        }}
    ]}}));
    assert_eq!(card["ok"], true, "{card}");
    let card = &card["result"][0];
    assert_eq!(card["channel_title"], "Tech Reviews", "{card}");
    assert_eq!(card["view_count_label"], "1M views", "{card}");
    assert_eq!(card["published_label"], "2 days ago", "{card}");
    // `1:99` is not a duration.
    assert_eq!(card["duration_seconds"], Value::Null, "{card}");
}

#[test]
fn video_with_a_rejected_credential_answers_anonymously() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let responses: Vec<(u16, Value)> = vec![
            // The core fetches the TV page and script for the timestamp it sends.
            (200, json!({"page": "/s/player/abc123def/"})),
            (200, json!({"script": "var s={signatureTimestamp:20802};"})),
            // The authenticated player rejects the credential.
            (401, json!({"error": {"message": "expired"}})),
            // The anonymous visitor and player succeed.
            (
                200,
                json!({"responseContext": {"visitorData": "anon-visitor"}}),
            ),
            (
                200,
                json!({"playabilityStatus": {"status": "OK"},
                "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60", "title": "A video"},
                "microformat": {"playerMicroformatRenderer": {"category": "Science & Technology",
                    "publishDate": "2025-01-01T00:00:00Z"}}}),
            ),
        ];
        for (status, body) in responses {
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
            let body = body.to_string();
            let text = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(text.as_bytes()).unwrap();
            stream.flush().unwrap();
            thread::sleep(std::time::Duration::from_millis(30));
        }
    });
    let base_url = format!("http://{address}");
    let answer = call(json!({
        "type": "video",
        "config": {"auth_base_url": base_url, "site_base_url": base_url},
        "credential": {"access_token": "expired", "expires_at": 1_700_000_000},
        "video_id": "abcdefghijk",
        "parts": ["details"]
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["title"], "A video");
    assert_eq!(answer["result"]["authenticated"], false);
}

fn router(responses: Vec<(u16, &'static str, String)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for (status, content_type, body) in responses {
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
            let text = format!(
                "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(text.as_bytes()).unwrap();
            stream.flush().unwrap();
            thread::sleep(std::time::Duration::from_millis(30));
        }
    });
    format!("http://{address}")
}

#[test]
fn a_browse_answer_with_an_error_object_is_a_refusal_not_an_empty_catalog() {
    let base_url = router(vec![(
        200,
        "application/json",
        json!({"error": {"code": 400, "message": "Precondition check failed."}}).to_string(),
    )]);
    let answer = call(json!({
        "type": "browse",
        "config": {"auth_base_url": base_url, "site_base_url": base_url},
        "body": {"browseId": "UCabcdefghijklmnopqrstuv"}
    }));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "request_failed", "{answer}");
    assert_eq!(answer["error"]["status"], 200);
    assert!(
        answer["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Precondition")
    );
}

#[test]
fn a_channel_browse_refusal_is_kept_when_the_page_fallback_also_fails() {
    let base_url = router(vec![
        (
            429,
            "application/json",
            json!({"error": {"message": "Rate limited"}}).to_string(),
        ),
        (503, "text/html", "busy".to_string()),
    ]);
    let answer = call(json!({
        "type": "channel",
        "config": {"auth_base_url": base_url, "site_base_url": base_url},
        "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw"
    }));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["status"], 429, "{answer}");
}

#[test]
fn a_channel_browse_transport_failure_does_not_try_the_page() {
    // Nothing listens on the address; the browse fails at transport and the call errors
    // without a second request that would wait on the same dead host.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let base_url = format!("http://{address}");
    let started = std::time::Instant::now();
    let answer = call(json!({
        "type": "channel",
        "config": {"auth_base_url": base_url, "site_base_url": base_url},
        "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw"
    }));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "network", "{answer}");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[test]
fn parse_cards_rejects_a_non_object_answer() {
    for json in [json!(null), json!([]), json!("text")] {
        let answer = call(json!({"type": "parse_cards", "json": json}));
        assert_eq!(answer["ok"], false, "{answer}");
        assert_eq!(answer["error"]["code"], "invalid_input", "{answer}");
    }
}

#[test]
fn parts_default_is_every_part() {
    let parts = youtube_tv_core::metadata::Parts::default();
    assert!(parts.details && parts.chapters && parts.storyboard && parts.all);
}

#[test]
fn a_web_video_renderer_keeps_its_resume_and_badges() {
    let answer = call(json!({"type": "parse_cards", "json": {"contents": [
        {"videoRenderer": {"videoId": "abcdefghijk", "title": {"runs": [{"text": "A video"}]},
            "thumbnail": {"thumbnails": []},
            "thumbnailOverlays": [
                {"thumbnailOverlayResumePlaybackRenderer": {"percentDurationWatched": 42}},
                {"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "10:00"}, "style": "DEFAULT"}}
            ],
            "badges": [{"metadataBadgeRenderer": {"label": "4K"}}]}}
    ]}}));
    assert_eq!(answer["ok"], true, "{answer}");
    let card = &answer["result"][0];
    assert_eq!(card["resume_percent"], 42, "{card}");
    assert_eq!(card["badge_labels"], json!(["4K"]), "{card}");
    assert_eq!(card["duration_seconds"], 600.0, "{card}");
}

#[test]
fn debug_output_keeps_credentials_and_secrets_out() {
    let credential = youtube_tv_core::Credential {
        access_token: "secret-access-token".into(),
        refresh_token: Some("secret-refresh-token".into()),
        expires_at: 1_800_000_000,
        page_id: Some("page-1".into()),
    };
    let text = format!("{credential:?}");
    assert!(!text.contains("secret-access-token"), "{text}");
    assert!(!text.contains("secret-refresh-token"), "{text}");
    assert!(text.contains("1800000000"), "{text}");
    let config = youtube_tv_core::auth::Config {
        proxy_url: Some("http://user:pw123@proxy.example:8080".into()),
        ..Default::default()
    };
    let text = format!("{config:?}");
    assert!(!text.contains("pw123"), "{text}");
    assert!(
        !text.contains(&youtube_tv_core::OAUTH_CLIENT_SECRET),
        "{text}"
    );
    assert!(text.contains("proxy_url"), "{text}");
}

#[test]
fn a_proxy_connect_refusal_keeps_its_http_status() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    for status in [403_u16, 429, 502] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0; 4096];
            let _ = stream.read(&mut buffer);
            let text =
                format!("HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(text.as_bytes());
            let _ = stream.flush();
            thread::sleep(std::time::Duration::from_millis(30));
        });
        let answer = call(json!({
            "type": "channel",
            "channel_id": "UCuAXFkgsw1L7xaCfnd5JJOw",
            "config": {
                "auth_base_url": "https://example.invalid",
                "proxy_url": format!("http://{address}")
            },
            "timeout_ms": 3000
        }));
        assert_eq!(answer["ok"], false, "{status}: {answer}");
        assert_eq!(
            answer["error"]["code"], "request_failed",
            "{status}: {answer}"
        );
        assert_eq!(answer["error"]["status"], status, "{status}: {answer}");
    }
}

#[test]
fn hls_gives_duplicate_audio_tracks_unique_names_and_one_autoselect() {
    let mut english = format("140", "audio_only", "audio/mp4");
    english["audio_track"] = json!({"id": "en.4", "language_code": "en", "label": "English",
        "is_default": true, "is_original": true, "is_dubbed": false});
    let mut english_dub = format("140", "audio_only", "audio/mp4");
    english_dub["audio_track"] = json!({"id": "en.5", "language_code": "en", "label": "English",
        "is_default": false, "is_original": false, "is_dubbed": true});
    let mut video = format("137", "video_only", "video/mp4");
    video["width"] = json!(1920);
    video["height"] = json!(1080);
    let master = hls(json!([english, english_dub, video]), 60.0);
    assert_eq!(master["ok"], true, "{master}");
    let text = master["result"]["master"].as_str().unwrap();
    let names = text
        .lines()
        .filter(|line| line.starts_with("#EXT-X-MEDIA"))
        .map(|line| {
            line.split("NAME=\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
                .to_string()
        })
        .collect::<Vec<_>>();
    assert_eq!(names.len(), 2, "{text}");
    assert_ne!(names[0], names[1], "{names:?}");
    assert_eq!(text.matches("AUTOSELECT=YES").count(), 1, "{text}");
    assert_eq!(text.matches("DEFAULT=YES").count(), 1, "{text}");
    // Each media entry keeps the source format's index and a distinct URI.
    let media = master["result"]["media"].as_array().unwrap();
    let audio_media = media
        .iter()
        .filter(|m| m["kind"] == "audio")
        .collect::<Vec<_>>();
    assert_eq!(audio_media.len(), 2);
    assert_ne!(audio_media[0]["name"], audio_media[1]["name"]);
    assert_ne!(
        audio_media[0]["format_index"],
        audio_media[1]["format_index"]
    );
    assert_eq!(audio_media[0]["format_index"], 0);
    assert_eq!(audio_media[1]["format_index"], 1);
}

#[test]
fn hls_pairs_the_tallest_height_with_its_own_frame_rate() {
    let audio = format("140", "audio_only", "audio/mp4");
    let mut tall = format("137", "video_only", "video/mp4");
    tall["width"] = json!(1920);
    tall["height"] = json!(1080);
    tall["fps"] = json!(30.0);
    let mut fast = format("136", "video_only", "video/mp4");
    fast["width"] = json!(1280);
    fast["height"] = json!(720);
    fast["fps"] = json!(60.0);
    let master = hls(json!([audio, tall, fast]), 60.0);
    assert_eq!(master["ok"], true, "{master}");
    assert_eq!(master["result"]["max_height"], 1080);
    assert_eq!(master["result"]["max_fps"], 30.0);
    let renditions = master["result"]["renditions"].as_array().unwrap();
    assert_eq!(renditions.len(), 2);
}

#[test]
fn hls_options_filter_codecs_and_pick_the_preferred_language() {
    let mut english = format("140", "audio_only", "audio/mp4");
    english["codecs"] = json!("mp4a.40.2");
    english["audio_track"] = json!({"id": "en.4", "language_code": "en", "label": "English",
        "is_default": true, "is_original": true, "is_dubbed": false});
    let mut german = format("141", "audio_only", "audio/mp4");
    german["codecs"] = json!("mp4a.40.2");
    german["audio_track"] = json!({"id": "de.4", "language_code": "de", "label": "German",
        "is_default": false, "is_original": true, "is_dubbed": false});
    let mut avc = format("137", "video_only", "video/mp4");
    avc["width"] = json!(1920);
    avc["height"] = json!(1080);
    avc["codecs"] = json!("avc1.640028");
    let mut vp9 = format("248", "video_only", "video/webm");
    vp9["width"] = json!(1920);
    vp9["height"] = json!(1080);
    vp9["codecs"] = json!("vp9");
    let playback = json!({"video_id": "v1", "duration_seconds": 60.0, "watchtime_url": null,
        "formats": [english, german, avc, vp9]});
    let answer = call(json!({"type": "hls_master", "playback": playback,
        "options": {"codecs": ["avc1", "mp4a"], "preferred_languages": ["de"]}}));
    assert_eq!(answer["ok"], true, "{answer}");
    let text = answer["result"]["master"].as_str().unwrap();
    let german_line = text
        .lines()
        .find(|line| line.contains("NAME=\"German\""))
        .unwrap();
    assert!(german_line.contains("DEFAULT=YES"), "{german_line}");
    assert!(!text.contains("video-248"), "{text}");
    assert!(text.contains("video-137"), "{text}");
}

#[test]
fn hls_media_expands_sidx_fragments_and_keeps_a_whole_segment_when_it_cannot() {
    // A loopback server answers the indexRange with a one-reference sidx box, and refuses
    // the other stream's index.
    let sidx = {
        let mut body = vec![0u8, 0, 0, 0];
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&1000u32.to_be_bytes());
        body.extend_from_slice(&0u32.to_be_bytes());
        body.extend_from_slice(&0u32.to_be_bytes());
        body.extend_from_slice(&0u16.to_be_bytes());
        body.extend_from_slice(&2u16.to_be_bytes());
        for (size, duration) in [(500u32, 2000u32), (600, 3000)] {
            body.extend_from_slice(&size.to_be_bytes());
            body.extend_from_slice(&duration.to_be_bytes());
            body.extend_from_slice(&0u32.to_be_bytes());
        }
        let size = (body.len() + 8) as u32;
        let mut out = size.to_be_bytes().to_vec();
        out.extend_from_slice(b"sidx");
        out.extend_from_slice(&body);
        out
    };
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let box_len = sidx.len();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut bytes = [0u8; 4096];
            let count = stream.read(&mut bytes).unwrap();
            let request = String::from_utf8_lossy(&bytes[..count]).to_string();
            let (status, body, range) = if request.starts_with("GET /v137") {
                (
                    206u16,
                    sidx.clone(),
                    Some(format!("bytes 700-{}/50000000", 700 + sidx.len() - 1)),
                )
            } else {
                (403u16, Vec::new(), None)
            };
            let range = range
                .map(|value| format!("Content-Range: {value}\r\n"))
                .unwrap_or_default();
            let head = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n{range}Connection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
        }
    });
    let base = format!("http://{address}");
    let playback = json!({
        "video_id": "v1", "duration_seconds": 5.0, "watchtime_url": null,
        "formats": [
            {"itag": "137", "content": "video_only", "mime_type": "video/mp4", "url": format!("{base}/v137"),
             "width": 1920, "height": 1080, "bitrate": 5000000,
             "init_range": "0-699", "index_range": "700-755", "content_length": 50000000},
            {"itag": "140", "content": "audio_only", "mime_type": "audio/mp4", "url": format!("{base}/a140"),
             "bitrate": 128000, "init_range": "0-599", "index_range": "600-900", "content_length": 5000000}
        ]
    });
    let answer = call(json!({"type": "hls_media", "playback": playback}));
    assert_eq!(answer["ok"], true, "{answer}");
    let media = answer["result"]["media"].as_array().unwrap();
    let video = media.iter().find(|m| m["kind"] == "video").unwrap();
    let text = video["content"].as_str().unwrap();
    assert_eq!(text.matches("#EXT-X-BYTERANGE").count(), 2, "{text}");
    assert!(text.contains("#EXTINF:2.000,"), "{text}");
    assert!(text.contains("#EXTINF:3.000,"), "{text}");
    // The first fragment starts right after the sidx box (700 + box length).
    let box_end = 700 + box_len;
    assert!(
        text.contains(&format!("#EXT-X-BYTERANGE:500@{box_end}")),
        "{text}"
    );
    // The refused audio stream keeps the single whole-stream segment.
    let audio = media.iter().find(|m| m["kind"] == "audio").unwrap();
    let audio_text = audio["content"].as_str().unwrap();
    assert_eq!(
        audio_text.matches("#EXT-X-BYTERANGE").count(),
        1,
        "{audio_text}"
    );
}

#[test]
fn video_does_not_retry_the_player_for_media_when_the_answer_has_details() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(0_usize));
    let counter = seen.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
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
            let request = String::from_utf8_lossy(&bytes).to_string();
            let body = if request.contains("/visitor_id") {
                json!({"responseContext": {"visitorData": "anon-visitor"}})
            } else if request.contains("/player") {
                // OK with video details but no streams: `player` would retry this; `video`
                // only needs the details.
                json!({"playabilityStatus": {"status": "OK"},
                    "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60", "title": "A video"},
                    "microformat": {"playerMicroformatRenderer": {"category": "Science & Technology",
                        "publishDate": "2025-01-01T00:00:00Z"}}})
            } else {
                *counter.lock().unwrap() += 1;
                continue;
            };
            *counter.lock().unwrap() += 1;
            let body = body.to_string();
            let text = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(text.as_bytes()).unwrap();
            stream.flush().unwrap();
            thread::sleep(std::time::Duration::from_millis(30));
        }
    });
    let base_url = format!("http://{address}");
    let answer = call(json!({
        "type": "video",
        "config": {"auth_base_url": base_url, "site_base_url": base_url},
        "video_id": "abcdefghijk",
        "parts": ["player"]
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(answer["result"]["title"], "A video");
    // One visitor request and one player request, no challenge retries for media.
    assert_eq!(*seen.lock().unwrap(), 2, "requests made");
}

#[test]
fn video_reports_a_failed_optional_enrichment_as_a_warning() {
    // The player answer has no microformat date or kind; the watch page has the date but no
    // chapters; the WEB microformat fallback is refused (429). The video still answers, with
    // the date from the page and a warning naming the failed source and its code.
    let watch_html = r#"<html><script>var ytInitialPlayerResponse = {"videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60"}};</script><script>var ytInitialData = {"playerOverlays": {"playerOverlayRenderer": {"videoPrimaryInfoRenderer": {"dateText": {"simpleText": "Jan 27, 2026"}}}}};</script></html>"#.to_string();
    let base_url = router(vec![
        (
            200,
            "application/json",
            json!({"responseContext": {"visitorData": "anon-visitor"}}).to_string(),
        ),
        (
            200,
            "application/json",
            json!({"playabilityStatus": {"status": "OK"},
            "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60", "title": "A video"}})
            .to_string(),
        ),
        (200, "text/html", watch_html.clone()),
        // The chapter retry fetches the page again; the page has no chapters.
        (200, "text/html", watch_html),
        (
            429,
            "application/json",
            json!({"error": {"message": "Rate limited"}}).to_string(),
        ),
    ]);
    let answer = call(json!({
        "type": "video",
        "config": {"auth_base_url": base_url, "site_base_url": base_url},
        "video_id": "abcdefghijk"
    }));
    assert_eq!(answer["ok"], true, "{answer}");
    let video = &answer["result"];
    assert_eq!(video["title"], "A video", "{video}");
    let warnings = video["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(
        warnings[0], "web_microformat: request_failed",
        "{warnings:?}"
    );
}

#[test]
fn a_complete_video_answer_has_no_warnings() {
    let answer = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "v1", "lengthSeconds": "60", "title": "A video"},
        "microformat": {"playerMicroformatRenderer": {"category": "Science & Technology",
            "publishDate": "2025-01-01T00:00:00Z"}}
    }}));
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(answer["result"].get("warnings").is_none(), "{answer}");
}

#[test]
fn a_200_with_an_error_object_and_no_message_is_a_refusal() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().take(4) {
            let Ok(mut stream) = stream else { break };
            let mut buffer = [0u8; 8192];
            let _ = stream.read(&mut buffer);
            let body = json!({"error": {"code": 403, "status": "PERMISSION_DENIED"}}).to_string();
            let text = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(text.as_bytes());
            let _ = stream.flush();
        }
    });
    let base_url = format!("http://{address}");
    let answer = call(json!({"type": "browse", "config": {"auth_base_url": base_url, "site_base_url": base_url}, "body": {"browseId": "UCjq9ElqnV7Df6NLb4oDHKqQ"}}));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "request_failed", "{answer}");
    assert!(answer["error"]["message"].as_str().unwrap().contains("PERMISSION_DENIED") || answer["error"]["message"].as_str().unwrap().contains("error object"), "{answer}");
}

#[test]
fn anonymous_metadata_401_is_a_refusal_not_auth_required() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming().take(4) {
            let Ok(mut stream) = stream else { break };
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let text = "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(text.as_bytes());
            let _ = stream.flush();
        }
    });
    let base_url = format!("http://{address}");
    let answer = call(json!({"type": "uploads", "config": {"auth_base_url": base_url, "site_base_url": base_url}, "channel_id": "UCjq9ElqnV7Df6NLb4oDHKqQ"}));
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "request_failed", "{answer}");
    assert_eq!(answer["error"]["status"], 401, "{answer}");
}

#[test]
fn a_shorts_entity_id_keeps_the_video_id_and_a_bare_channel_id_is_not_a_video_card() {
    let answer = json!({"contents": [
        {"shortsLockupViewModel": {"entityId": "shorts-shelf-item-abc-de_fg12", "accessibilityText": "A Short"}},
        {"lockupViewModel": {"contentId": "UCabcdefghijklmnopqrstuv", "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "metadata": {"lockupMetadataViewModel": {"title": {"content": "A bare channel"}}},
            "contentImage": {"thumbnailViewModel": {"image": {"sources": []}}}}}
    ]});
    let cards = call(json!({"type": "parse_cards", "json": answer}));
    let arr = cards["result"].as_array().unwrap();
    assert_eq!(arr.len(), 1, "{cards}");
    assert_eq!(arr[0]["id"], "abc-de_fg12");
    assert_eq!(arr[0]["content_kind"]["kind"], "short");
}

#[test]
fn caption_tracks_with_distinct_vss_ids_keep_distinct_ids() {
    let answer = call(json!({"type": "parse_player", "json": {
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60"},
        "captions": {"playerCaptionsTracklistRenderer": {"captionTracks": [
            {"languageCode": "en", "vssId": ".en", "baseUrl": "https://www.youtube.com/api/timedtext?v=abcdefghijk&lang=en&kind=", "name": {"simpleText": "English"}},
            {"languageCode": "en", "vssId": "a.en", "baseUrl": "https://www.youtube.com/api/timedtext?v=abcdefghijk&lang=en&kind=asr", "name": {"simpleText": "English (auto-generated)"}}
        ]}}
    }}));
    let captions = answer["result"]["captions"].as_array().unwrap();
    assert_eq!(captions.len(), 2);
    assert_ne!(captions[0]["id"], captions[1]["id"], "{captions:?}");
    assert_eq!(captions[0]["id"], ".en");
    assert_eq!(captions[1]["id"], "a.en");
}

#[test]
fn timeout_ms_must_be_a_positive_whole_number() {
    for bad in [json!(100.0), json!("100"), json!(-1), json!(0)] {
        let answer = call(json!({"type": "parse_player", "timeout_ms": bad, "json": {"playabilityStatus": {"status": "OK"}, "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60"}}}));
        assert_eq!(answer["ok"], false, "{bad}: {answer}");
        assert_eq!(answer["error"]["code"], "invalid_input", "{bad}: {answer}");
    }
    // Absent or null means no caller deadline.
    let answer = call(json!({"type": "parse_player", "timeout_ms": null, "json": {"playabilityStatus": {"status": "OK"}, "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60"}}}));
    assert_eq!(answer["ok"], true, "{answer}");
}

#[test]
fn an_embedded_player_with_another_external_video_id_is_rejected() {
    // videoDetails.videoId matches, but the microformat names another video: its category
    // and date are that video's, so the page is not accepted for this video.
    let player = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {"videoId": "abcdefghijk", "lengthSeconds": "60"},
        "microformat": {"playerMicroformatRenderer": {"externalVideoId": "01234567890", "category": "Movies", "publishDate": "2000-01-01T00:00:00Z"}}
    });
    let html = format!("<html><body><script>var ytInitialPlayerResponse = {player};</script></body></html>");
    let page = youtube_tv_core::metadata::watch_page(&html, "abcdefghijk");
    assert!(page.is_none());
}

#[test]
fn a_header_only_channel_that_names_another_channel_is_rejected() {
    // A header with no channel metadata, naming another channel's id, is not this channel.
    let answer = json!({"contents": {"channelHeaderRenderer": {
        "title": {"simpleText": "Another Channel"},
        "navigationEndpoint": {"browseEndpoint": {"browseId": "UCabcdefghijklmnopqrstuv"}}
    }}});
    let channel = youtube_tv_core::metadata::channel_browse(&answer, "UCjq9ElqnV7Df6NLb4oDHKqQ");
    assert!(channel.is_none());
    // A header naming this channel (or none) is accepted.
    let own = json!({"contents": {"channelHeaderRenderer": {
        "title": {"simpleText": "This Channel"},
        "navigationEndpoint": {"browseEndpoint": {"browseId": "UCjq9ElqnV7Df6NLb4oDHKqQ"}}
    }}});
    let channel = youtube_tv_core::metadata::channel_browse(&own, "UCjq9ElqnV7Df6NLb4oDHKqQ").unwrap();
    assert_eq!(channel.title.as_deref(), Some("This Channel"));
}
