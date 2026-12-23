use crate::error::{Error, Result};
use crate::innertube::{Playback, StreamFormat};
use serde::Serialize;

/// An HLS master playlist and the media playlists it names.
#[derive(Debug, Clone, Serialize)]
pub struct HlsPlaylist {
    pub master: String,
    pub media: Vec<HlsMedia>,
    /// The tallest video rendition in the master, when one has a resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<i64>,
    /// The highest frame rate among the video renditions, when one names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fps: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HlsMedia {
    pub name: String,
    pub content: String,
    /// The itag of the stream the playlist serves, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itag: Option<String>,
    /// `audio` or `video`.
    pub kind: String,
}

/// The byte ranges of one format, as checked offsets into its media address.
#[derive(Debug, Clone, Copy)]
struct Ranges {
    init_start: i64,
    init_length: i64,
    media_start: i64,
    media_length: i64,
}

impl Ranges {
    /// The ranges of a format, or `None` when any range is missing or inconsistent. Every
    /// range must be ordered and inside the format's content length.
    fn of(format: &StreamFormat) -> Option<Self> {
        if format.url.is_none() || !format.drm_families.is_empty() {
            return None;
        }
        let content_length = format.content_length.filter(|length| *length > 0)?;
        let (init_start, init_end) = parse_range(format.init_range.as_deref()?)?;
        let (_, index_end) = parse_range(format.index_range.as_deref()?)?;
        let init_length = init_end
            .checked_sub(init_start)
            .and_then(|length| length.checked_add(1))
            .filter(|length| *length > 0)?;
        let media_start = index_end.checked_add(1)?;
        let media_length = content_length
            .checked_sub(media_start)
            .filter(|length| *length > 0)?;
        if init_end >= content_length || index_end >= content_length || index_end < init_end {
            return None;
        }
        Some(Self {
            init_start,
            init_length,
            media_start,
            media_length,
        })
    }
}

/// A `start-end` byte range as two non-negative inclusive offsets, with `start <= end`.
fn parse_range(raw: &str) -> Option<(i64, i64)> {
    let (start, end) = raw.split_once('-')?;
    let start = start.trim().parse::<i64>().ok()?;
    let end = end.trim().parse::<i64>().ok()?;
    if start < 0 || end < start {
        return None;
    }
    Some((start, end))
}

/// Builds an HLS master playlist from the separate video and audio streams of a playback. The
/// host writes the media playlists beside the master, where their relative names resolve.
///
/// Every video stream is included, so a player that decodes VP9 or AV1 can choose 1440p and
/// 2160p; one that does not chooses the H.264 rendition. A format whose byte ranges are
/// missing or inconsistent is skipped. The audio is the declared default track, else the
/// original non-dubbed track, else the highest bitrate.
pub fn master(playback: &Playback) -> Result<HlsPlaylist> {
    let duration = playback
        .duration_seconds
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .ok_or_else(|| Error::InvalidInput("The playback has no duration.".into()))?;
    // Every audio track with byte ranges is offered as its own rendition; the best one is
    // the default. Tracks are ordered best first by `audio_rank`.
    let mut audios = playback
        .formats
        .iter()
        .filter(|format| format.content == "audio_only" && Ranges::of(format).is_some())
        .collect::<Vec<_>>();
    if audios.is_empty() {
        return Err(Error::InvalidInput(
            "The playback has no audio stream with byte ranges.".into(),
        ));
    }
    audios.sort_by(|left, right| audio_rank(right).cmp(&audio_rank(left)));
    let audio = audios[0];
    let videos = playback
        .formats
        .iter()
        .filter_map(|format| {
            (format.content == "video_only")
                .then(|| Ranges::of(format).map(|ranges| (format, ranges)))
                .flatten()
        })
        .collect::<Vec<_>>();
    if videos.is_empty() {
        return Err(Error::InvalidInput(
            "The playback has no separate video stream.".into(),
        ));
    }

    let mut media = Vec::new();
    let mut max_height: Option<i64> = None;
    let mut max_fps: Option<f64> = None;
    let mut master = String::from("#EXTM3U\n#EXT-X-VERSION:7\n");
    let mut used_names = std::collections::BTreeSet::new();
    for (index, track) in audios.iter().enumerate() {
        let ranges = Ranges::of(track).expect("audio candidates have ranges");
        let base = if track.itag.is_empty() {
            format!("audio-{}", index + 1)
        } else {
            format!("audio-{}", track.itag)
        };
        let mut name = format!("{base}.m3u8");
        if !used_names.insert(name.clone()) {
            name = format!("{base}-{}.m3u8", index + 1);
            used_names.insert(name.clone());
        }
        media.push(HlsMedia {
            name: name.clone(),
            content: media_playlist(track, ranges, duration),
            itag: (!track.itag.is_empty()).then(|| track.itag.clone()),
            kind: "audio".into(),
        });
        let label = track
            .audio_track
            .as_ref()
            .map(|audio| audio.label.trim().to_string())
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| format!("Audio {}", index + 1));
        let language = track
            .audio_track
            .as_ref()
            .map(|audio| audio.language_code.as_str())
            .filter(|code| !code.is_empty());
        let mut attributes = vec![
            "TYPE=AUDIO".to_string(),
            "GROUP-ID=\"audio\"".to_string(),
            format!("NAME=\"{}\"", label.replace('"', "")),
            if index == 0 {
                "DEFAULT=YES".to_string()
            } else {
                "DEFAULT=NO".to_string()
            },
            "AUTOSELECT=YES".to_string(),
            format!("URI=\"{name}\""),
        ];
        if let Some(language) = language {
            attributes.push(format!("LANGUAGE=\"{language}\""));
        }
        master.push_str(&format!("#EXT-X-MEDIA:{}\n", attributes.join(",")));
    }
    for (index, (video, ranges)) in videos.into_iter().enumerate() {
        let base = if video.itag.is_empty() {
            format!("video-{}", index + 1)
        } else {
            format!("video-{}", video.itag)
        };
        let mut name = format!("{base}.m3u8");
        if !used_names.insert(name.clone()) {
            name = format!("{base}-{}.m3u8", index + 1);
            used_names.insert(name.clone());
        }
        media.push(HlsMedia {
            name: name.clone(),
            content: media_playlist(video, ranges, duration),
            itag: (!video.itag.is_empty()).then(|| video.itag.clone()),
            kind: "video".into(),
        });
        if let Some(height) = video.height.filter(|height| *height > 0) {
            max_height = Some(max_height.map_or(height, |current| current.max(height)));
        }
        if let Some(fps) = video.fps.filter(|fps| fps.is_finite() && *fps > 0.0) {
            max_fps = Some(max_fps.map_or(fps, |current| current.max(fps)));
        }
        let mut attributes = vec![format!(
            "BANDWIDTH={}",
            (video.bitrate.unwrap_or(0) + audio.bitrate.unwrap_or(0)).max(1)
        )];
        if let (Some(width), Some(height)) = (video.width, video.height)
            && width > 0
            && height > 0
        {
            attributes.push(format!("RESOLUTION={width}x{height}"));
        }
        let codecs = [video.codecs.as_deref(), audio.codecs.as_deref()]
            .into_iter()
            .flatten()
            .filter(|codecs| !codecs.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        if !codecs.is_empty() {
            attributes.push(format!("CODECS=\"{codecs}\""));
        }
        attributes.push("AUDIO=\"audio\"".to_string());
        master.push_str(&format!(
            "#EXT-X-STREAM-INF:{}\n{name}\n",
            attributes.join(",")
        ));
    }
    Ok(HlsPlaylist {
        master,
        media,
        max_height,
        max_fps,
    })
}

/// Higher is preferred: an MP4 audio track, then default, original, non-dubbed, non-DRC,
/// then bitrate.
fn audio_rank(format: &StreamFormat) -> (bool, bool, bool, bool, bool, i64) {
    let track = format.audio_track.as_ref();
    let is_default = track.is_some_and(|track| track.is_default);
    let is_original = track.is_some_and(|track| track.is_original);
    let is_dubbed = track.is_some_and(|track| track.is_dubbed);
    (
        format.mime_type.starts_with("audio/mp4"),
        is_default,
        is_original,
        !is_dubbed,
        !format.is_drc,
        format.bitrate.unwrap_or(0),
    )
}

/// One segment, the whole stream after its index, as HLS byte ranges of the same address.
fn media_playlist(format: &StreamFormat, ranges: Ranges, duration: f64) -> String {
    let target = duration.ceil().min(i64::MAX as f64) as i64;
    let target = target.max(1);
    format!(
        "#EXTM3U\n\
         #EXT-X-VERSION:7\n\
         #EXT-X-TARGETDURATION:{target}\n\
         #EXT-X-MEDIA-SEQUENCE:0\n\
         #EXT-X-PLAYLIST-TYPE:VOD\n\
         #EXT-X-MAP:URI=\"{url}\",BYTERANGE=\"{init_length}@{init_start}\"\n\
         #EXTINF:{duration:.3},\n\
         #EXT-X-BYTERANGE:{media_length}@{media_start}\n\
         {url}\n\
         #EXT-X-ENDLIST\n",
        url = format.url.as_deref().unwrap_or_default(),
        init_length = ranges.init_length,
        init_start = ranges.init_start,
        media_length = ranges.media_length,
        media_start = ranges.media_start,
    )
}
