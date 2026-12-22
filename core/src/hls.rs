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
    let mut init_parts = init_range.split('-');
    let init_start = init_parts
        .next()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let init_end = init_parts
        .next()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let init_length = (init_end - init_start + 1).max(0);
    let index_end = index_range
        .rsplit('-')
        .next()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let media_start = index_end + 1;
    let media_length = (content_length - media_start).max(0);
    let target = duration.ceil().max(1.0) as i64;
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
