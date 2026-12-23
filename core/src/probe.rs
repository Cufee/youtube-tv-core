//! Checks that the address a player will open is actually served.
//!
//! YouTube sometimes issues media addresses it then refuses, and a fresh answer can be refused
//! for a few seconds before it propagates. The host asks the core which address answers before
//! handing the playback to the player; the core picks the one asset the player will open and
//! checks that single address with a small range request.

use crate::auth::{Config, agent_for};
use crate::deadline;
use crate::error::{Error, Result};
use crate::hls;
use crate::innertube::Playback;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

/// How long a 403 or 429 on a freshly issued address is retried before it counts as unserved.
/// YouTube accepts a fresh answer's media addresses a few seconds after issuing them; a retry
/// of the same address, not a new answer, is what makes it play.
pub const RETRY_WINDOW: Duration = Duration::from_secs(20);
/// The pause between attempts on the same address.
const RETRY_INTERVAL: Duration = Duration::from_millis(700);

/// The outcome of checking the served address of one playback.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Probe {
    /// Whether the chosen address answered 2xx.
    pub served: bool,
    /// Which asset was checked: `hls_manifest` (the playback's own manifest),
    /// `generated_hls_video` (the first video rendition of the core's generated master) or
    /// `progressive` (the last progressive stream).
    pub kind: String,
    /// The itag of the stream the address belongs to, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itag: Option<String>,
    /// The HTTP status the address answered, when it answered at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// The one address checked. Only public facts: the kind, itag and status, never the
    /// address itself.
    pub checked: Vec<ProbeCheck>,
    /// How many times the chosen address was requested (more than one only after a retry).
    #[serde(default)]
    pub attempts: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeCheck {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

/// The single address a player would open for this playback.
struct Chosen {
    kind: &'static str,
    itag: Option<String>,
    url: String,
}

/// The asset a player opens, chosen the way the host chooses it: the playback's own HLS
/// manifest when it has one, else the generated master's first video rendition (an actual
/// member, so a stream the master excluded is never checked), else the last progressive
/// stream. A live playback has no generated VOD master; only its manifest or progressive
/// stream is checked. When none of those exists there is no asset to check.
fn choose(playback: &Playback, options: &hls::HlsOptions) -> Option<Chosen> {
    if let Some(url) = playback.hls_manifest_url.as_deref() {
        return Some(Chosen {
            kind: "hls_manifest",
            itag: None,
            url: url.to_string(),
        });
    }
    if !playback.is_live
        && let Ok(playlist) = hls::master_with(playback, options)
        && let Some(media) = playlist.media.iter().find(|media| media.kind == "video")
        && let Some(url) = media.url.as_deref()
    {
        return Some(Chosen {
            kind: "generated_hls_video",
            itag: media.itag.clone(),
            url: url.to_string(),
        });
    }
    if let Some(format) = playback
        .formats
        .iter()
        .rev()
        .find(|format| format.content == "progressive")
        && let Some(url) = format.url.as_deref()
    {
        return Some(Chosen {
            kind: "progressive",
            itag: (!format.itag.is_empty()).then(|| format.itag.clone()),
            url: url.to_string(),
        });
    }
    None
}

/// Checks the one address a player would open, with a small range request and the playback's
/// `request_headers`. A 403 or 429 on a freshly issued address is retried on the same
/// address every 700 ms for up to `retry` (default 12 s, bounded by the operation's
/// deadline) before it counts as unserved, because YouTube accepts a fresh answer's addresses
/// a few seconds after issuing them. Any other refusal is final at once. A refusal is a
/// successful answer with `served: false` and its last HTTP status; a transport failure is
/// that error. A playback with no eligible address is `served: false` with nothing checked.
pub fn probe(
    config: &Config,
    playback: &Playback,
    options: &hls::HlsOptions,
    retry: Duration,
) -> Result<Probe> {
    let Some(chosen) = choose(playback, options) else {
        return Ok(Probe {
            served: false,
            kind: String::new(),
            itag: None,
            status: None,
            checked: Vec::new(),
            attempts: 0,
        });
    };
    let agent = agent_for(config, false)?;
    let started = Instant::now();
    let mut attempts = 0u32;
    let mut last_status: Option<u16> = None;
    let status = loop {
        // The retry budget bounds when a request may start and how long it may take: once
        // the window is spent (or the operation's deadline is near), no new attempt starts.
        let retry_left = retry.saturating_sub(started.elapsed());
        let budget = match deadline::remaining() {
            Some(remaining) => retry_left.min(remaining),
            None => retry_left,
        };
        if attempts > 0 && budget.is_zero() {
            break last_status.unwrap_or(0);
        }
        let timeout = if attempts == 0 {
            Duration::from_secs(10)
        } else {
            Duration::from_secs(10).min(budget.max(Duration::from_millis(1)))
        };
        attempts += 1;
        let mut request = agent
            .get(chosen.url.as_str())
            .timeout(deadline::limit(timeout)?)
            .set("Range", "bytes=0-1023");
        for (name, value) in &playback.request_headers {
            request = request.set(name, value);
        }
        let status = match request.call() {
            Ok(response) => response.status(),
            Err(ureq::Error::Status(status, _)) => status,
            Err(error) => return Err(Error::from(error)),
        };
        last_status = Some(status);
        let served = (200..300).contains(&status);
        let retryable = status == 403 || status == 429;
        if served || !retryable || started.elapsed() >= retry || deadline::expired() {
            break status;
        }
        // Pause at most half the remaining window (and never more than RETRY_INTERVAL), so a
        // short window still fits at least one retry and the last request starts with time
        // left for it.
        let left = retry.saturating_sub(started.elapsed());
        let pause = left
            .min(RETRY_INTERVAL)
            .min((left / 2).max(Duration::from_millis(1)));
        let pause = match deadline::remaining() {
            Some(remaining) => pause.min(remaining),
            None => pause,
        };
        if pause.is_zero() {
            break status;
        }
        std::thread::sleep(pause);
        // After the pause, only retry while some budget remains.
        let after = retry.saturating_sub(started.elapsed());
        if after.is_zero() || deadline::expired() {
            break status;
        }
        if let Some(remaining) = deadline::remaining()
            && remaining.is_zero()
        {
            break status;
        }
    };
    let served = (200..300).contains(&status);
    Ok(Probe {
        served,
        kind: chosen.kind.to_string(),
        itag: chosen.itag.clone(),
        status: Some(status),
        checked: vec![ProbeCheck {
            kind: chosen.kind.to_string(),
            itag: chosen.itag.clone(),
            status: Some(status),
        }],
        attempts,
    })
}

/// Whether the playback has any address a player could open.
pub fn has_address(playback: &Playback, options: &hls::HlsOptions) -> bool {
    choose(playback, options).is_some()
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
            warnings: Vec::new(),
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
    fn the_probe_chooses_one_asset() {
        // The playback's own manifest wins when it has one.
        let with_manifest = playback_of(
            vec![
                format("137", "video_only", "video/mp4", "https://v.example/137"),
                format("140", "audio_only", "audio/mp4", "https://v.example/140"),
                format("18", "progressive", "video/mp4", "https://v.example/18"),
            ],
            Some("https://v.example/master.m3u8"),
        );
        let chosen = choose(&with_manifest, &hls::HlsOptions::default()).unwrap();
        assert_eq!(chosen.kind, "hls_manifest");
        assert_eq!(chosen.url, "https://v.example/master.m3u8");

        // Without a manifest, the first video rendition of the generated master.
        let generated = playback_of(
            vec![
                format("140", "audio_only", "audio/mp4", "https://v.example/140"),
                format("137", "video_only", "video/mp4", "https://v.example/137"),
                format("18", "progressive", "video/mp4", "https://v.example/18"),
            ],
            None,
        );
        let mut generated = generated;
        generated.formats[1].width = Some(1920);
        generated.formats[1].height = Some(1080);
        let chosen = choose(&generated, &hls::HlsOptions::default()).unwrap();
        assert_eq!(chosen.kind, "generated_hls_video");
        assert_eq!(chosen.itag.as_deref(), Some("137"));
        assert_eq!(chosen.url, "https://v.example/137");

        // A video stream the master excluded (no index range) is not checked; the next
        // master member is.
        let mut excluded = generated.clone();
        excluded.formats[1].index_range = None;
        let chosen = choose(&excluded, &hls::HlsOptions::default()).unwrap();
        assert_eq!(chosen.kind, "progressive");
        assert_eq!(chosen.url, "https://v.example/18");

        // With no manifest and no generated master (no audio), the last progressive stream.
        let progressive = playback_of(
            vec![format("18", "progressive", "video/mp4", "https://v.example/18")],
            None,
        );
        let chosen = choose(&progressive, &hls::HlsOptions::default()).unwrap();
        assert_eq!(chosen.kind, "progressive");

        // A playback with no eligible asset (no manifest, no generated master, no progressive)
        // has nothing to check: audio alone is not an asset a player opens, and an excluded
        // codec leaves no video member.
        let empty = playback_of(vec![], None);
        assert!(!has_address(&empty, &hls::HlsOptions::default()));
        let audio_only = playback_of(
            vec![format("140", "audio_only", "audio/mp4", "https://v.example/140")],
            None,
        );
        assert!(!has_address(&audio_only, &hls::HlsOptions::default()));
        let mut av1 = format("399", "video_only", "video/mp4", "https://v.example/399");
        av1.codecs = Some("av01.0.08M.08".into());
        let mut audio = format("140", "audio_only", "audio/mp4", "https://v.example/140");
        audio.codecs = Some("mp4a.40.2".into());
        let av1_only = playback_of(vec![av1, audio], None);
        let avc_only = hls::HlsOptions {
            codecs: vec!["avc1".into(), "mp4a".into()],
            ..Default::default()
        };
        assert!(!has_address(&av1_only, &avc_only));

        // A live playback has no generated VOD master; its progressive stream is the asset.
        let mut live = playback_of(
            vec![
                format("137", "video_only", "video/mp4", "https://v.example/137"),
                format("140", "audio_only", "audio/mp4", "https://v.example/140"),
                format("18", "progressive", "video/mp4", "https://v.example/18"),
            ],
            None,
        );
        live.is_live = true;
        let chosen = choose(&live, &hls::HlsOptions::default()).unwrap();
        assert_eq!(chosen.kind, "progressive");
        assert_eq!(chosen.url, "https://v.example/18");
    }
}
