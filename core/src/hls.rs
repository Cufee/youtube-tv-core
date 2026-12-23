use crate::error::{Error, Result};
use crate::innertube::{Playback, StreamFormat};
use serde::{Deserialize, Serialize};

/// An HLS master playlist and the media playlists it names.
#[derive(Debug, Clone, Serialize)]
pub struct HlsPlaylist {
    pub master: String,
    pub media: Vec<HlsMedia>,
    /// Per-format playlist names: `index-<format_index>` is the playlist of the stream at
    /// `format_index` in the playback's `formats`. A host loads one on demand from
    /// `hls_media` with `formats: [format_index]`, so a stream's `sidx` is fetched only when
    /// its playlist is requested.
    #[serde(default)]
    pub media_by_format: std::collections::BTreeMap<String, String>,
    /// The tallest video rendition in the master (by height, then frame rate), when one has a
    /// resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<i64>,
    /// The frame rate of that tallest rendition, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_fps: Option<f64>,
    /// Every video rendition the master offers, for a host that exposes the qualities.
    #[serde(default)]
    pub renditions: Vec<HlsRendition>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HlsMedia {
    pub name: String,
    pub content: String,
    /// The playlist of the stream at `format_index`, named `index-<format_index>`; it is the
    /// same playlist as `name`, keyed so a host can load one stream's playlist on demand.
    pub index_name: String,
    /// The itag of the stream the playlist serves, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itag: Option<String>,
    /// `audio` or `video`.
    pub kind: String,
    /// The index of the stream in the playback's `formats`, so a host can find the stream it
    /// came from without matching itag, which audio tracks share.
    pub format_index: usize,
    /// The stream's resolved media address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The playlist built from this stream's `sidx`, when `hls_media` built one; `None` when
    /// only the single whole-stream segment is known (`content` still holds it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fragmented: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HlsRendition {
    pub name: String,
    pub format_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codecs: Option<String>,
}

/// What the host's player can decode and what languages it prefers, so the core can make the
/// selection the player would make.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HlsOptions {
    /// Codec prefixes the player decodes, such as `avc1`, `hvc1` or `av01`. A format whose
    /// codec is not listed is left out. When absent, every codec is offered.
    #[serde(default)]
    pub codecs: Vec<String>,
    /// BCP 47 language tags in the viewer's preference order; the first matching audio track
    /// becomes the default.
    #[serde(default)]
    pub preferred_languages: Vec<String>,
}

impl HlsOptions {
    fn accepts(&self, codecs: Option<&str>) -> bool {
        if self.codecs.is_empty() {
            return true;
        }
        let codecs = codecs.unwrap_or_default();
        self.codecs
            .iter()
            .any(|prefix| !prefix.is_empty() && codecs.starts_with(prefix.as_str()))
    }

    fn language_rank(&self, track: Option<&crate::playback::AudioTrack>) -> usize {
        let language = track
            .map(|track| track.language_code.to_lowercase())
            .unwrap_or_default();
        if language.is_empty() {
            return self.preferred_languages.len() + 1;
        }
        self.preferred_languages
            .iter()
            .position(|preferred| {
                let preferred = preferred.to_lowercase();
                language == preferred
                    || language.starts_with(&format!("{preferred}-"))
                    || preferred.starts_with(&format!("{language}-"))
            })
            .unwrap_or(self.preferred_languages.len())
    }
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

/// Builds an HLS master playlist from the separate video and audio streams of a playback.
///
/// Every video stream is included unless `options.codecs` excludes its codec; one whose byte
/// ranges are missing or inconsistent is skipped. Every audio track with byte ranges is its
/// own rendition; the default is the best match for `options.preferred_languages`, then the
/// declared default, original, non-dubbed, non-DRC track, then the highest bitrate. A format
/// with no byte ranges or DRM is skipped.
pub fn master(playback: &Playback) -> Result<HlsPlaylist> {
    master_with(playback, &HlsOptions::default())
}

pub fn master_with(playback: &Playback, options: &HlsOptions) -> Result<HlsPlaylist> {
    if playback.is_live {
        return Err(Error::InvalidInput(
            "The playback is live; a generated VOD playlist needs a finished video.".into(),
        ));
    }
    let duration = playback
        .duration_seconds
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .ok_or_else(|| Error::InvalidInput("The playback has no duration.".into()))?;
    let mut audios = playback
        .formats
        .iter()
        .enumerate()
        .filter(|(_, format)| {
            format.content == "audio_only"
                && Ranges::of(format).is_some()
                && options.accepts(format.codecs.as_deref().or(Some(&format.mime_type)))
        })
        .collect::<Vec<_>>();
    if audios.is_empty() {
        return Err(Error::InvalidInput(
            "The playback has no audio stream with byte ranges.".into(),
        ));
    }
    // Language preference first, then the track's own quality ranking; the best is the default.
    audios.sort_by(|(_, left), (_, right)| {
        options
            .language_rank(left.audio_track.as_ref())
            .cmp(&options.language_rank(right.audio_track.as_ref()))
            .then_with(|| audio_rank(right).cmp(&audio_rank(left)))
    });
    let default_audio_index = 0;
    let audio = audios[default_audio_index].1;
    let videos = playback
        .formats
        .iter()
        .enumerate()
        .filter_map(|(index, format)| {
            (format.content == "video_only"
                && options.accepts(format.codecs.as_deref().or(Some(&format.mime_type))))
            .then(|| Ranges::of(format).map(|ranges| (index, format, ranges)))
            .flatten()
        })
        .collect::<Vec<_>>();
    if videos.is_empty() {
        return Err(Error::InvalidInput(
            "The playback has no separate video stream.".into(),
        ));
    }

    // Rendition titles must be unique inside the audio group; a duplicate label gets a
    // numbered suffix, and only a unique title (or the default) autoselects.
    let base_titles = audios
        .iter()
        .enumerate()
        .map(|(position, (_, track))| {
            track
                .audio_track
                .as_ref()
                .map(|audio| audio.label.trim().to_string())
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| format!("Audio {}", position + 1))
                .replace('"', "'")
        })
        .collect::<Vec<_>>();
    let mut title_counts = std::collections::BTreeMap::<String, usize>::new();
    for title in &base_titles {
        *title_counts.entry(title.clone()).or_default() += 1;
    }
    let mut reserved = base_titles.iter().cloned().collect::<std::collections::BTreeSet<_>>();
    let mut occurrences = std::collections::BTreeMap::<String, usize>::new();

    let mut media = Vec::new();
    let mut max_height: Option<i64> = None;
    let mut max_fps: Option<f64> = None;
    let mut renditions = Vec::new();
    let mut master = String::from("#EXTM3U\n#EXT-X-VERSION:7\n");
    let mut used_names = std::collections::BTreeSet::new();
    for (position, (format_index, track)) in audios.iter().enumerate() {
        let ranges = Ranges::of(track).expect("audio candidates have ranges");
        let base = if track.itag.is_empty() {
            format!("audio-{}", position + 1)
        } else {
            format!("audio-{}", track.itag)
        };
        let mut name = format!("{base}.m3u8");
        if !used_names.insert(name.clone()) {
            name = format!("{base}-{}.m3u8", position + 1);
            used_names.insert(name.clone());
        }
        media.push(HlsMedia {
            name: name.clone(),
            content: media_playlist(track, ranges, duration),
            index_name: format!("index-{format_index}"),
            itag: (!track.itag.is_empty()).then(|| track.itag.clone()),
            kind: "audio".into(),
            format_index: *format_index,
            url: track.url.clone(),
            fragmented: None,
        });
        let base_title = &base_titles[position];
        let title = if title_counts[base_title] == 1 {
            base_title.clone()
        } else {
            let occurrence = occurrences.entry(base_title.clone()).or_insert(1);
            let mut title = base_title.clone();
            loop {
                title = format!("{base_title} ({occurrence})");
                *occurrence += 1;
                if reserved.insert(title.clone()) {
                    break title;
                }
            }
        };
        let language = track
            .audio_track
            .as_ref()
            .map(|audio| audio.language_code.as_str())
            .filter(|code| !code.is_empty());
        let is_default = position == default_audio_index;
        let auto_select = title_counts[base_title] == 1 || is_default;
        let mut attributes = vec![
            "TYPE=AUDIO".to_string(),
            "GROUP-ID=\"audio\"".to_string(),
            format!("NAME=\"{title}\""),
            format!(
                "DEFAULT={}",
                if is_default { "YES" } else { "NO" }
            ),
            format!(
                "AUTOSELECT={}",
                if auto_select { "YES" } else { "NO" }
            ),
            format!("URI=\"{name}\""),
        ];
        if let Some(language) = language {
            attributes.push(format!("LANGUAGE=\"{language}\""));
        }
        master.push_str(&format!("#EXT-X-MEDIA:{}\n", attributes.join(",")));
    }
    for (position, (format_index, video, ranges)) in videos.into_iter().enumerate() {
        let base = if video.itag.is_empty() {
            format!("video-{}", position + 1)
        } else {
            format!("video-{}", video.itag)
        };
        let mut name = format!("{base}.m3u8");
        if !used_names.insert(name.clone()) {
            name = format!("{base}-{}.m3u8", position + 1);
            used_names.insert(name.clone());
        }
        media.push(HlsMedia {
            name: name.clone(),
            content: media_playlist(video, ranges, duration),
            index_name: format!("index-{format_index}"),
            itag: (!video.itag.is_empty()).then(|| video.itag.clone()),
            kind: "video".into(),
            format_index,
            url: video.url.clone(),
            fragmented: None,
        });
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
        renditions.push(HlsRendition {
            name,
            format_index,
            itag: (!video.itag.is_empty()).then(|| video.itag.clone()),
            width: video.width,
            height: video.height,
            fps: video.fps,
            bitrate: video.bitrate,
            codecs: video.codecs.clone(),
        });
    }
    // The tallest rendition (by height, then frame rate) pairs its height with its own frame
    // rate, so a host that advertises "up to" does not claim a frame rate the height lacks.
    if let Some(tallest) = renditions
        .iter()
        .filter(|rendition| rendition.height.is_some_and(|height| height > 0))
        .max_by(|left, right| {
            (left.height.unwrap_or(0), left.fps.unwrap_or(0.0))
                .partial_cmp(&(right.height.unwrap_or(0), right.fps.unwrap_or(0.0)))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    {
        max_height = tallest.height;
        max_fps = tallest.fps;
    }
    let media_by_format = media
        .iter()
        .map(|item| (format!("index-{}", item.format_index), item.name.clone()))
        .collect();
    Ok(HlsPlaylist {
        master,
        media,
        media_by_format,
        max_height,
        max_fps,
        renditions,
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

/// Builds the master and the media playlists from the streams' `sidx` boxes, fetched with a
/// range request on each stream's `indexRange`. `formats` limits which streams are fetched
/// (their `format_index`); `None` fetches every rendition. A stream whose index cannot be
/// fetched, validated or parsed keeps the single whole-stream segment. `segment_uri` maps a
/// media name to the URI written into its playlist (for a host that redirects through its
/// own origin); without it the stream's own address is written.
pub fn media_with(
    config: &crate::auth::Config,
    playback: &Playback,
    options: &HlsOptions,
    formats: Option<&[usize]>,
    segment_uri: Option<&dyn Fn(&str) -> String>,
) -> Result<HlsPlaylist> {
    let mut playlist = master_with(playback, options)?;
    let agent = crate::auth::agent_for(config, false)?;
    for media in &mut playlist.media {
        if let Some(formats) = formats
            && !formats.contains(&media.format_index)
        {
            continue;
        }
        let Some(format) = playback.formats.get(media.format_index) else {
            continue;
        };
        let uri = segment_uri.map(|map| map(&media.name));
        if let Some(content) = fragmented_playlist(&agent, playback, format, uri.as_deref()) {
            media.content = content.clone();
            media.fragmented = Some(content);
        } else if let Some(uri) = uri.as_deref() {
            // A host-provided URI applies to the single-segment fallback too.
            media.content = media.content.replace(
                format.url.as_deref().unwrap_or_default(),
                uri,
            );
        }
    }
    Ok(playlist)
}

fn fragmented_playlist(
    agent: &ureq::Agent,
    playback: &Playback,
    format: &StreamFormat,
    segment_uri: Option<&str>,
) -> Option<String> {
    let url = format.url.as_deref()?;
    let (index_start, index_end) = parse_range(format.index_range.as_deref()?)?;
    if index_start < 0 || index_end < index_start {
        return None;
    }
    let index_start = index_start as u64;
    let index_end = index_end as u64;
    let expected = index_end.checked_sub(index_start)?.checked_add(1)?;
    let mut request = agent
        .get(url)
        .timeout(crate::deadline::limit(std::time::Duration::from_secs(10)).ok()?)
        .set("Range", &format!("bytes={index_start}-{index_end}"));
    for (name, value) in &playback.request_headers {
        request = request.set(name, value);
    }
    let response = request.call().ok()?;
    // Only a bounded partial response that names exactly the requested range is the index.
    // A server that ignored the Range header would send the whole stream, so it is not read
    // to the end: the range is checked before the body is.
    if response.status() != 206 {
        return None;
    }
    let content_range = response.header("Content-Range")?;
    if !content_range_matches(content_range, index_start, index_end) {
        return None;
    }
    // The declared length must be exactly the range, and the body must be exactly that long:
    // reading one byte past the range detects a body longer than it declares.
    if response
        .header("Content-Length")
        .and_then(|length| length.trim().parse::<u64>().ok())
        != Some(expected)
    {
        return None;
    }
    let mut bytes = Vec::with_capacity(expected as usize);
    let mut reader = std::io::Read::take(response.into_reader(), expected + 1);
    std::io::Read::read_to_end(&mut reader, &mut bytes).ok()?;
    if bytes.len() as u64 != expected {
        return None;
    }
    let fragments = crate::sidx::fragments(
        &bytes,
        index_start,
        format.content_length.map(|length| length.max(0) as u64),
    )?;
    if fragments.is_empty() {
        return None;
    }
    let (init_start, init_end) = parse_range(format.init_range.as_deref()?)?;
    let init_length = init_end - init_start + 1;
    let target = fragments
        .iter()
        .map(|fragment| fragment.duration)
        .fold(0.0f64, f64::max)
        .ceil()
        .max(1.0) as i64;
    let uri = segment_uri.unwrap_or(url);
    let mut text = format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{target}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MAP:URI=\"{uri}\",BYTERANGE=\"{init_length}@{init_start}\"\n"
    );
    for fragment in fragments {
        text.push_str(&format!(
            "#EXTINF:{:.3},\n#EXT-X-BYTERANGE:{}@{}\n{uri}\n",
            fragment.duration, fragment.length, fragment.start
        ));
    }
    text.push_str("#EXT-X-ENDLIST\n");
    Some(text)
}

/// Whether a `Content-Range` header names exactly `bytes <start>-<end>/...`.
fn content_range_matches(header: &str, start: u64, end: u64) -> bool {
    let header = header.trim();
    let Some(rest) = header.strip_prefix("bytes ") else {
        return false;
    };
    let Some((range, _total)) = rest.split_once('/') else {
        return false;
    };
    let Some((first, last)) = range.split_once('-') else {
        return false;
    };
    first.trim().parse::<u64>().ok() == Some(start) && last.trim().parse::<u64>().ok() == Some(end)
}
