//! The media delivery path: one address a player opens, served from the core's own loopback
//! origin.
//!
//! YouTube hands the TV client separate video and audio streams and an HLS manifest whose master
//! makes a player pick a low rendition first. The core instead muxes the chosen video stream and
//! the default audio stream into one fragmented MP4 and serves an HLS playlist for it from a
//! loopback origin, so a player opens the top quality from its first frame with no master
//! playlist hop and no separate audio playlist. Segments are fetched from the streams' own
//! addresses as the player asks for them.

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

/// How long an unused delivery stays registered before the origin forgets it.
const IDLE_LIFETIME: Duration = Duration::from_secs(30 * 60);
/// How many deliveries the origin keeps; the oldest is dropped first.
const MAX_DELIVERIES: usize = 16;
/// How long one range request to a stream may take.
const RANGE_TIMEOUT: Duration = Duration::from_secs(8);
/// How long a `403` or `429` on a freshly issued stream address is retried before it counts
/// as refused, and the pause between attempts.
const RANGE_RETRY: Duration = Duration::from_secs(20);
const RANGE_PAUSE: Duration = Duration::from_millis(150);

/// One stream the origin can serve: its address, byte ranges and the fragments its index names.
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
    /// Higher is preferred: the declared default track, the original, non-dubbed, non-DRC,
    /// then bitrate.
    audio_rank: (bool, bool, bool, bool, i64),
}

struct Fragment {
    start: u64,
    length: u64,
    duration: f64,
}

/// The resolved rendition ladder and default audio of one delivery.
struct Streams {
    video: Vec<Stream>,
    audio: Stream,
}

/// One delivery: the playback it serves (resolved on first use when its addresses still carry
/// a challenge), the chosen streams and what was fetched.
struct Delivery {
    playback: Playback,
    /// Whether the playback's `n`/signature challenges still need solving before its addresses
    /// serve. An answer from `player` carries them raw; an already-resolved playback does not.
    resolve: bool,
    streams: Mutex<Option<Arc<Streams>>>,
    created: Instant,
    last_used: Mutex<Instant>,
    /// Fragment tables by itag, fetched from the stream's `indexRange` on first use.
    fragments: Mutex<HashMap<String, Arc<Vec<Fragment>>>>,
    /// The muxed initialisation segment, built on first use.
    init: Mutex<Option<Arc<Vec<u8>>>>,
    /// Muxed segments already fetched, by `(video itag, fragment index)`.
    segments: Mutex<HashMap<(String, usize), Arc<Vec<u8>>>>,
}

impl Delivery {
    fn touch(&self) {
        if let Ok(mut last) = self.last_used.lock() {
            *last = Instant::now();
        }
    }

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
        let (video, audio, _) = choose_streams(&playback)?;
        let streams = Arc::new(Streams { video, audio });
        if let Ok(mut slot) = self.streams.lock() {
            *slot = Some(streams.clone());
        }
        Some(streams)
    }

    fn fragments(&self, stream: &Stream) -> Option<Arc<Vec<Fragment>>> {
        if let Some(found) = self
            .fragments
            .lock()
            .ok()
            .and_then(|cache| cache.get(&stream.itag).cloned())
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
            cache.insert(stream.itag.clone(), fragments.clone());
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

    fn video_stream(&self, streams: &Streams, itag: &str) -> Option<Stream> {
        streams.video.iter().find(|stream| stream.itag == itag).cloned()
    }
}

/// The master a player opens: every muxed rendition, best first so the first frame is the
/// tallest the video offers.
fn master_playlist(streams: &Streams, base: &str) -> String {
    let mut text = String::from("#EXTM3U\n#EXT-X-VERSION:7\n");
    for stream in &streams.video {
        let mut attributes = vec![format!(
            "BANDWIDTH={}",
            stream.bitrate.unwrap_or(0) + streams.audio.bitrate.unwrap_or(0)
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
            stream.codecs, streams.audio.codecs
        ));
        text.push_str(&format!(
            "#EXT-X-STREAM-INF:{}\n{base}/v{}.m3u8\n",
            attributes.join(","),
            stream.itag
        ));
    }
    text
}

/// One media playlist for a muxed rendition. Segment `i` carries video fragment `i` (when the
/// video has one) followed by audio fragment `i` (when the audio has one); each track's
/// fragments keep their own timestamps, so a shorter track simply ends while the other goes on.
fn media_playlist(
    video: &Stream,
    video_fragments: &[Fragment],
    audio_fragments: &[Fragment],
    base: &str,
) -> String {
    let count = video_fragments.len().max(audio_fragments.len());
    let mut target = 1.0f64;
    let mut body = String::new();
    for index in 0..count {
        let duration = video_fragments
            .get(index)
            .map(|fragment| fragment.duration)
            .or_else(|| audio_fragments.get(index).map(|fragment| fragment.duration))
            .unwrap_or(1.0);
        target = target.max(duration);
        body.push_str(&format!(
            "#EXTINF:{duration:.3},\n{base}/s/{}/{index}\n",
            video.itag
        ));
    }
    format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MAP:URI=\"{base}/init/{}\"\n{body}#EXT-X-ENDLIST\n",
        target.ceil().max(1.0) as i64,
        video.itag
    )
}

/// Builds the muxed initialisation segment: the video's `ftyp` and `moov`, with the audio
/// stream's track appended as track 2 and a `trex` for it in `mvex`.
fn muxed_init(video_init: &[u8], audio_init: &[u8]) -> Option<Vec<u8>> {
    let ftyp = top_box(video_init, b"ftyp")?;
    let video_moov = top_box(video_init, b"moov")?;
    let audio_moov = top_box(audio_init, b"moov")?;
    let video_trak = child_box(video_moov, b"trak")?;
    let audio_trak = child_box(audio_moov, b"trak")?;
    let video_mvex = child_box(video_moov, b"mvex")?;
    let audio_trex = child_box(audio_moov, b"mvex").and_then(|mvex| child_box(mvex, b"trex"));
    // The audio track is renumbered to 2 so it does not collide with the video track.
    let audio_trak = patch_tkhd_track_id(audio_trak, 2);
    let audio_trex = match audio_trex {
        Some(trex) => patch_trex_track_id(trex, 2),
        None => default_trex(2),
    };
    // The video's `mvex` keeps its own `trex`; the audio's follows it.
    let mvex = append_box(video_mvex, &audio_trex);
    let mut moov_body = Vec::new();
    let mut cursor = 8;
    let mut wrote_mvex = false;
    while cursor + 8 <= video_moov.len() {
        let size = be_u32(&video_moov[cursor..]) as usize;
        if size < 8 || cursor + size > video_moov.len() {
            break;
        }
        let kind = &video_moov[cursor + 4..cursor + 8];
        if kind == b"trak" {
            if !wrote_mvex {
                moov_body.extend_from_slice(&mvex);
                wrote_mvex = true;
            }
            moov_body.extend_from_slice(video_trak);
        } else if kind == b"mvex" {
            if !wrote_mvex {
                moov_body.extend_from_slice(&mvex);
                wrote_mvex = true;
            }
        } else if kind == b"mvhd" {
            // `next_track_ID` names the track id a player assigns next; with the audio track
            // appended as track 2, it is 3.
            let mut mvhd = video_moov[cursor..cursor + size].to_vec();
            let version = mvhd[8];
            let field = 8 + if version == 1 { 108 } else { 96 };
            if field + 4 <= mvhd.len() {
                mvhd[field..field + 4].copy_from_slice(&3u32.to_be_bytes());
            }
            moov_body.extend_from_slice(&mvhd);
        } else {
            moov_body.extend_from_slice(&video_moov[cursor..cursor + size]);
        }
        cursor += size;
    }
    if !wrote_mvex {
        moov_body.extend_from_slice(&mvex);
    }
    moov_body.extend_from_slice(&audio_trak);
    let mut out = Vec::with_capacity(ftyp.len() + 8 + moov_body.len());
    out.extend_from_slice(ftyp);
    out.extend_from_slice(&be_box(b"moov", &moov_body));
    Some(out)
}

/// A media fragment of the muxed stream: the video fragment as served, then the audio
/// fragment with its track id rewritten to 2.
fn muxed_segment(video: &[u8], audio: &[u8]) -> Vec<u8> {
    let audio = patch_moof_track_id(audio, 2);
    let mut out = Vec::with_capacity(video.len() + audio.len());
    out.extend_from_slice(video);
    out.extend_from_slice(&audio);
    out
}

/// Rewrites the `tfhd` track id inside a fragment's `moof`.
fn patch_moof_track_id(fragment: &[u8], track_id: u32) -> Vec<u8> {
    let mut out = fragment.to_vec();
    let Some(moof) = top_box(&out, b"moof") else {
        return out;
    };
    let Some(traf) = child_box(moof, b"traf") else {
        return out;
    };
    let Some(tfhd) = child_box(traf, b"tfhd") else {
        return out;
    };
    // `tfhd` payload: version/flags (4), track_ID (4).
    if tfhd.len() >= 16 {
        let offset = box_offset(&out, tfhd) + 12;
        out[offset..offset + 4].copy_from_slice(&track_id.to_be_bytes());
    }
    out
}

fn patch_tkhd_track_id(trak: &[u8], track_id: u32) -> Vec<u8> {
    let mut out = trak.to_vec();
    let Some(tkhd) = child_box(&out, b"tkhd") else {
        return out;
    };
    let version = out[box_offset(&out, tkhd) + 8];
    let field = box_offset(&out, tkhd) + 8 + if version == 1 { 20 } else { 12 };
    if field + 4 <= out.len() {
        out[field..field + 4].copy_from_slice(&track_id.to_be_bytes());
    }
    out
}

fn patch_trex_track_id(trex: &[u8], track_id: u32) -> Vec<u8> {
    let mut out = trex.to_vec();
    if out.len() >= 16 {
        out[12..16].copy_from_slice(&track_id.to_be_bytes());
    }
    out
}

fn default_trex(track_id: u32) -> Vec<u8> {
    let mut body = Vec::with_capacity(24);
    body.extend_from_slice(&0u32.to_be_bytes()); // version/flags
    body.extend_from_slice(&track_id.to_be_bytes());
    body.extend_from_slice(&1u32.to_be_bytes()); // default sample description index
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(&0u32.to_be_bytes());
    be_box(b"trex", &body)
}

fn be_u32(bytes: &[u8]) -> u32 {
    if bytes.len() < 4 {
        return 0;
    }
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn be_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn append_box(parent: &[u8], child: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    if parent.len() >= 8 {
        body.extend_from_slice(&parent[8..]);
    }
    body.extend_from_slice(child);
    let kind: &[u8; 4] = parent
        .get(4..8)
        .and_then(|kind| kind.try_into().ok())
        .unwrap_or(b"mvex");
    be_box(kind, &body)
}

/// The byte offset of a box slice inside the buffer it came from.
fn box_offset(buffer: &[u8], box_slice: &[u8]) -> usize {
    let start = box_slice.as_ptr() as usize;
    let base = buffer.as_ptr() as usize;
    if start >= base && start <= base + buffer.len() {
        start - base
    } else {
        0
    }
}

fn top_box<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    let mut offset = 0usize;
    while offset + 8 <= data.len() {
        let size = be_u32(&data[offset..]) as usize;
        if size < 8 || offset + size > data.len() {
            return None;
        }
        if &data[offset + 4..offset + 8] == kind {
            return Some(&data[offset..offset + size]);
        }
        offset += size;
    }
    None
}

fn child_box<'a>(parent: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    if parent.len() < 8 {
        return None;
    }
    top_box(&parent[8..], kind)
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

/// The streams a playback can deliver as one muxed stream, best first, so the first frame is
/// the best the video offers. Also returns whether the top muxed rendition is the video's own
/// top quality (so a player can open its media playlist directly without lowering quality).
fn choose_streams(playback: &Playback) -> Option<(Vec<Stream>, Stream, bool)> {
    let overall_top = playback
        .formats
        .iter()
        .filter(|format| format.content == "video_only" && format.drm_families.is_empty())
        .filter_map(|format| format.height)
        .max()
        .unwrap_or(0);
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
            video.push(stream);
        } else if format.content == "audio_only" {
            audio.push(stream);
        }
    }
    // Highest quality first, and AVC ahead of AV1/HEVC at the same height: every Apple
    // player decodes AVC, while AV1 and HEVC are device-dependent. One entry per height and
    // codec family, so the master is a ladder.
    video.sort_by(|left, right| {
        (codec_rank(&left.codecs), right.height.unwrap_or(0), right.fps.unwrap_or(0.0), right.bitrate.unwrap_or(0))
            .partial_cmp(&(codec_rank(&right.codecs), left.height.unwrap_or(0), left.fps.unwrap_or(0.0), left.bitrate.unwrap_or(0)))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut seen = BTreeSet::new();
    video.retain(|stream| {
        seen.insert((
            stream.height.unwrap_or(0),
            stream.codecs.split('.').next().unwrap_or("").to_string(),
        ))
    });
    audio.sort_by(|left, right| right.audio_rank.cmp(&left.audio_rank));
    let audio = audio.into_iter().next()?;
    if video.is_empty() {
        return None;
    }
    let top = video.first()?;
    // AVC decodes on every Apple platform; AV1 and HEVC do not. The direct media playlist is
    // only used when its top rendition is AVC and reaches the video's own top height, so the
    // first frame is never a lower quality than the player would otherwise reach.
    let top_is_top_quality = top.codecs.starts_with("avc1") || top.codecs.starts_with("avc3");
    let top_is_top_quality = top_is_top_quality && top.height.unwrap_or(0) >= overall_top;
    Some((video, audio, top_is_top_quality))
}

fn stream_of(format: &crate::innertube::StreamFormat, url: &str) -> Option<Stream> {
    // Only fragmented MP4 can be muxed and served as byte ranges: WebM (VP9) is not.
    if !format.mime_type.starts_with("video/mp4") && !format.mime_type.starts_with("audio/mp4") {
        return None;
    }
    let (init_start, init_end) = range(&format.init_range)?;
    let (index_start, index_end) = range(&format.index_range)?;
    let content_length = format.content_length.filter(|length| *length > 0)? as u64;
    if init_end >= content_length || index_end >= content_length || index_end < init_end {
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
    let audio_rank = (
        track.is_some_and(|track| track.is_default),
        track.is_some_and(|track| track.is_original),
        !track.is_some_and(|track| track.is_dubbed),
        !format.is_drc,
        format.bitrate.unwrap_or(0),
    );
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
        audio_rank,
    })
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

/// Registers a playback with the origin and returns the one manifest address a player opens.
/// `None` when the playback has no separate video and audio streams to mux.
pub fn start(playback: &Playback, resolve: bool) -> Option<String> {
    if playback.is_live || playback.duration_seconds.is_none_or(|seconds| seconds <= 0.0) {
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
    let delivery = Arc::new(Delivery {
        playback: playback.clone(),
        resolve,
        streams: Mutex::new(None),
        created: Instant::now(),
        last_used: Mutex::new(Instant::now()),
        fragments: Mutex::new(HashMap::new()),
        init: Mutex::new(None),
        segments: Mutex::new(HashMap::new()),
    });
    {
        let mut deliveries = server.deliveries.lock().ok()?;
        let now = Instant::now();
        deliveries.retain(|_, item| {
            now.duration_since(item.created) < IDLE_LIFETIME
                && now.duration_since(*item.last_used.lock().unwrap_or_else(|p| p.into_inner()))
                    < IDLE_LIFETIME
        });
        while deliveries.len() >= MAX_DELIVERIES {
            let Some(oldest) = deliveries
                .iter()
                .min_by_key(|(_, item)| item.created)
                .map(|(token, _)| token.clone())
            else {
                break;
            };
            deliveries.remove(&oldest);
        }
        deliveries.insert(token.clone(), delivery.clone());
    }
    // Resolve (when needed) and fetch the top rendition's index, the muxed initialisation
    // segment and the first muxed segment while the player opens the playlist.
    let prefetch = delivery.clone();
    std::thread::spawn(move || {
        let Some(streams) = prefetch.streams() else {
            return;
        };
        let Some(top) = streams.video.first().cloned() else {
            return;
        };
        // The video index and the audio index are independent ranges; fetch both at once so a
        // fresh answer that refuses both for a few seconds waits once, not twice.
        let audio_stream = streams.audio.clone();
        let audio_delivery = prefetch.clone();
        let audio_index = std::thread::spawn(move || audio_delivery.fragments(&audio_stream));
        let _ = prefetch.fragments(&top);
        let _ = audio_index.join();
        let audio_stream = streams.audio.clone();
        let audio_delivery = prefetch.clone();
        let audio_init = std::thread::spawn(move || {
            audio_delivery.range(&audio_stream, audio_stream.init_start, audio_stream.init_end)
        });
        let video_init = prefetch.range(&top, top.init_start, top.init_end);
        if let (Ok(video_init), Ok(Ok(audio_init))) = (video_init, audio_init.join()) {
            if let Some(init) = muxed_init(&video_init, &audio_init) {
                if let Ok(mut slot) = prefetch.init.lock() {
                    *slot = Some(Arc::new(init));
                }
            }
        }
        prefetch_segment(&prefetch, &streams.audio, &top, 0);
    });
    // The top rendition's own media playlist when it is the video's top quality (AVC), so the
    // player makes no master hop and its first frame is the best the video offers; otherwise
    // the master, whose ladder lets the player pick. A challenged answer may turn out to
    // qualify only after it resolves, so it opens the master (the first entry is the same
    // top rendition).
    let top_is_top_quality = choose_streams(playback).map(|(_, _, top)| top) == Some(true);
    match top_is_top_quality.then(|| choose_streams(playback)).flatten() {
        Some((video, _, _)) if video.first().is_some() => {
            Some(format!("{}/v{}.m3u8", server.base(&token), video[0].itag))
        }
        _ => Some(format!("{}/master.m3u8", server.base(&token))),
    }
}

/// Fetches one muxed segment into the cache so a player's first request answers at once.
fn prefetch_segment(delivery: &Arc<Delivery>, audio: &Stream, video: &Stream, index: usize) {
    let (Some(video_fragments), Some(audio_fragments)) = (
        delivery.fragments(video),
        delivery.fragments(audio),
    ) else {
        return;
    };
    let video_range = video_fragments
        .get(index)
        .map(|fragment| (fragment.start, fragment.length));
    let audio_range = audio_fragments
        .get(index)
        .map(|fragment| (fragment.start, fragment.length));
    let (Some(video_range), Some(audio_range)) = (video_range, audio_range) else {
        return;
    };
    let audio_stream = audio.clone();
    let audio_delivery = delivery.clone();
    let handle = std::thread::spawn(move || {
        audio_delivery
            .range(&audio_stream, audio_range.0, audio_range.0 + audio_range.1 - 1)
            .ok()
    });
    let video_bytes = delivery
        .range(video, video_range.0, video_range.0 + video_range.1 - 1)
        .ok();
    let audio_bytes = handle.join().ok().flatten();
    if let (Some(video_bytes), Some(audio_bytes)) = (video_bytes, audio_bytes) {
        let segment = Arc::new(muxed_segment(&video_bytes, &audio_bytes));
        if let Ok(mut cache) = delivery.segments.lock() {
            cache.insert((video.itag.clone(), index), segment);
        }
    }
}

/// The muxed initialisation segment for a rendition, fetched and built once and kept.
fn init_for(delivery: &Delivery, audio: &Stream, video: &Stream) -> Option<Arc<Vec<u8>>> {
    if let Some(found) = delivery.init.lock().ok().and_then(|slot| slot.clone()) {
        return Some(found);
    }
    let video_init = delivery
        .range(video, video.init_start, video.init_end)
        .ok()?;
    let audio_init = delivery
        .range(audio, audio.init_start, audio.init_end)
        .ok()?;
    let init = Arc::new(muxed_init(&video_init, &audio_init)?);
    if let Ok(mut slot) = delivery.init.lock() {
        *slot = Some(init.clone());
    }
    Some(init)
}

/// Points a player answer at the delivery: `streamingData.hlsManifestUrl`, the typed
/// `playback.hls_manifest_url` and a top-level `delivery_manifest_url` all name the origin's
/// manifest, so a host that plays the answer's manifest gets the fast path without choosing it.
/// The original manifest stays as `source_hls_manifest_url` on the typed playback. A playback
/// the origin cannot mux (a live stream, no separate MP4 streams) is left as it was.
pub fn attach(answer: &mut serde_json::Value) {
    let Some(playback) = answer
        .get("playback")
        .cloned()
        .and_then(|value| serde_json::from_value::<Playback>(value).ok())
    else {
        return;
    };
    // Only a playback the origin can mux gets a delivery address; the streams resolve in the
    // origin's prefetch thread (instantly when the answer's addresses are already final),
    // never on the click.
    if choose_streams(&playback).is_none() {
        return;
    }
    let Some(url) = start(&playback, true) else {
        return;
    };
    let Some(object) = answer.as_object_mut() else {
        return;
    };
    object.insert(
        "delivery_manifest_url".into(),
        serde_json::Value::String(url.clone()),
    );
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
    let range = lines
        .find_map(|line| line.strip_prefix("Range:").or_else(|| line.strip_prefix("range:")))
        .and_then(|value| value.trim().strip_prefix("bytes="))
        .and_then(|value| value.split_once('-'))
        .and_then(|(start, end)| Some((start.parse::<u64>().ok()?, end.parse::<u64>().ok()?)));
    let path = target.split('?').next().unwrap_or("/");
    let reply = if method != "GET" {
        Reply::text(405, "Method Not Allowed", "text/plain", b"")
    } else {
        route(server, path, range)
    };
    write_reply(&mut stream, reply)
}

struct Reply {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    body: Vec<u8>,
    content_range: Option<String>,
}

impl Reply {
    fn text(status: u16, reason: &'static str, content_type: &'static str, body: &[u8]) -> Self {
        Self {
            status,
            reason,
            content_type,
            body: body.to_vec(),
            content_range: None,
        }
    }
}

fn write_reply(stream: &mut TcpStream, reply: Reply) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n",
        reply.status,
        reply.reason,
        reply.content_type,
        reply.body.len()
    );
    if let Some(content_range) = &reply.content_range {
        head.push_str(&format!("Content-Range: {content_range}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&reply.body)?;
    stream.flush()
}

fn route(server: &Arc<Server>, path: &str, range: Option<(u64, u64)>) -> Reply {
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
    delivery.touch();
    let base = server.base(token);
    if resource == "master.m3u8" {
        let Some(streams) = delivery.streams() else {
            return Reply::text(503, "Service Unavailable", "text/plain", b"");
        };
        let text = master_playlist(&streams, &base);
        return Reply::text(200, "OK", "application/vnd.apple.mpegurl", text.as_bytes());
    }
    let Some(streams) = delivery.streams() else {
        return Reply::text(503, "Service Unavailable", "text/plain", b"");
    };
    let audio = &streams.audio;
    if let Some(itag) = resource.strip_prefix('v').and_then(|name| name.strip_suffix(".m3u8")) {
        let Some(video) = delivery.video_stream(&streams, itag) else {
            return Reply::text(404, "Not Found", "text/plain", b"");
        };
        let audio_stream = audio.clone();
        let audio_delivery = delivery.clone();
        let audio_handle = std::thread::spawn(move || audio_delivery.fragments(&audio_stream));
        let video_fragments = delivery.fragments(&video);
        let audio_fragments = audio_handle.join().ok().flatten();
        let (video_fragments, audio_fragments) = match (video_fragments, audio_fragments) {
            (Some(video), Some(audio)) => (video, audio),
            _ => return Reply::text(502, "Bad Gateway", "text/plain", b""),
        };
        let text = media_playlist(&video, &video_fragments, &audio_fragments, &base);
        return Reply::text(200, "OK", "application/vnd.apple.mpegurl", text.as_bytes());
    }
    if let Some(itag) = resource.strip_prefix("init/") {
        let Some(video) = delivery.video_stream(&streams, itag) else {
            return Reply::text(404, "Not Found", "text/plain", b"");
        };
        return match init_for(&delivery, audio, &video) {
            Some(init) => reply_range(&init, range, "video/mp4"),
            None => Reply::text(502, "Bad Gateway", "text/plain", b""),
        };
    }
    if let Some(rest) = resource.strip_prefix("s/") {
        let Some((itag, index)) = rest.split_once('/') else {
            return Reply::text(404, "Not Found", "text/plain", b"");
        };
        let Some(video) = delivery.video_stream(&streams, itag) else {
            return Reply::text(404, "Not Found", "text/plain", b"");
        };
        let Ok(index) = index.parse::<usize>() else {
            return Reply::text(404, "Not Found", "text/plain", b"");
        };
        if let Some(cached) = delivery
            .segments
            .lock()
            .ok()
            .and_then(|cache| cache.get(&(video.itag.clone(), index)).cloned())
        {
            return reply_range(&cached, range, "video/mp4");
        }
        let (Some(video_fragments), Some(audio_fragments)) = (
            delivery.fragments(&video),
            delivery.fragments(audio),
        ) else {
            return Reply::text(502, "Bad Gateway", "text/plain", b"");
        };
        let video_range = video_fragments
            .get(index)
            .map(|fragment| (fragment.start, fragment.length));
        let audio_range = audio_fragments
            .get(index)
            .map(|fragment| (fragment.start, fragment.length));
        if video_range.is_none() && audio_range.is_none() {
            return Reply::text(404, "Not Found", "text/plain", b"");
        }
        let (video_bytes, audio_bytes) = match (video_range, audio_range) {
            (Some(video_range), Some(audio_range)) => {
                let audio_stream = audio.clone();
                let audio_delivery = delivery.clone();
                let handle = std::thread::spawn(move || {
                    audio_delivery
                        .range(&audio_stream, audio_range.0, audio_range.0 + audio_range.1 - 1)
                        .ok()
                });
                let video_bytes = delivery
                    .range(&video, video_range.0, video_range.0 + video_range.1 - 1)
                    .ok();
                let audio_bytes = handle.join().ok().flatten();
                (video_bytes, audio_bytes)
            }
            (video_range, audio_range) => {
                let fetch = |stream: &Stream, range: Option<(u64, u64)>| -> Option<Vec<u8>> {
                    let (start, length) = range?;
                    delivery.range(stream, start, start + length - 1).ok()
                };
                (fetch(&video, video_range), fetch(audio, audio_range))
            }
        };
        return match (video_bytes, audio_bytes) {
            (Some(video_bytes), Some(audio_bytes)) => {
                reply_range(&muxed_segment(&video_bytes, &audio_bytes), range, "video/mp4")
            }
            (Some(video_bytes), None) if video_range.is_some() => {
                reply_range(&video_bytes, range, "video/mp4")
            }
            (None, Some(audio_bytes)) if audio_range.is_some() => {
                reply_range(&patch_moof_track_id(&audio_bytes, 2), range, "video/mp4")
            }
            _ => Reply::text(502, "Bad Gateway", "text/plain", b""),
        };
    }
    Reply::text(404, "Not Found", "text/plain", b"")
}

fn reply_range(bytes: &[u8], range: Option<(u64, u64)>, content_type: &'static str) -> Reply {
    let total = bytes.len() as u64;
    match range {
        Some((start, end)) if start < total => {
            let end = end.min(total - 1);
            let slice = &bytes[start as usize..=end as usize];
            Reply {
                status: 206,
                reason: "Partial Content",
                content_type,
                body: slice.to_vec(),
                content_range: Some(format!("bytes {start}-{end}/{total}")),
            }
        }
        Some(_) => Reply {
            status: 416,
            reason: "Range Not Satisfiable",
            content_type,
            body: Vec::new(),
            content_range: Some(format!("bytes */{total}")),
        },
        None => Reply {
            status: 200,
            reason: "OK",
            content_type,
            body: bytes.to_vec(),
            content_range: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        be_box(kind, body)
    }

    fn init(track: u32) -> Vec<u8> {
        let mut tkhd = vec![0u8; 20];
        tkhd[12..16].copy_from_slice(&track.to_be_bytes());
        let trak = boxed(b"trak", &boxed(b"tkhd", &tkhd));
        let mut trex = vec![0u8; 24];
        trex[4..8].copy_from_slice(&track.to_be_bytes());
        let mvex = boxed(b"mvex", &boxed(b"trex", &trex));
        let mut moov_body = Vec::new();
        moov_body.extend_from_slice(&boxed(b"mvhd", &[0u8; 16]));
        moov_body.extend_from_slice(&mvex);
        moov_body.extend_from_slice(&trak);
        [boxed(b"ftyp", b"isom"), boxed(b"moov", &moov_body)].concat()
    }

    fn traks(moov: &[u8]) -> Vec<&[u8]> {
        let mut found = Vec::new();
        let mut offset = 8;
        while offset + 8 <= moov.len() {
            let size = be_u32(&moov[offset..]) as usize;
            if &moov[offset + 4..offset + 8] == b"trak" {
                found.push(&moov[offset..offset + size]);
            }
            offset += size;
        }
        found
    }

    #[test]
    fn a_muxed_init_carries_both_tracks_and_their_trex() {
        let video = init(1);
        let audio = init(1);
        let muxed = muxed_init(&video, &audio).expect("muxed init");
        let moov = top_box(&muxed, b"moov").expect("moov");
        let found = traks(moov);
        assert_eq!(found.len(), 2);
        let ids = found
            .iter()
            .map(|trak| {
                let tkhd = child_box(trak, b"tkhd").unwrap();
                be_u32(&tkhd[20..])
            })
            .collect::<Vec<_>>();
        assert_eq!(ids, vec![1, 2], "the audio track is track 2");
        let mut trexes = Vec::new();
        let mut offset = 8;
        while offset + 8 <= moov.len() {
            let size = be_u32(&moov[offset..]) as usize;
            if &moov[offset + 4..offset + 8] == b"mvex" {
                let mvex = &moov[offset..offset + size];
                let mut inner = 8;
                while inner + 8 <= mvex.len() {
                    let inner_size = be_u32(&mvex[inner..]) as usize;
                    if &mvex[inner + 4..inner + 8] == b"trex" {
                        trexes.push(be_u32(&mvex[inner + 12..]));
                    }
                    inner += inner_size;
                }
            }
            offset += size;
        }
        assert_eq!(trexes, vec![1, 2], "each track has its own trex");
    }

    #[test]
    fn a_muxed_segment_renumbers_the_audio_fragment() {
        let tfhd = |id: u32| {
            let mut payload = vec![0u8; 8];
            payload[4..8].copy_from_slice(&id.to_be_bytes());
            boxed(b"tfhd", &payload)
        };
        let moof = |id: u32| boxed(b"moof", &boxed(b"traf", &tfhd(id)));
        let video = [moof(1), boxed(b"mdat", &[1, 2, 3])].concat();
        let audio = [moof(1), boxed(b"mdat", &[4, 5])].concat();
        let segment = muxed_segment(&video, &audio);
        assert_eq!(&segment[..video.len()], &video[..]);
        let audio_part = &segment[video.len()..];
        let moof = top_box(audio_part, b"moof").expect("moof");
        let traf = child_box(moof, b"traf").expect("traf");
        let tfhd = child_box(traf, b"tfhd").expect("tfhd");
        assert_eq!(be_u32(&tfhd[12..]), 2);
    }

    fn format(itag: &str, content: &str, mime: &str, height: Option<i64>, url: &str) -> crate::innertube::StreamFormat {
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
    fn the_ladder_puts_avc_first_and_skips_webm() {
        let playback = playback_of(vec![
            format("313", "video_only", "video/webm; codecs=\"vp9\"", Some(2160), "https://x/313"),
            format("401", "video_only", "video/mp4; codecs=\"av01.0.12M.08\"", Some(2160), "https://x/401"),
            format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", Some(1080), "https://x/137"),
            format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", None, "https://x/140"),
        ]);
        let (video, audio, top_is_top_quality) = choose_streams(&playback).expect("streams");
        assert_eq!(video.iter().map(|s| s.itag.as_str()).collect::<Vec<_>>(), vec!["137", "401"]);
        assert_eq!(audio.itag, "140");
        // The top muxed rendition (1080p AVC) is below the video's own 4K top.
        assert!(!top_is_top_quality);
    }

    #[test]
    fn a_direct_media_playlist_is_used_only_when_avc_is_the_top_quality() {
        let playback = playback_of(vec![
            format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", Some(1080), "https://x/137"),
            format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", None, "https://x/140"),
        ]);
        let (video, _, top_is_top_quality) = choose_streams(&playback).expect("streams");
        assert_eq!(video[0].itag, "137");
        assert!(top_is_top_quality);
    }

    #[test]
    fn attach_points_the_answer_at_the_origin_and_keeps_the_source_manifest() {
        let mut answer = serde_json::json!({
            "playback": {
                "video_id": "v1",
                "duration_seconds": 600.0,
                "formats": [
                    format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", Some(1080), "https://x/137"),
                    format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", None, "https://x/140"),
                ],
                "hls_manifest_url": "https://manifest.example/master.m3u8",
            },
            "streamingData": {"hlsManifestUrl": "https://manifest.example/master.m3u8"},
        });
        attach(&mut answer);
        let url = answer["delivery_manifest_url"].as_str().expect("delivery url");
        assert!(url.starts_with("http://127.0.0.1:"), "{url}");
        assert_eq!(answer["streamingData"]["hlsManifestUrl"], url);
        assert_eq!(answer["playback"]["hls_manifest_url"], url);
        assert_eq!(
            answer["playback"]["source_hls_manifest_url"],
            "https://manifest.example/master.m3u8"
        );
    }

    #[test]
    fn a_media_playlist_carries_every_fragment_of_the_longer_track() {
        let stream = Stream {
            itag: "299".into(),
            url: String::new(),
            init_start: 0,
            init_end: 0,
            index_start: 0,
            index_end: 0,
            content_length: 1,
            codecs: "avc1.64002A".into(),
            width: Some(1920),
            height: Some(1080),
            fps: Some(60.0),
            bitrate: Some(6_000_000),
            audio_rank: (true, true, true, true, 0),
        };
        let video = (0..3)
            .map(|_| Fragment {
                start: 0,
                length: 1,
                duration: 4.0,
            })
            .collect::<Vec<_>>();
        let audio = (0..5)
            .map(|_| Fragment {
                start: 0,
                length: 1,
                duration: 5.0,
            })
            .collect::<Vec<_>>();
        let text = media_playlist(&stream, &video, &audio, "http://x");
        assert_eq!(text.matches("/s/299/").count(), 5);
        assert!(text.contains("#EXT-X-TARGETDURATION:5"));
    }
}
