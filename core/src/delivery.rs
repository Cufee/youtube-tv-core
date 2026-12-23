//! The media delivery path: one address a player opens, served from the core's own loopback
//! origin.
//!
//! YouTube hands the TV client separate video and audio streams and an HLS manifest whose master
//! makes a player pick a low rendition first. The core instead serves its own HLS master from a
//! loopback origin, built from the streams' metadata alone: an audio group with every audio
//! track as its own rendition, and every video rendition ordered best first (height, then
//! codec, frame rate and bitrate). Each media playlist is a single byte-range segment of the
//! stream's own address, so the player fetches the media straight from YouTube with the ranges
//! and headers the answer carries, and the origin only answers two small playlist requests.
//! No stream is muxed or re-encoded, so the picture and sound are exactly YouTube's.

use crate::auth::{Config, agent_for};
use crate::error::{Error, Result};
use crate::innertube::Playback;
use crate::sidx;
use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long an unused delivery stays registered before its origin forgets it.
const IDLE_LIFETIME: Duration = Duration::from_secs(30 * 60);
/// The audio group every video rendition names.
const AUDIO_GROUP: &str = "audio";
/// How long one range request to a stream may take, and how long a `403`/`429` on a freshly
/// issued address is retried before the stream's fragments fall back to one whole segment.
const RANGE_TIMEOUT: Duration = Duration::from_secs(8);
const RANGE_RETRY: Duration = Duration::from_secs(6);
const RANGE_PAUSE: Duration = Duration::from_millis(150);

/// One stream the origin can serve: its address, byte ranges and the qualities it offers.
#[derive(Clone)]
struct Stream {
    itag: String,
    url: String,
    init_start: u64,
    init_end: u64,
    index_start: u64,
    index_end: u64,
    content_length: u64,
    codecs: String,
    width: Option<i64>,
    height: Option<i64>,
    fps: Option<f64>,
    bitrate: Option<i64>,
    /// The audio track's label, language and flags; empty for a video stream.
    label: String,
    language: String,
    is_default: bool,
    is_original: bool,
    is_dubbed: bool,
    is_drc: bool,
}

impl Stream {
    fn init_length(&self) -> u64 {
        self.init_end - self.init_start + 1
    }

    fn media_start(&self) -> u64 {
        self.index_end + 1
    }

    fn media_length(&self) -> u64 {
        self.content_length - self.media_start()
    }

    /// The fragment cache key: the resolved address and the index range, since two audio
    /// tracks share an itag but have their own addresses and indexes.
    fn cache_key(&self) -> String {
        format!("{}|{}|{}", self.url, self.index_start, self.index_end)
    }
}

/// One media fragment of a stream: an absolute byte range and its duration in seconds.
#[derive(Clone)]
struct Fragment {
    start: u64,
    length: u64,
    duration: f64,
}

/// The streams a playback can deliver: video renditions best first, and every distinct audio
/// track with the default first.
struct Streams {
    video: Vec<Stream>,
    audio: Vec<Stream>,
}

/// One delivery: the streams it serves and when its origin forgets them.
struct Delivery {
    playback: Playback,
    /// Whether the playback's `n`/signature challenges still need solving before its addresses
    /// serve. An answer from `player` carries them raw; an already-resolved playback does not.
    resolve: bool,
    streams: Mutex<Option<Arc<Streams>>>,
    /// Each stream's fragment table, fetched from its `indexRange` on first request.
    fragments: Mutex<HashMap<String, Arc<Vec<Fragment>>>>,
    /// The announced minimum lifetime: the earlier of the source media expiry and the origin's
    /// idle lifetime at start. A delivery is never forgotten before this.
    expires_at: u64,
    /// When the source media stops serving, when the answer says; `None` when it does not.
    source_expires_at: Option<u64>,
    /// The last request this delivery answered, so a playback in use keeps its origin alive.
    last_used: Mutex<u64>,
    /// Whether the player decodes AV1; the delivery ladder excludes AV1 renditions when not.
    av1: bool,
}

impl Delivery {
    /// The resolved streams, resolving the playback's challenges the first time. The origin's
    /// prefetch thread starts this right after the click, so a player's request joins it
    /// instead of paying the solve.
    fn streams(&self) -> Option<Arc<Streams>> {
        if let Some(found) = self.streams.lock().ok().and_then(|slot| slot.clone()) {
            return Some(found);
        }
        let playback = if !self.resolve || self.playback.challenges().is_empty() {
            self.playback.clone()
        } else {
            let _budget = crate::deadline::scope(Some(8000));
            match crate::resolve::resolve(
                &Config::default(),
                &self.playback,
                crate::resolve::ResolveOptions {
                    fetch: true,
                    ..Default::default()
                },
            ) {
                Ok(resolved) if resolved.unresolved.is_empty() => resolved.playback,
                _ => return None,
            }
        };
        let (video, audio) = choose_streams(&playback, self.av1)?;
        let streams = Arc::new(Streams { video, audio });
        if let Ok(mut slot) = self.streams.lock() {
            *slot = Some(streams.clone());
        }
        Some(streams)
    }

    /// Whether the delivery may still be served. A VOD with a known source expiry is kept
    /// until then: its media playlist has `EXT-X-ENDLIST`, so the player plays direct media
    /// for the whole video and its next playlist request (a quality or language switch, or a
    /// re-fetch) can come long after the last one. With no source expiry in the answer, it is
    /// kept while used within the idle lifetime, and never before its announced `expires_at`.
    fn is_alive(&self, now: u64) -> bool {
        match self.source_expires_at {
            Some(expires) => now < expires,
            None => {
                let used = *self.last_used.lock().unwrap_or_else(|p| p.into_inner());
                now < self.expires_at.max(used.saturating_add(IDLE_LIFETIME.as_secs()))
            }
        }
    }

    /// Records that a request used the delivery.
    fn touch(&self, now: u64) {
        if let Ok(mut used) = self.last_used.lock() {
            *used = now;
        }
    }

    /// The stream's fragments from its `sidx`, fetched once. `None` when the index cannot be
    /// read or parsed; the playlist then keeps one whole-stream segment.
    fn fragments(&self, stream: &Stream) -> Option<Arc<Vec<Fragment>>> {
        if let Some(found) = self
            .fragments
            .lock()
            .ok()
            .and_then(|cache| cache.get(&stream.cache_key()).cloned())
        {
            return Some(found);
        }
        let bytes = self
            .range(stream, stream.index_start, stream.index_end)
            .ok()?;
        let ranges = sidx::fragments(&bytes, stream.index_start, Some(stream.content_length))?;
        let fragments = ranges
            .into_iter()
            .map(|fragment| Fragment {
                start: fragment.start,
                length: fragment.length,
                duration: fragment.duration,
            })
            .collect::<Vec<_>>();
        if fragments.is_empty() {
            return None;
        }
        let fragments = Arc::new(fragments);
        if let Ok(mut cache) = self.fragments.lock() {
            cache.insert(stream.cache_key(), fragments.clone());
        }
        Some(fragments)
    }

    /// Fetches one byte range of a stream. A `403` or `429` on a freshly issued address is
    /// retried on the same address, the way `probe` does: YouTube accepts a fresh answer's
    /// media addresses a few seconds after issuing them.
    fn range(&self, stream: &Stream, start: u64, end: u64) -> Result<Vec<u8>> {
        let agent = agent_for(&Config::default(), false)?;
        let started = Instant::now();
        loop {
            let left = RANGE_RETRY.saturating_sub(started.elapsed());
            let mut request = agent
                .get(&stream.url)
                .timeout(RANGE_TIMEOUT.min(left.max(Duration::from_millis(1))))
                .set("Range", &format!("bytes={start}-{end}"));
            for (name, value) in &self.playback.request_headers {
                request = request.set(name, value);
            }
            let status = match request.call() {
                Ok(response) => {
                    if response.status() != 206 {
                        return Err(Error::Transport(format!(
                            "The stream range answered {}.",
                            response.status()
                        )));
                    }
                    let expected = end - start + 1;
                    let mut bytes = Vec::with_capacity(expected.min(4 * 1024 * 1024) as usize);
                    response
                        .into_reader()
                        .take(expected)
                        .read_to_end(&mut bytes)
                        .map_err(|error| {
                            Error::Transport(format!("The stream range was cut short: {error}"))
                        })?;
                    if bytes.len() as u64 != expected {
                        return Err(Error::Transport(
                            "The stream range was shorter than asked.".into(),
                        ));
                    }
                    return Ok(bytes);
                }
                Err(ureq::Error::Status(status, _)) => status,
                Err(error) => return Err(Error::Transport(format!("The stream range failed: {error}"))),
            };
            if (status != 403 && status != 429) || left <= RANGE_PAUSE {
                return Err(Error::Transport(format!(
                    "The stream range answered {status}."
                )));
            }
            std::thread::sleep(RANGE_PAUSE.min(left / 2));
        }
    }
}

/// The master a player opens: one audio group with every audio track, and every video
/// rendition, best first (height, then codec, frame rate and bitrate) so the first frame is
/// the tallest the video offers.
fn master_playlist(streams: &Streams, base: &str) -> String {
    let default_audio = &streams.audio[0];
    let mut text = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    let mut reserved = streams
        .audio
        .iter()
        .map(|stream| audio_title(stream))
        .collect::<BTreeSet<_>>();
    let counts = streams.audio.iter().fold(HashMap::new(), |mut counts, stream| {
        *counts.entry(audio_title(stream)).or_insert(0usize) += 1;
        counts
    });
    let mut occurrences: HashMap<String, usize> = HashMap::new();
    for (index, stream) in streams.audio.iter().enumerate() {
        let base_title = audio_title(stream);
        let title = if counts[&base_title] == 1 {
            base_title.clone()
        } else {
            let occurrence = occurrences.entry(base_title.clone()).or_insert(1);
            loop {
                let candidate = format!("{base_title} ({occurrence})");
                *occurrence += 1;
                if reserved.insert(candidate.clone()) {
                    break candidate;
                }
            }
        };
        let mut attributes = vec![
            "TYPE=AUDIO".to_string(),
            format!("GROUP-ID=\"{AUDIO_GROUP}\""),
            format!("NAME=\"{}\"", title.replace('"', "'")),
        ];
        if !stream.language.is_empty() {
            attributes.push(format!("LANGUAGE=\"{}\"", stream.language.replace('"', "'")));
        }
        attributes.push(format!(
            "DEFAULT={}",
            if index == 0 { "YES" } else { "NO" }
        ));
        attributes.push(format!(
            "AUTOSELECT={}",
            if counts[&base_title] == 1 || index == 0 {
                "YES"
            } else {
                "NO"
            }
        ));
        attributes.push(format!("URI=\"{base}/a{index}.m3u8\""));
        text.push_str(&format!("#EXT-X-MEDIA:{}\n", attributes.join(",")));
    }
    for stream in &streams.video {
        let mut attributes = vec![format!(
            "BANDWIDTH={}",
            stream.bitrate.unwrap_or(0) + default_audio.bitrate.unwrap_or(0)
        )];
        if let (Some(width), Some(height)) = (stream.width, stream.height)
            && width > 0
            && height > 0
        {
            attributes.push(format!("RESOLUTION={width}x{height}"));
        }
        if let Some(fps) = stream.fps
            && fps > 0.0
        {
            attributes.push(format!("FRAME-RATE={fps:.3}"));
        }
        attributes.push(format!(
            "CODECS=\"{},{}\"",
            stream.codecs, default_audio.codecs
        ));
        attributes.push(format!("AUDIO=\"{AUDIO_GROUP}\""));
        text.push_str(&format!(
            "#EXT-X-STREAM-INF:{}\n{base}/v{}.m3u8\n",
            attributes.join(","),
            stream.itag
        ));
    }
    text
}

fn audio_title(stream: &Stream) -> String {
    if !stream.label.trim().is_empty() {
        stream.label.trim().to_string()
    } else if !stream.language.is_empty() {
        stream.language.clone()
    } else {
        "Default".to_string()
    }
}

/// One media playlist: the stream's fragments as byte-range segments of its own address, so
/// the player fetches the media straight from YouTube and can seek or switch quality at each
/// fragment. A stream whose index cannot be read keeps one whole-stream segment.
fn media_playlist(stream: &Stream, fragments: Option<&[Fragment]>, duration: f64) -> String {
    let (target, body) = match fragments {
        Some(fragments) if !fragments.is_empty() => {
            let target = fragments
                .iter()
                .map(|fragment| fragment.duration)
                .fold(0.0f64, f64::max)
                .ceil()
                .max(1.0) as i64;
            let mut body = String::new();
            for fragment in fragments {
                body.push_str(&format!(
                    "#EXTINF:{:.3},\n#EXT-X-BYTERANGE:{}@{}\n{}\n",
                    fragment.duration, fragment.length, fragment.start, stream.url
                ));
            }
            (target, body)
        }
        _ => {
            let target = duration.ceil().max(1.0) as i64;
            (
                target,
                format!(
                    "#EXTINF:{duration:.3},\n#EXT-X-BYTERANGE:{}@{}\n{}\n",
                    stream.media_length(),
                    stream.media_start(),
                    stream.url
                ),
            )
        }
    };
    format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{target}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MAP:URI=\"{url}\",BYTERANGE=\"{init_length}@{init_start}\"\n{body}#EXT-X-ENDLIST\n",
        url = stream.url,
        init_length = stream.init_length(),
        init_start = stream.init_start,
    )
}

/// Lower is preferred: AVC (universal on Apple platforms), then HEVC, then AV1.
fn codec_rank(codecs: &str) -> u8 {
    if codecs.starts_with("avc") {
        0
    } else if codecs.starts_with("hv") {
        1
    } else {
        2
    }
}

/// The streams a playback can deliver: every muxable video rendition best first (height, then
/// codec, frame rate, bitrate; one per height and codec family) and every distinct audio
/// track, default first. When the player does not decode AV1, AV1 renditions are left out of
/// the delivery ladder (the answer's own `formats` stay intact).
fn choose_streams(playback: &Playback, av1: bool) -> Option<(Vec<Stream>, Vec<Stream>)> {
    let mut video = Vec::new();
    let mut audio = Vec::new();
    for format in &playback.formats {
        let Some(url) = format.url.as_deref() else {
            continue;
        };
        if !format.drm_families.is_empty() {
            continue;
        }
        let Some(stream) = stream_of(format, url) else {
            continue;
        };
        if format.content == "video_only" {
            if !av1 && stream.codecs.starts_with("av01") {
                continue;
            }
            video.push(stream);
        } else if format.content == "audio_only" {
            audio.push(stream);
        }
    }
    // Best first: height, then the codec every Apple player decodes, then frame rate and
    // bitrate. One entry per height and codec family, so the master is a ladder.
    video.sort_by(|left, right| {
        (
            right.height.unwrap_or(0),
            codec_rank(&left.codecs),
            right.fps.unwrap_or(0.0),
            right.bitrate.unwrap_or(0),
        )
            .partial_cmp(&(
                left.height.unwrap_or(0),
                codec_rank(&right.codecs),
                left.fps.unwrap_or(0.0),
                left.bitrate.unwrap_or(0),
            ))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut seen = BTreeSet::new();
    video.retain(|stream| {
        seen.insert((
            stream.height.unwrap_or(0),
            stream.codecs.split('.').next().unwrap_or("").to_string(),
        ))
    });
    // The declared default track first, then the original, non-dubbed, non-DRC, then
    // bitrate; one entry per language and label, the highest bitrate of that track.
    audio.sort_by(|left, right| {
        audio_rank(right).cmp(&audio_rank(left))
    });
    let mut tracks = BTreeSet::new();
    audio.retain(|stream| {
        tracks.insert((
            stream.language.to_lowercase(),
            stream.label.to_lowercase(),
            stream.is_dubbed,
            stream.is_drc,
        ))
    });
    if video.is_empty() || audio.is_empty() {
        return None;
    }
    Some((video, audio))
}

/// Higher is preferred for the default audio track.
fn audio_rank(stream: &Stream) -> (bool, bool, bool, bool, i64) {
    (
        stream.is_default,
        stream.is_original,
        !stream.is_dubbed,
        !stream.is_drc,
        stream.bitrate.unwrap_or(0),
    )
}

/// Whether an address is an absolute http(s) URL a player can open: not a file path, a
/// relative reference or an unknown scheme.
fn is_http_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some_and(|host| !host.is_empty())
}

fn stream_of(format: &crate::innertube::StreamFormat, url: &str) -> Option<Stream> {
    // Only fragmented MP4 can be served as byte ranges: WebM (VP9) is not. The address must
    // be one a player can actually open, and the index must follow the init with at least one
    // byte of media after it.
    if !format.mime_type.starts_with("video/mp4") && !format.mime_type.starts_with("audio/mp4") {
        return None;
    }
    if !is_http_url(url) {
        return None;
    }
    let (init_start, init_end) = range(&format.init_range)?;
    let (index_start, index_end) = range(&format.index_range)?;
    let content_length = format.content_length.filter(|length| *length > 0)? as u64;
    if init_end >= content_length || index_end >= content_length {
        return None;
    }
    // The index starts after the init and leaves at least one media byte after it.
    if index_start <= init_end || index_end.saturating_add(1) >= content_length {
        return None;
    }
    let codecs = format
        .codecs
        .clone()
        .unwrap_or_else(|| codec_from_mime(&format.mime_type));
    if codecs.is_empty() {
        return None;
    }
    let playable = if format.content == "video_only" {
        ["avc1", "avc3", "hvc1", "hev1", "av01"]
            .iter()
            .any(|prefix| codecs.starts_with(prefix))
    } else {
        codecs.starts_with("mp4a")
    };
    if !playable {
        return None;
    }
    let track = format.audio_track.as_ref();
    Some(Stream {
        itag: format.itag.clone(),
        url: url.to_string(),
        init_start,
        init_end,
        index_start,
        index_end,
        content_length,
        codecs,
        width: format.width,
        height: format.height,
        fps: format.fps,
        bitrate: format.bitrate,
        label: track.map(|track| track.label.clone()).unwrap_or_default(),
        language: track
            .map(|track| track.language_code.clone())
            .unwrap_or_default(),
        is_default: track.is_some_and(|track| track.is_default),
        is_original: track.is_some_and(|track| track.is_original),
        is_dubbed: track.is_some_and(|track| track.is_dubbed),
        is_drc: format.is_drc,
    })
}

/// Whether a challenged playback has at least one muxable video and audio candidate by
/// metadata alone (its addresses are not resolved yet, so the URL check is skipped).
fn has_candidates(playback: &Playback, av1: bool) -> bool {
    let mut video = false;
    let mut audio = false;
    for format in &playback.formats {
        if !format.drm_families.is_empty() {
            continue;
        }
        if !format.mime_type.starts_with("video/mp4") && !format.mime_type.starts_with("audio/mp4") {
            continue;
        }
        let Some(stream) = stream_of(format, "https://candidate.example/stream") else {
            continue;
        };
        if format.content == "video_only" {
            if !av1 && stream.codecs.starts_with("av01") {
                continue;
            }
            video = true;
        } else if format.content == "audio_only" {
            audio = true;
        }
    }
    video && audio
}

fn range(raw: &Option<String>) -> Option<(u64, u64)> {
    let (start, end) = raw.as_deref()?.split_once('-')?;
    let start = start.trim().parse::<u64>().ok()?;
    let end = end.trim().parse::<u64>().ok()?;
    (end >= start).then_some((start, end))
}

fn codec_from_mime(mime: &str) -> String {
    mime.split("codecs=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or("")
        .to_string()
}

/// The announced minimum lifetime of a delivery: the earlier of the source media's expiry and
/// the origin's idle lifetime from now. A delivery is kept at least this long; one that is
/// still being used is kept until the source media expires.
fn delivery_expiry(playback: &Playback) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let idle = now.saturating_add(IDLE_LIFETIME.as_secs());
    playback.expires_at.map_or(idle, |expires| expires.min(idle))
}

struct Server {
    port: u16,
    deliveries: Mutex<HashMap<String, Arc<Delivery>>>,
    next_token: AtomicU64,
}

impl Server {
    fn base(&self, token: &str) -> String {
        format!("http://127.0.0.1:{}/d/{token}", self.port)
    }
}

fn server() -> Option<&'static Arc<Server>> {
    static SERVER: OnceLock<Option<Arc<Server>>> = OnceLock::new();
    SERVER
        .get_or_init(|| {
            let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
            let port = listener.local_addr().ok()?.port();
            let server = Arc::new(Server {
                port,
                deliveries: Mutex::new(HashMap::new()),
                next_token: AtomicU64::new(1),
            });
            let accepting = server.clone();
            std::thread::Builder::new()
                .name("yttv-delivery".into())
                .spawn(move || {
                    for stream in listener.incoming() {
                        let Ok(stream) = stream else { continue };
                        let server = accepting.clone();
                        std::thread::spawn(move || {
                            let _ = handle(stream, &server);
                        });
                    }
                })
                .ok()?;
            Some(server)
        })
        .as_ref()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Registers a playback with the origin and returns the address a player opens, its quality
/// hints and when the origin forgets it. `None` when the playback has no separate MP4 video
/// and audio streams to serve.
pub fn start(
    playback: &Playback,
    resolve: bool,
    av1: bool,
) -> Option<(String, Option<i64>, Option<f64>, u64)> {
    if playback.is_live || playback.duration_seconds.is_none_or(|seconds| seconds <= 0.0) {
        return None;
    }
    let challenged = !playback.challenges().is_empty();
    // A challenged answer's streams are known only after it resolves; the origin's background
    // thread resolves it while the player opens the master. An answer with no eligible stream
    // (a progressive fallback, or only WebM/DRM/broken ranges) is left to its own manifest:
    // before resolve, a challenged answer's eligibility is its candidates' metadata.
    let eligible = if challenged {
        has_candidates(playback, av1)
    } else {
        choose_streams(playback, av1).is_some()
    };
    if !eligible {
        return None;
    }
    if challenged && !resolve {
        return None;
    }
    let server = server()?;
    let token = format!(
        "{:x}{:x}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        server.next_token.fetch_add(1, Ordering::Relaxed)
    );
    let expires_at = delivery_expiry(playback);
    // The ladder is cached only when its addresses are already final: a challenged answer's
    // raw addresses still carry `n`/signature and must not be served before `resolve` solves
    // them. The hints come from the same selection either way.
    let ladder = choose_streams(playback, av1);
    let cached = if challenged { None } else { ladder.clone() };
    let now = now_secs();
    let delivery = Arc::new(Delivery {
        playback: playback.clone(),
        resolve,
        streams: Mutex::new(cached.map(|(video, audio)| Arc::new(Streams { video, audio }))),
        fragments: Mutex::new(HashMap::new()),
        expires_at,
        source_expires_at: playback.expires_at,
        last_used: Mutex::new(now),
        av1,
    });
    {
        let mut deliveries = server.deliveries.lock().ok()?;
        // A delivery is forgotten only once it is past its minimum lifetime, past its source
        // media's expiry, or idle for the whole idle lifetime; a new start never evicts one
        // that is still being used.
        deliveries.retain(|_, item| item.is_alive(now));
        deliveries.insert(token.clone(), delivery.clone());
    }
    // Resolve a challenged answer in the background so the player's first playlist request
    // joins that resolution instead of paying the solve.
    if challenged {
        let prefetch = delivery.clone();
        std::thread::spawn(move || {
            let _ = prefetch.streams();
        });
    }
    let (max_height, max_fps) = ladder
        .as_ref()
        .and_then(|(video, _)| {
            video.first().map(|top| {
                (
                    top.height,
                    video
                        .iter()
                        .filter(|stream| stream.height == top.height)
                        .filter_map(|stream| stream.fps)
                        .fold(None, |best: Option<f64>, fps| {
                            Some(best.map_or(fps, |best| best.max(fps)))
                        }),
                )
            })
        })
        .unwrap_or((None, None));
    Some((
        format!("{}/master.m3u8", server.base(&token)),
        max_height,
        max_fps,
        expires_at,
    ))
}

/// The state of one delivery address: whether the origin still serves it and when it forgets
/// it.
pub fn status(url: &str) -> (bool, Option<u64>) {
    let Some(server) = server() else {
        return (false, None);
    };
    let Some(token) = token_of(url) else {
        return (false, None);
    };
    let delivery = server
        .deliveries
        .lock()
        .ok()
        .and_then(|deliveries| deliveries.get(token).cloned());
    match delivery {
        Some(delivery) => {
            let now = now_secs();
            (delivery.is_alive(now), Some(delivery.expires_at))
        }
        None => (false, None),
    }
}

/// Whether an address names a delivery on the core's loopback origin.
pub fn is_delivery_url(url: &str) -> bool {
    token_of(url).is_some()
}

/// The first video rendition's resolved source address and itag for a delivery address: the
/// media a player would actually receive, for `probe` to check instead of the loopback.
pub fn source_asset(manifest_url: &str) -> Option<(Option<String>, String)> {
    let server = server()?;
    let token = token_of(manifest_url)?;
    let delivery = server
        .deliveries
        .lock()
        .ok()
        .and_then(|deliveries| deliveries.get(token).cloned())?;
    let streams = delivery.streams()?;
    let stream = streams.video.first()?;
    Some(((!stream.itag.is_empty()).then(|| stream.itag.clone()), stream.url.clone()))
}

/// The delivery token in an origin address, when the address names one.
fn token_of(url: &str) -> Option<&str> {
    let rest = url.split_once("/d/")?.1;
    let token = rest.split('/').next()?;
    (!token.is_empty()).then_some(token)
}

/// Points a player answer at the delivery: `delivery_manifest_url`, the quality hints and
/// `delivery_expires_at` at the top level, and `streamingData.hlsManifestUrl` and
/// `playback.hls_manifest_url` name the origin's master, so a host that plays the answer's
/// manifest gets the fast path without choosing it. YouTube's own manifest stays as
/// `source_hls_manifest_url` on the typed playback. A playback the origin cannot serve (a live
/// stream, no separate MP4 streams, no complete pair) is left as it was.
pub fn attach(answer: &mut serde_json::Value, av1: bool) {
    let Some(playback) = answer
        .get("playback")
        .cloned()
        .and_then(|value| serde_json::from_value::<Playback>(value).ok())
    else {
        return;
    };
    let Some((url, max_height, max_fps, expires_at)) = start(&playback, true, av1) else {
        return;
    };
    let Some(object) = answer.as_object_mut() else {
        return;
    };
    object.insert(
        "delivery_manifest_url".into(),
        serde_json::Value::String(url.clone()),
    );
    object.insert("delivery_max_height".into(), serde_json::json!(max_height));
    object.insert("delivery_max_fps".into(), serde_json::json!(max_fps));
    object.insert("delivery_expires_at".into(), serde_json::json!(expires_at));
    object.insert("delivery_av1".into(), serde_json::json!(av1));
    if let Some(streaming) = object
        .get_mut("streamingData")
        .and_then(|value| value.as_object_mut())
    {
        streaming.insert(
            "hlsManifestUrl".into(),
            serde_json::Value::String(url.clone()),
        );
    }
    if let Some(inner) = object
        .get_mut("playback")
        .and_then(|value| value.as_object_mut())
    {
        let original = inner
            .get("hls_manifest_url")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        if !original.is_null() {
            inner.insert("source_hls_manifest_url".into(), original);
        }
        inner.insert("hls_manifest_url".into(), serde_json::Value::String(url));
    }
}

fn handle(mut stream: TcpStream, server: &Arc<Server>) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    while buffer.len() < 64 * 1024 {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buffer);
    let mut lines = text.split("\r\n");
    let Some(request) = lines.next() else {
        return Ok(());
    };
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let path = target.split('?').next().unwrap_or("/");
    let reply = if method != "GET" {
        Reply::text(405, "Method Not Allowed", "text/plain", b"")
    } else {
        route(server, path)
    };
    write_reply(&mut stream, reply)
}

struct Reply {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Reply {
    fn text(status: u16, reason: &'static str, content_type: &'static str, body: &[u8]) -> Self {
        Self {
            status,
            reason,
            content_type,
            body: body.to_vec(),
        }
    }
}

fn write_reply(stream: &mut TcpStream, reply: Reply) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
        reply.status,
        reply.reason,
        reply.content_type,
        reply.body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&reply.body)?;
    stream.flush()
}

fn route(server: &Arc<Server>, path: &str) -> Reply {
    let Some(rest) = path.strip_prefix("/d/") else {
        return Reply::text(404, "Not Found", "text/plain", b"");
    };
    let Some((token, resource)) = rest.split_once('/') else {
        return Reply::text(404, "Not Found", "text/plain", b"");
    };
    let delivery = server
        .deliveries
        .lock()
        .ok()
        .and_then(|deliveries| deliveries.get(token).cloned());
    let Some(delivery) = delivery else {
        return Reply::text(404, "Not Found", "text/plain", b"");
    };
    let now = now_secs();
    if !delivery.is_alive(now) {
        return Reply::text(410, "Gone", "text/plain", b"");
    }
    delivery.touch(now);
    let Some(streams) = delivery.streams() else {
        return Reply::text(503, "Service Unavailable", "text/plain", b"");
    };
    let base = server.base(token);
    let duration = delivery.playback.duration_seconds.unwrap_or(1.0).max(1.0);
    let playlist = "application/vnd.apple.mpegurl";
    if resource == "master.m3u8" {
        let text = master_playlist(&streams, &base);
        return Reply::text(200, "OK", playlist, text.as_bytes());
    }
    if let Some(index) = resource
        .strip_prefix('a')
        .and_then(|name| name.strip_suffix(".m3u8"))
        .and_then(|index| index.parse::<usize>().ok())
    {
        let Some(stream) = streams.audio.get(index) else {
            return Reply::text(404, "Not Found", "text/plain", b"");
        };
        let fragments = delivery.fragments(stream);
        let text = media_playlist(stream, fragments.as_deref().map(|f| f.as_slice()), duration);
        return Reply::text(200, "OK", playlist, text.as_bytes());
    }
    if let Some(itag) = resource.strip_prefix('v').and_then(|name| name.strip_suffix(".m3u8")) {
        let Some(stream) = streams.video.iter().find(|stream| stream.itag == itag) else {
            return Reply::text(404, "Not Found", "text/plain", b"");
        };
        let fragments = delivery.fragments(stream);
        let text = media_playlist(stream, fragments.as_deref().map(|f| f.as_slice()), duration);
        return Reply::text(200, "OK", playlist, text.as_bytes());
    }
    Reply::text(404, "Not Found", "text/plain", b"")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(
        itag: &str,
        content: &str,
        mime: &str,
        height: Option<i64>,
        url: &str,
    ) -> crate::innertube::StreamFormat {
        serde_json::from_value(serde_json::json!({
            "itag": itag,
            "content": content,
            "mime_type": mime,
            "url": url,
            "height": height,
            "width": height.map(|h| h * 16 / 9),
            "fps": 30.0,
            "bitrate": 1_000_000,
            "init_range": "0-699",
            "index_range": "700-1699",
            "content_length": 10_000_000,
            "codecs": mime.split("codecs=\"").nth(1).and_then(|rest| rest.split('"').next()),
        }))
        .unwrap()
    }

    fn playback_of(formats: Vec<crate::innertube::StreamFormat>) -> Playback {
        serde_json::from_value(serde_json::json!({
            "video_id": "v1",
            "duration_seconds": 600.0,
            "formats": formats,
        }))
        .unwrap()
    }

    #[test]
    fn the_ladder_is_height_first_with_avc_as_the_tie_break_and_skips_webm() {
        let playback = playback_of(vec![
            format("313", "video_only", "video/webm; codecs=\"vp9\"", Some(2160), "https://x/313"),
            format("401", "video_only", "video/mp4; codecs=\"av01.0.12M.08\"", Some(2160), "https://x/401"),
            format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", Some(1080), "https://x/137"),
            format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", None, "https://x/140"),
        ]);
        let (video, audio) = choose_streams(&playback, true).expect("streams");
        assert_eq!(
            video.iter().map(|s| s.itag.as_str()).collect::<Vec<_>>(),
            vec!["401", "137"]
        );
        assert_eq!(audio.len(), 1);
        assert_eq!(audio[0].itag, "140");
    }

    #[test]
    fn a_player_without_av1_decode_gets_an_avc_ladder_and_avc_hints() {
        let playback = playback_of(vec![
            format("401", "video_only", "video/mp4; codecs=\"av01.0.12M.08\"", Some(2160), "https://x/401"),
            format("399", "video_only", "video/mp4; codecs=\"av01.0.08M.08\"", Some(1080), "https://x/399"),
            format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", Some(1080), "https://x/137"),
            format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", None, "https://x/140"),
        ]);
        // With AV1: the AV1 2160p rendition is the top; at 1080p AVC wins the height tie.
        let (video, _) = choose_streams(&playback, true).expect("streams");
        assert_eq!(video.iter().map(|s| s.itag.as_str()).collect::<Vec<_>>(), vec!["401", "137", "399"]);
        // Without AV1: every AV1 rendition is left out; AVC 1080p is the top.
        let (video, _) = choose_streams(&playback, false).expect("streams");
        assert_eq!(video.iter().map(|s| s.itag.as_str()).collect::<Vec<_>>(), vec!["137"]);
        let (_, max_height, _, _) = start(&playback, true, false).expect("delivery");
        assert_eq!(max_height, Some(1080));
        // The answer's own formats are not touched by the capability.
        assert_eq!(playback.formats.len(), 4);
    }

    #[test]
    fn every_audio_track_is_a_rendition_of_the_group() {
        let mut german = format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", None, "https://x/140de");
        german.audio_track = Some(serde_json::from_value(serde_json::json!({
            "id": "de.4", "language_code": "de", "label": "German", "is_default": false,
        })).unwrap());
        let mut english = format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", None, "https://x/140en");
        english.audio_track = Some(serde_json::from_value(serde_json::json!({
            "id": "en.4", "language_code": "en", "label": "English", "is_default": true,
        })).unwrap());
        let video = format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", Some(1080), "https://x/137");
        let playback = playback_of(vec![video, german, english]);
        let (video, audio) = choose_streams(&playback, true).expect("streams");
        assert_eq!(audio.len(), 2);
        assert_eq!(audio[0].language, "en", "the default track is first");
        assert_eq!(audio[1].language, "de");
        let master = master_playlist(&Streams { video, audio }, "http://o");
        assert!(master.contains("NAME=\"English\""), "{master}");
        assert!(master.contains("NAME=\"German\""), "{master}");
        assert!(master.contains("URI=\"http://o/a0.m3u8\""));
        assert!(master.contains("URI=\"http://o/a1.m3u8\""));
        assert!(master.contains("AUDIO=\"audio\""));
        // The default track is the only DEFAULT=YES and both tracks autoselect.
        assert_eq!(master.matches("DEFAULT=YES").count(), 1);
        assert_eq!(master.matches("AUTOSELECT=YES").count(), 2);
    }

    #[test]
    fn a_media_playlist_is_one_byte_range_of_the_streams_own_address() {
        let stream = Stream {
            itag: "137".into(),
            url: "https://v.example/137".into(),
            init_start: 0,
            init_end: 699,
            index_start: 700,
            index_end: 1699,
            content_length: 10_000_000,
            codecs: "avc1.640028".into(),
            width: Some(1920),
            height: Some(1080),
            fps: Some(30.0),
            bitrate: Some(1_000_000),
            label: String::new(),
            language: String::new(),
            is_default: false,
            is_original: false,
            is_dubbed: false,
            is_drc: false,
        };
        let text = media_playlist(&stream, None, 600.0);
        assert!(text.contains("#EXT-X-MAP:URI=\"https://v.example/137\",BYTERANGE=\"700@0\""), "{text}");
        assert!(text.contains("#EXT-X-BYTERANGE:9998300@1700"), "{text}");
        assert!(text.contains("#EXT-X-TARGETDURATION:600"));
    }

    #[test]
    fn attach_points_the_answer_at_the_origin_with_hints_and_expiry() {
        let mut answer = serde_json::json!({
            "playback": {
                "video_id": "v1",
                "duration_seconds": 600.0,
                "formats": [
                    format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", Some(1080), "https://x/137"),
                    format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", None, "https://x/140"),
                ],
                "hls_manifest_url": "https://manifest.example/master.m3u8",
                "expires_at": 4_000_000_000u64,
            },
            "streamingData": {"hlsManifestUrl": "https://manifest.example/master.m3u8"},
        });
        attach(&mut answer, true);
        let url = answer["delivery_manifest_url"].as_str().expect("delivery url");
        assert!(url.starts_with("http://127.0.0.1:"), "{url}");
        assert_eq!(answer["delivery_max_height"], 1080);
        assert_eq!(answer["delivery_max_fps"], 30.0);
        // The expiry is the earlier of the source media expiry (4e9) and the origin's idle
        // lifetime from now, so it is the idle limit here.
        let expires_at = answer["delivery_expires_at"].as_u64().expect("expiry");
        assert!(expires_at > now_secs() && expires_at <= now_secs() + IDLE_LIFETIME.as_secs());
        assert_eq!(answer["streamingData"]["hlsManifestUrl"], url);
        assert_eq!(answer["playback"]["hls_manifest_url"], url);
        assert_eq!(
            answer["playback"]["source_hls_manifest_url"],
            "https://manifest.example/master.m3u8"
        );
        let (valid, found) = status(url);
        assert!(valid);
        assert_eq!(found, Some(expires_at));
        let (valid, expires_at) = status("http://127.0.0.1:1/d/nope/master.m3u8");
        assert!(!valid);
        assert_eq!(expires_at, None);
    }

    #[test]
    fn a_delivery_is_kept_for_its_announced_lifetime_and_while_it_is_in_use() {
        let playback = playback_of(vec![
            format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", Some(1080), "https://x/137"),
            format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", None, "https://x/140"),
        ]);
        let now = 1_000_000u64;
        let make = |expires_at: u64, source_expires_at: Option<u64>, last_used: u64| Delivery {
            playback: playback.clone(),
            resolve: false,
            streams: Mutex::new(None),
            fragments: Mutex::new(HashMap::new()),
            expires_at,
            source_expires_at,
            last_used: Mutex::new(last_used),
            av1: true,
        };
        // A VOD with a known source expiry is kept until then, however long the player goes
        // without a playlist request: its EXT-X-ENDLIST playlist plays direct media, and the
        // first quality/language switch can come 31+ minutes later.
        let delivery = make(now + 1800, Some(now + 86_400), now);
        assert!(delivery.is_alive(now));
        assert!(delivery.is_alive(now + 1799));
        assert!(delivery.is_alive(now + 1801));
        assert!(delivery.is_alive(now + 31 * 60));
        assert!(delivery.is_alive(now + 86_399));
        // Past the source media's expiry: never served.
        assert!(!delivery.is_alive(now + 86_400));
        // No source expiry in the answer: kept while used within the idle lifetime, and never
        // before the announced minimum.
        let unknown = make(now + 1800, None, now);
        assert!(unknown.is_alive(now + 1799));
        unknown.touch(now + 1799);
        assert!(unknown.is_alive(now + 1799 + 1799));
        assert!(!unknown.is_alive(now + 1799 + 1800));
        assert!(!unknown.is_alive(now + 10_000));
    }

    #[test]
    fn a_stream_needs_a_real_http_address_ordered_ranges_and_media_after_the_index() {
        let good = format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", Some(1080), "https://stream.example/v.mp4");
        assert!(stream_of(&good, "https://stream.example/v.mp4").is_some());
        for url in ["file:///tmp/missing.mp4", "relative/v.mp4", "invalid://host/v.mp4", ""] {
            assert!(stream_of(&good, url).is_none(), "{url} should be skipped");
        }
        // The index must start after the init (init 0-699, so 699 is still inside it).
        let mut overlap = good.clone();
        overlap.index_range = Some("699-1200".into());
        assert!(stream_of(&overlap, "https://stream.example/v.mp4").is_none());
        let mut overlap2 = good.clone();
        overlap2.index_range = Some("600-1200".into());
        assert!(stream_of(&overlap2, "https://stream.example/v.mp4").is_none());
        let mut ordered = good.clone();
        ordered.index_range = Some("700-1200".into());
        assert!(stream_of(&ordered, "https://stream.example/v.mp4").is_some());
        // There must be at least one media byte after the index (index ends at 1200).
        let mut no_media = good.clone();
        no_media.index_range = Some("700-1200".into());
        no_media.content_length = Some(1201);
        assert!(stream_of(&no_media, "https://stream.example/v.mp4").is_none());
        let mut one_byte = good.clone();
        one_byte.index_range = Some("700-1200".into());
        one_byte.content_length = Some(1202);
        assert!(stream_of(&one_byte, "https://stream.example/v.mp4").is_some());
    }

    #[test]
    fn attach_leaves_an_answer_with_no_complete_pair_untouched() {
        let good_video = format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", Some(1080), "https://x/137");
        let good_audio = format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", None, "https://x/140");
        let mut broken_audio = good_audio.clone();
        broken_audio.url = Some("relative/audio".into());
        let mut answer = serde_json::json!({
            "playback": {
                "video_id": "v1",
                "duration_seconds": 600.0,
                "formats": [good_video, broken_audio],
                "hls_manifest_url": "https://manifest.example/master.m3u8",
            },
            "streamingData": {"hlsManifestUrl": "https://manifest.example/master.m3u8"},
        });
        attach(&mut answer, true);
        assert!(answer.get("delivery_manifest_url").is_none());
        assert_eq!(answer["playback"]["hls_manifest_url"], "https://manifest.example/master.m3u8");
        assert!(answer["playback"].get("source_hls_manifest_url").is_none());
    }
}
