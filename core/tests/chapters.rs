use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use youtube_tv_core::playback::parse_player;

fn structured_player() -> Value {
    let mut player = json!({
        "playabilityStatus": {"status": "OK"},
        "videoDetails": {
            "videoId": "tutorial01",
            "title": "Tutorial",
            "lengthSeconds": "60",
            "shortDescription": "0:00 Intro\n0:20 Middle\n0:40 End",
            "thumbnail": {"thumbnails": [
                {"url": "https://i.ytimg.com/vi/tutorial01/cover.jpg", "width": 336, "height": 188}
            ]}
        },
        "storyboards": {"playerStoryboardSpecRenderer": {
            "spec": "https://i.ytimg.com/sb/tutorial01/storyboard3_L$L/$N.jpg?keep=value&sigh=old|160#90#6#3#2#10000#M$M#rs$signature"
        }},
        "streamingData": {
            "expiresInSeconds": "300",
            "hlsManifestUrl": "https://manifest.example.invalid/master.m3u8?expire=1800000100",
            "adaptiveFormats": [{
                "itag": 140,
                "url": "https://stream.example.invalid/audio.mp4?expire=1800000000&clen=999",
                "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                "bitrate": 128000,
                "averageBitrate": 120000,
                "approxDurationMs": "60000",
                "audioSampleRate": "44100",
                "audioChannels": 2,
                "isDrc": true,
                "colorInfo": {"transferCharacteristics": "COLOR_TRANSFER_CHARACTERISTICS_BT709"},
                "drmFamilies": ["FAIRPLAY"],
                "audioTrack": {"id": "en-US.4", "displayName": "English (US) original", "audioIsDefault": true},
                "initRange": {"start": "0", "end": "99"},
                "indexRange": {"start": "100", "end": "200"}
            }]
        },
        "captions": {"playerCaptionsTracklistRenderer": {"captionTracks": [{
            "baseUrl": "https://example.invalid/timedtext?lang=en&fmt=srv3",
            "languageCode": "en",
            "kind": "asr",
            "name": {"simpleText": "English"}
        }]}},
        "request_headers": {"User-Agent": "agent"},
        "authenticated": false
    });
    player["playerOverlays"] = json!({"playerOverlayRenderer": {"decoratedPlayerBarRenderer": {
        "decoratedPlayerBarRenderer": {"playerBar": {"multiMarkersPlayerBarRenderer": {"markersMap": [
            {"key": "DESCRIPTION_CHAPTERS", "value": {"chapters": [
                marker_chapter(" Intro ", 0),
                marker_chapter("Middle", 20000),
                marker_chapter("End", 40000)
            ]}}
        ]}}
    }}}});
    player
}

fn marker_chapter(title: &str, start: i64) -> Value {
    json!({"chapterRenderer": {
        "title": {"simpleText": title},
        "timeRangeStartMillis": start,
        "thumbnail": {"thumbnails": [{"url": "//i.ytimg.com/vi/tutorial01/cover.jpg", "width": 336, "height": 188}]
    }}})
}

#[test]
fn structured_chapters_and_storyboard_are_typed_and_expanded() {
    let before = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let playback = parse_player(&structured_player()).unwrap();
    let after = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    assert_eq!(playback.video_id, "tutorial01");
    assert_eq!(playback.playability.status, "OK");
    assert_eq!(playback.title.as_deref(), Some("Tutorial"));
    assert_eq!(
        playback.hls_manifest_url.as_deref(),
        Some("https://manifest.example.invalid/master.m3u8?expire=1800000100")
    );
    assert!(
        playback
            .expires_at
            .is_some_and(|expiry| expiry >= before + 180 && expiry <= after + 180)
    );
    assert_eq!(playback.request_headers["User-Agent"], "agent");
    assert!(!playback.authenticated);

    assert_eq!(playback.chapters.len(), 3);
    assert_eq!(playback.chapters[0].title, "Intro");
    assert_eq!(playback.chapters[0].start_seconds, 0.0);
    assert_eq!(playback.chapters[0].end_seconds, 20.0);
    assert_eq!(
        playback.chapters[0].thumbnails[0].url,
        "https://i.ytimg.com/vi/tutorial01/cover.jpg"
    );
    assert_eq!(playback.chapters[1].title, "Middle");
    let middle = &playback.chapters[1].thumbnails[0];
    assert!(middle.url.contains("storyboard3_L0/M0.jpg"));
    assert_eq!(middle.width, Some(480));
    assert_eq!(middle.height, Some(180));
    let crop = middle.sprite.as_ref().unwrap();
    assert_eq!((crop.x, crop.y, crop.width, crop.height), (320, 0, 160, 90));
    let end = &playback.chapters[2].thumbnails[0];
    assert!(end.url.contains("storyboard3_L0/M0.jpg"));
    assert!(end.url.contains("sigh=rs%24signature") || end.url.contains("sigh=rs$signature"));
    assert!(end.url.contains("keep=value"));
    assert!(!end.url.contains("sigh=old"));
    let crop = end.sprite.as_ref().unwrap();
    assert_eq!((crop.x, crop.y), (160, 90));

    let board = playback.storyboard.as_ref().unwrap();
    assert_eq!(board.level, 0);
    assert_eq!(board.interval_seconds, 10.0);
    assert_eq!(board.count, 6);
    assert_eq!(board.columns, 3);
    assert_eq!(board.rows, 2);
    assert_eq!(board.sheets.len(), 1);
    assert_eq!(
        playback.opening_thumbnail.as_ref().unwrap().width,
        Some(336)
    );
}

#[test]
fn storyboard_selects_the_smallest_adequate_preview_level() {
    let mut player = structured_player();
    player["storyboards"]["playerStoryboardSpecRenderer"]["spec"] = json!(
        "https://i.ytimg.com/sb/tutorial01/storyboard3_L$L/$N.jpg?keep=value|48#27#100#10#10#0#default#small|320#180#61#5#5#2000#M$M#large"
    );

    let playback = parse_player(&player).unwrap();
    let board = playback.storyboard.as_ref().unwrap();
    assert_eq!(board.level, 1);
    assert_eq!(board.width, 320);
    assert_eq!(board.height, 180);
    assert_eq!(board.count, 61);
    assert_eq!(board.interval_seconds, 2.0);
    assert_eq!(board.sheets.len(), 3);
    assert!(board.sheets[0].contains("storyboard3_L1/M0.jpg"));
    assert!(board.sheets[0].contains("sigh=large"));
}

#[test]
fn engagement_panels_are_used_before_description_and_unrelated_videos_are_excluded() {
    let mut player = structured_player();
    player.as_object_mut().unwrap().remove("playerOverlays");
    player.as_object_mut().unwrap().remove("storyboards");
    player["engagementPanels"] = json!([{"engagementPanelSectionListRenderer": {
        "targetId": "engagement-panel-macro-markers-auto-chapters",
        "content": {"macroMarkersListRenderer": {"contents": [
            {"macroMarkersListItemRenderer": {
                "title": {"simpleText": "Intro"},
                "onTap": {"watchEndpoint": {"videoId": "tutorial01", "startTimeSeconds": 0}}
            }},
            {"macroMarkersListItemRenderer": {
                "title": {"simpleText": "Middle"},
                "onTap": {"watchEndpoint": {"videoId": "tutorial01", "startTimeSeconds": 20}}
            }},
            {"macroMarkersListItemRenderer": {
                "title": {"simpleText": "Unrelated"},
                "onTap": {"watchEndpoint": {"videoId": "another_id_", "startTimeSeconds": 40}}
            }}
        ]}}}}
    ]);

    let playback = parse_player(&player).unwrap();
    assert_eq!(playback.chapters.len(), 2);
    assert_eq!(playback.chapters[0].end_seconds, 20.0);
    assert_eq!(playback.chapters[1].end_seconds, 60.0);
    assert!(playback.storyboard.is_none());
}

#[test]
fn timestamp_description_is_a_bounded_chapter_fallback() {
    let mut player = structured_player();
    player.as_object_mut().unwrap().remove("playerOverlays");
    player.as_object_mut().unwrap().remove("storyboards");
    player["videoDetails"]["shortDescription"] = json!(
        "A tutorial with 35 timestamp lines but no structured chapter markers\n0:00 Intro\n0:20 Middle\n0:40 End"
    );

    let playback = parse_player(&player).unwrap();
    assert_eq!(playback.chapters.len(), 3);
    assert_eq!(playback.chapters[0].title, "Intro");
    assert_eq!(playback.chapters[1].title, "Middle");
    assert_eq!(playback.chapters[2].title, "End");
    assert_eq!(
        playback.chapters[0].thumbnails[0].url,
        "https://i.ytimg.com/vi/tutorial01/cover.jpg"
    );
    assert!(
        playback.chapters[1..]
            .iter()
            .all(|chapter| chapter.thumbnails.is_empty())
    );
}

#[test]
fn parenthesized_timestamps_are_also_chapters() {
    let mut player = structured_player();
    player.as_object_mut().unwrap().remove("playerOverlays");
    player.as_object_mut().unwrap().remove("storyboards");
    player["videoDetails"]["shortDescription"] =
        json!("⌨ (0:00) Intro\n⌨ (0:20) Middle\n⌨ (0:40) End");

    let playback = parse_player(&player).unwrap();
    assert_eq!(playback.chapters.len(), 3);
    assert_eq!(playback.chapters[1].title, "Middle");
}

#[test]
fn invalid_description_blocks_do_not_become_chapters() {
    let mut player = structured_player();
    player.as_object_mut().unwrap().remove("playerOverlays");
    player["videoDetails"]["shortDescription"] =
        json!("0:10 Not zero\n0:20 Too few\n0:40 Chapters");
    assert!(parse_player(&player).unwrap().chapters.is_empty());

    player["videoDetails"]["shortDescription"] = json!("0:00 Intro\n0:05 Too short\n0:40 End");
    assert!(parse_player(&player).unwrap().chapters.is_empty());
}

#[test]
fn direct_format_audio_expiry_and_caption_fields_are_preserved() {
    let playback = parse_player(&structured_player()).unwrap();
    let format = &playback.formats[0];
    assert_eq!(format.average_bitrate, Some(120000));
    assert_eq!(format.approx_duration_ms, Some(60000.0));
    assert_eq!(format.audio_sample_rate, Some(44100));
    assert_eq!(format.audio_channels, Some(2));
    assert_eq!(format.content_length, Some(999));
    assert_eq!(format.expires_at, Some(1_800_000_000));
    assert_eq!(format.init_range.as_deref(), Some("0-99"));
    assert_eq!(format.index_range.as_deref(), Some("100-200"));
    assert_eq!(
        format.color_transfer.as_deref(),
        Some("COLOR_TRANSFER_CHARACTERISTICS_BT709")
    );
    assert_eq!(format.drm_families, ["FAIRPLAY"]);
    assert!(format.is_drc);

    let track = format.audio_track.as_ref().unwrap();
    assert_eq!(track.id, "en-US.4");
    assert_eq!(track.language_code, "en-US");
    assert_eq!(track.label, "English (US) original");
    assert!(track.is_default);
    assert!(track.is_original);
    assert!(!track.is_dubbed);
    assert!(!track.is_descriptive);
    assert!(track.is_drc);

    assert_eq!(playback.captions.len(), 1);
    assert_eq!(playback.captions[0].id, "auto-en");
    assert_eq!(playback.captions[0].language_code, "en");
    assert!(playback.captions[0].is_auto_generated);
    assert_eq!(
        playback.captions[0].url,
        "https://example.invalid/timedtext?lang=en&fmt=vtt"
    );
}

#[test]
fn a_format_carries_its_own_loudness_before_the_videos() {
    let loudness = |format: Value, config: Value| {
        let mut player = structured_player();
        let fields = player["streamingData"]["adaptiveFormats"][0].as_object_mut().unwrap();
        fields.extend(format.as_object().unwrap().clone());
        player["playerConfig"] = json!({"audioConfig": config});
        parse_player(&player).unwrap().formats[0].loudness_lkfs
    };
    let video = json!({"trackAbsoluteLoudnessLkfs": -20.0, "loudnessDb": -6.0});
    assert_eq!(
        loudness(json!({"trackAbsoluteLoudnessLkfs": -13.01, "loudnessDb": 0.98}), video.clone()),
        Some(-13.01)
    );
    assert_eq!(loudness(json!({"loudnessDb": 0.98}), video), Some(-20.0));
    assert_eq!(loudness(json!({"loudnessDb": 1.5}), json!({"loudnessDb": -6.0})), Some(-12.5));
    assert_eq!(loudness(json!({}), json!({"loudnessDb": -6.0})), Some(-20.0));
    assert_eq!(loudness(json!({}), json!({})), None);
}
