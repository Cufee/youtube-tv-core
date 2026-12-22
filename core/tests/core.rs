use serde_json::json;
use std::collections::BTreeMap;
use youtube_tv_core::hls;
use youtube_tv_core::innertube;

fn player() -> serde_json::Value {
    json!({
        "videoDetails": {"videoId": "v1", "lengthSeconds": "600"},
        "streamingData": {
            "formats": [],
            "adaptiveFormats": [
                {
                    "itag": 401,
                    "mimeType": "video/mp4; codecs=\"av01.0.12M.08\"",
                    "url": "https://stream.example.invalid/2160.mp4?n=challenge&sig=abc",
                    "width": 3840,
                    "height": 2160,
                    "fps": 30,
                    "bitrate": 12_000_000,
                    "initRange": {"start": "0", "end": "700"},
                    "indexRange": {"start": "701", "end": "1200"},
                    "contentLength": "50000000"
                },
                {
                    "itag": 140,
                    "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"",
                    "url": "https://stream.example.invalid/audio.mp4?n=challenge",
                    "bitrate": 128_000,
                    "initRange": {"start": "0", "end": "600"},
                    "indexRange": {"start": "601", "end": "900"},
                    "contentLength": "10000000"
                }
            ]
        },
        "playbackTracking": {"videostatsWatchtimeUrl": {"baseUrl": "https://s.youtube.com/api/stats/watchtime?ei=e&vm=v&of=o&plid=AAZic&el=leanback"}}
    })
}

#[test]
fn reads_the_streams_and_the_watch_address() {
    let playback = innertube::parse_player(&player()).unwrap();
    assert_eq!(playback.video_id, "v1");
    assert_eq!(playback.duration_seconds, Some(600.0));
    assert_eq!(playback.formats.len(), 2);
    assert_eq!(playback.formats[0].content, "video_only");
    assert_eq!(playback.formats[0].codecs.as_deref(), Some("av01.0.12M.08"));
    assert_eq!(playback.formats[1].content, "audio_only");
    assert!(playback.watchtime_url.as_deref().unwrap().contains("plid"));
}

#[test]
fn builds_a_full_quality_hls_master() {
    let playback = innertube::parse_player(&player()).unwrap();
    let playlist = hls::master(&playback).unwrap();
    assert!(playlist.master.contains("RESOLUTION=3840x2160"));
    assert!(
        playlist
            .master
            .contains("CODECS=\"av01.0.12M.08,mp4a.40.2\"")
    );
    assert_eq!(playlist.media.len(), 2);
    let video = playlist
        .media
        .iter()
        .find(|media| media.name == "video-401.m3u8")
        .unwrap();
    assert!(video.content.contains("#EXT-X-MAP:URI=\"https://stream.example.invalid/2160.mp4?n=challenge&sig=abc\",BYTERANGE=\"701@0\""));
    assert!(video.content.contains("#EXT-X-BYTERANGE:49998799@1201"));
}

#[test]
fn replaces_the_n_value_of_every_address() {
    let mut playback = innertube::parse_player(&player()).unwrap();
    assert_eq!(
        innertube::n_parameters(&playback),
        vec!["challenge".to_string()]
    );
    let solved = BTreeMap::from([("challenge".to_string(), "solved".to_string())]);
    for format in &mut playback.formats {
        format.url = Some(innertube::replace_n(
            format.url.as_deref().unwrap(),
            &solved,
        ));
    }
    assert!(
        playback
            .formats
            .iter()
            .all(|format| format.url.as_deref().unwrap().contains("n=solved"))
    );
}

#[test]
fn builds_the_watch_report_address_the_tv_clients_send() {
    let report = youtube_tv_core::innertube::WatchReport {
        kind: youtube_tv_core::innertube::WatchKind::Watched,
        video_id: "v1".into(),
        playback_nonce: "nonce".into(),
        event_id: "ei".into(),
        visitor_monitoring: "vm".into(),
        origin: "of".into(),
        duration_seconds: 600.0,
        is_final: false,
        at_seconds: None,
        from_seconds: Some(10.0),
        to_seconds: Some(35.5),
    };
    let url = youtube_tv_core::innertube::watch_report_url("https://www.youtube.com/", &report);
    assert_eq!(
        url,
        "https://www.youtube.com/api/stats/watchtime?ns=yt&ver=2&docid=v1&len=600.000&st=10.000&et=35.500&cmt=35.500&cpn=nonce&ei=ei&vm=vm&of=of"
    );

    let started = youtube_tv_core::innertube::WatchReport {
        kind: youtube_tv_core::innertube::WatchKind::Started,
        is_final: true,
        at_seconds: Some(12.5),
        ..report.clone()
    };
    let url = youtube_tv_core::innertube::watch_report_url("https://www.youtube.com", &started);
    assert_eq!(
        url,
        "https://www.youtube.com/api/stats/playback?ns=yt&ver=2&final=1&docid=v1&cpn=nonce&ei=ei&vm=vm&of=of"
    );
}

#[test]
fn puts_the_call_beside_the_client_context() {
    let body = serde_json::json!({"videoId": "v1"});
    let merged =
        youtube_tv_core::innertube::request_body_for_test(&body, "visitor", "5.20260901", "agent");
    assert_eq!(merged["context"]["client"]["clientName"], "TVHTML5");
    assert_eq!(merged["context"]["client"]["clientVersion"], "5.20260901");
    assert_eq!(merged["context"]["client"]["visitorData"], "visitor");
    assert_eq!(merged["videoId"], "v1");
}
