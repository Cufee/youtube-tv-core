use crate::error::{Error, Result};
use crate::innertube::{Playback, StreamFormat};
use serde::Serialize;

/// An HLS master playlist and the media playlists it names.
#[derive(Debug, Clone, Serialize)]
pub struct HlsPlaylist {
    pub master: String,
    pub media: Vec<HlsMedia>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HlsMedia {
    pub name: String,
    pub content: String,
}

/// Builds an HLS master playlist from the separate video and audio streams of a playback. The
/// host writes the media playlists beside the master, where their relative names resolve.
///
/// Every video stream is included, so a player that decodes VP9 or AV1 can choose 1440p and
/// 2160p; one that does not chooses the H.264 rendition.
pub fn master(playback: &Playback) -> Result<HlsPlaylist> {
    let has_ranges = |format: &&StreamFormat| {
        format.url.is_some()
            && format.init_range.is_some()
            && format.index_range.is_some()
            && format.content_length.is_some()
    };
    let audio = playback
        .formats
        .iter()
        .filter(|format| {
            format.content == "audio_only" && has_ranges(format) && format.drm_families.is_empty()
        })
        .find(|format| format.mime_type.starts_with("audio/mp4"))
        .or_else(|| {
            playback.formats.iter().find(|format| {
                format.content == "audio_only"
                    && has_ranges(format)
                    && format.drm_families.is_empty()
            })
        })
        .ok_or_else(|| {
            Error::InvalidInput("The playback has no audio stream with byte ranges.".into())
        })?;
    let videos = playback
        .formats
        .iter()
        .filter(|format| {
            format.content == "video_only" && format.drm_families.is_empty() && has_ranges(format)
        })
        .collect::<Vec<_>>();
    if videos.is_empty() {
        return Err(Error::InvalidInput(
            "The playback has no separate video stream.".into(),
        ));
    }

    let duration = playback
        .duration_seconds
        .ok_or_else(|| Error::InvalidInput("The playback has no duration.".into()))?;
    let mut media = vec![HlsMedia {
        name: "audio.m3u8".to_string(),
        content: media_playlist(audio, duration)?,
    }];
    let mut master = String::from(
        "#EXTM3U\n#EXT-X-VERSION:7\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"Audio\",DEFAULT=YES,AUTOSELECT=YES,URI=\"audio.m3u8\"\n",
    );
    for video in videos {
        let name = format!("video-{}.m3u8", video.itag);
        media.push(HlsMedia {
            name: name.clone(),
            content: media_playlist(video, duration)?,
        });
        let codecs = [video.codecs.clone(), audio.codecs.clone()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(",");
        let bandwidth = (video.bitrate.unwrap_or(0) + audio.bitrate.unwrap_or(0)).max(1);
        master.push_str(&format!(
            "#EXT-X-STREAM-INF:BANDWIDTH={bandwidth},RESOLUTION={}x{},CODECS=\"{codecs}\",AUDIO=\"audio\"\n{name}\n",
            video.width.unwrap_or(0),
            video.height.unwrap_or(0),
        ));
    }
    Ok(HlsPlaylist { master, media })
}

/// One segment, the whole stream after its index, as HLS byte ranges of the same address.
fn media_playlist(format: &StreamFormat, duration: f64) -> Result<String> {
    let init_range = format
        .init_range
        .as_deref()
        .ok_or_else(|| Error::InvalidInput("The stream has no init range.".into()))?;
    let index_range = format
        .index_range
        .as_deref()
        .ok_or_else(|| Error::InvalidInput("The stream has no index range.".into()))?;
    let content_length = format
        .content_length
        .ok_or_else(|| Error::InvalidInput("The stream has no length.".into()))?;
    let unusable = || Error::InvalidInput("The stream's byte ranges are not usable.".into());
    let (init_start, init_end) = parse_range(init_range)?;
    let (_, index_end) = parse_range(index_range)?;
    let init_length = init_end
        .checked_sub(init_start)
        .and_then(|length| length.checked_add(1))
        .filter(|length| *length > 0)
        .ok_or_else(unusable)?;
    let media_start = index_end.checked_add(1).ok_or_else(unusable)?;
    let media_length = content_length
        .checked_sub(media_start)
        .filter(|length| *length > 0)
        .ok_or_else(unusable)?;
    if !duration.is_finite() || duration <= 0.0 {
        return Err(Error::InvalidInput(
            "The playback duration is not usable.".into(),
        ));
    }
    let target = duration.ceil().min(i64::MAX as f64) as i64;
    if target < 1 {
        return Err(Error::InvalidInput(
            "The playback duration is not usable.".into(),
        ));
    }
    Ok(format!(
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
        url = format
            .url
            .as_deref()
            .ok_or_else(|| Error::InvalidInput("The stream has no address.".into()))?,
    ))
}

/// A `start-end` byte range as two non-negative inclusive offsets, with `start <= end`.
fn parse_range(raw: &str) -> Result<(i64, i64)> {
    let invalid = || Error::InvalidInput(format!("The byte range `{raw}` is not usable."));
    let (start, end) = raw.split_once('-').ok_or_else(invalid)?;
    let start = start.trim().parse::<i64>().map_err(|_| invalid())?;
    let end = end.trim().parse::<i64>().map_err(|_| invalid())?;
    if start < 0 || end < start {
        return Err(invalid());
    }
    Ok((start, end))
}
