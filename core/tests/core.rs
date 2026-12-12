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
    assert_eq!(playback.duration_seconds, 600.0);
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
    assert!(playlist.master.contains("CODECS=\"av01.0.12M.08,mp4a.40.2\""));
    assert_eq!(playlist.media.len(), 2);
    let video = playlist.media.iter().find(|media| media.name == "video-401.m3u8").unwrap();
    assert!(video.content.contains("#EXT-X-MAP:URI=\"https://stream.example.invalid/2160.mp4?n=challenge&sig=abc\",BYTERANGE=\"0-700\""));
    assert!(video.content.contains("#EXT-X-BYTERANGE:49998799@1201"));
}

#[test]
fn replaces_the_n_value_of_every_address() {
    let mut playback = innertube::parse_player(&player()).unwrap();
    assert_eq!(innertube::n_parameters(&playback), vec!["challenge".to_string()]);
    let solved = BTreeMap::from([("challenge".to_string(), "solved".to_string())]);
    for format in &mut playback.formats {
        format.url = innertube::replace_n(&format.url, &solved);
    }
    assert!(playback.formats.iter().all(|format| format.url.contains("n=solved")));
}
