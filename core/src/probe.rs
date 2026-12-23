//! Checks that the address a player will open is actually served.
//!
//! YouTube sometimes issues media addresses it then refuses. The host asks the core which
//! address answers before handing the playback to the player; the core picks the same address
//! the player will open first and checks it with a small range request.

use crate::auth::{Config, agent_for};
use crate::deadline;
use crate::error::{Error, Result};
use crate::hls;
use crate::innertube::Playback;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The outcome of checking the served address of one playback.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Probe {
    /// Whether an address answered 2xx.
    pub served: bool,
    /// Which address answered, or was checked last: `generated_hls_video`, `hls_manifest`,
    /// `progressive` or `format`.
    pub kind: String,
    /// The itag of the format the address belongs to, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itag: Option<String>,
    /// The HTTP status of the last checked address, or `None` when the request failed
    /// before a response (a transport error).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// The addresses checked, in order, with their outcome. Only public facts: the kind,
    /// itag and status, never the address itself.
    pub checked: Vec<ProbeCheck>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeCheck {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

/// One candidate address and what kind of stream it serves.
struct Candidate<'a> {
    kind: &'static str,
    itag: Option<&'a str>,
    url: &'a str,
}

/// The addresses a player would open for this playback, in order: the generated HLS video
/// stream (when the core can build a master playlist), then the served HLS manifest, then
/// the last progressive stream, then any remaining direct format.
fn candidates(playback: &Playback) -> Vec<Candidate<'_>> {
    let mut candidates = Vec::new();
    let generated = !playback.is_live && hls::master(playback).is_ok();
    if generated {
        for format in &playback.formats {
            if format.content == "video_only"
                && format.mime_type.starts_with("video/mp4")
                && let Some(url) = format.url.as_deref()
            {
                candidates.push(Candidate {
                    kind: "generated_hls_video",
                    itag: (!format.itag.is_empty()).then_some(format.itag.as_str()),
                    url,
                });
                break;
            }
        }
    }
    if let Some(url) = playback.hls_manifest_url.as_deref() {
        candidates.push(Candidate {
            kind: "hls_manifest",
            itag: None,
            url,
        });
    }
    if let Some(format) = playback
        .formats
        .iter()
        .rev()
        .find(|format| format.content == "progressive")
        && let Some(url) = format.url.as_deref()
    {
        candidates.push(Candidate {
            kind: "progressive",
            itag: (!format.itag.is_empty()).then_some(format.itag.as_str()),
            url,
        });
    }
    for format in &playback.formats {
        if let Some(url) = format.url.as_deref()
            && !candidates
                .iter()
                .any(|candidate| candidate.kind != "format" && candidate.url == url)
        {
            candidates.push(Candidate {
                kind: "format",
                itag: (!format.itag.is_empty()).then_some(format.itag.as_str()),
                url,
            });
        }
    }
    candidates
}

/// Checks the first address a player would open, then the others in turn until one answers
/// 2xx. A playback with no address at all is `served: false` with nothing checked.
pub fn probe(config: &Config, playback: &Playback) -> Result<Probe> {
    let agent = agent_for(config, false)?;
    let mut checked = Vec::new();
    let mut last = Probe {
        served: false,
        kind: String::new(),
        itag: None,
        status: None,
        checked: Vec::new(),
    };
    for candidate in candidates(playback) {
        if deadline::expired() {
            break;
        }
        let mut request = agent
            .get(candidate.url)
            .timeout(deadline::limit(Duration::from_secs(10))?)
            .set("Range", "bytes=0-1023");
        for (name, value) in &playback.request_headers {
            request = request.set(name, value);
        }
        let status = match request.call() {
            Ok(response) => Some(response.status()),
            Err(ureq::Error::Status(status, _)) => Some(status),
            Err(_) => None,
        };
        let served = status.is_some_and(|status| (200..300).contains(&status));
        checked.push(ProbeCheck {
            kind: candidate.kind.to_string(),
            itag: candidate.itag.map(str::to_string),
            status,
        });
        last = Probe {
            served,
            kind: candidate.kind.to_string(),
            itag: candidate.itag.map(str::to_string),
            status,
            checked: Vec::new(),
        };
        if served {
            break;
        }
    }
    last.checked = checked;
    Ok(last)
}

/// Whether the playback has any address to check.
pub fn has_address(playback: &Playback) -> bool {
    !candidates(playback).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::innertube::StreamFormat;

    fn playback_of(formats: Vec<StreamFormat>, manifest: Option<&str>) -> Playback {
        Playback {
            video_id: "v1".into(),
            duration_seconds: Some(60.0),
            formats,
            watchtime_url: None,
            hls_manifest_url: manifest.map(str::to_string),
            expires_at: None,
            received_at: None,
            signature_timestamp: None,
            request_headers: Default::default(),
            authenticated: false,
            playability: Default::default(),
            is_live: false,
            is_live_content: false,
            is_upcoming: false,
            scheduled_start: None,
            is_private: false,
            content_kind: Default::default(),
            title: None,
            description: None,
            channel_id: None,
            channel_title: None,
            published_date: None,
            published_at: None,
            thumbnails: Vec::new(),
            chapters: Vec::new(),
            storyboard: None,
            opening_thumbnail: None,
            captions: Vec::new(),
            sources: Vec::new(),
        }
    }

    fn format(itag: &str, content: &str, mime: &str, url: &str) -> StreamFormat {
        StreamFormat {
            itag: itag.into(),
            url: Some(url.into()),
            cipher: None,
            mime_type: mime.into(),
            width: None,
            height: None,
            fps: None,
            bitrate: None,
            average_bitrate: None,
            approx_duration_ms: None,
            audio_sample_rate: None,
            audio_channels: None,
            init_range: Some("0-99".into()),
            index_range: Some("100-199".into()),
            content_length: Some(1000),
            codecs: None,
            content: content.into(),
            is_drc: false,
            color_transfer: None,
            drm_families: Vec::new(),
            audio_track: None,
            expires_at: None,
        }
    }

    #[test]
    fn the_probe_tries_the_generated_video_stream_first_then_the_manifest_and_progressive() {
        let mut playback = playback_of(
            vec![
                format("137", "video_only", "video/mp4", "https://v.example/137"),
                format("140", "audio_only", "audio/mp4", "https://v.example/140"),
                format("18", "progressive", "video/mp4", "https://v.example/18"),
            ],
            Some("https://v.example/master.m3u8"),
        );
        playback.formats[0].width = Some(1920);
        playback.formats[0].height = Some(1080);
        playback.formats[1].width = None;
        playback.formats[1].height = None;
        let kinds = candidates(&playback)
            .into_iter()
            .map(|candidate| (candidate.kind, candidate.itag))
            .collect::<Vec<_>>();
        assert_eq!(kinds[0], ("generated_hls_video", Some("137")));
        assert_eq!(kinds[1], ("hls_manifest", None));
        assert_eq!(kinds[2], ("progressive", Some("18")));
        assert!(kinds.len() >= 3);

        // Without a buildable master (no audio), the manifest is first.
        let no_audio = playback_of(
            vec![format("137", "video_only", "video/mp4", "https://v.example/137")],
            Some("https://v.example/master.m3u8"),
        );
        assert_eq!(candidates(&no_audio)[0].kind, "hls_manifest");
        assert!(has_address(&no_audio));

        // A playback with no address has nothing to check.
        let empty = playback_of(vec![], None);
        assert!(!has_address(&empty));
    }
}
