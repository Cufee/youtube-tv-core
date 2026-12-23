//! The media delivery path: one address a player opens, served from the core's own loopback
//! origin.
//!
//! YouTube hands the TV client separate video and audio streams and an HLS manifest whose master
//! makes a player pick a low rendition first. The core instead serves its own HLS master from a
//! loopback origin, built from the streams' metadata alone: an audio group with every audio
//! track as its own rendition, and every video rendition ordered best first (height, then
//! codec, frame rate and bitrate). Direct streams use HTTP byte ranges at the original
//! address. For SABR the origin serves the individual fragments returned by the media server.
//! No stream is muxed or re-encoded, so the picture and sound are exactly YouTube's.

use crate::auth::{Config, agent_for};
use crate::error::{Error, Result};
use crate::innertube::Playback;
use crate::{sabr, sidx};
use std::collections::{BTreeMap, BTreeSet, HashMap};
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
const RANGE_PAUSE: Duration = Duration::from_millis(150);
/// How long a playlist request waits for the single-flight resolution of a challenged
/// answer before the origin answers 503 (a warm script solves in about a second).
const STREAMS_WAIT: Duration = Duration::from_secs(12);
/// How many times one range request renews the source answer before giving up.
const MAX_RENEWALS: u32 = 3;
/// How many fresh answers a renewal asks for before keeping the current source.
const RENEW_ATTEMPTS: u32 = 3;

/// One stream the origin can serve: its address, byte ranges and the qualities it offers.
#[derive(Clone)]
struct Stream {
    itag: String,
    /// The origin's name for this stream (`v137`, `a0`), stable across a renewed answer.
    sid: String,
    url: String,
    /// The media type the origin answers a proxied segment with (`video/mp4`, `audio/mp4`).
    mime: String,
    sabr: Option<Arc<sabr::Track>>,
    init_start: u64,
    init_end: u64,
    index_start: u64,
    index_end: u64,
    content_length: u64,
    codecs: String,
    video_range: Option<&'static str>,
    width: Option<i64>,
    height: Option<i64>,
    fps: Option<f64>,
    bitrate: Option<i64>,
    /// The audio track's id (`es.0`), label, language and flags; empty for a video stream.
    track_id: String,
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

impl Streams {
    /// Names each stream for the origin: video by its itag (`v137`), audio by its track
    /// index (`a0`), both stable across a renewed answer.
    fn new(video: Vec<Stream>, audio: Vec<Stream>) -> Self {
        let video = video
            .into_iter()
            .map(|mut stream| {
                stream.sid = format!("v{}", stream.itag);
                stream
            })
            .collect();
        let audio = audio
            .into_iter()
            .enumerate()
            .map(|(index, mut stream)| {
                stream.sid = format!("a{index}");
                stream
            })
            .collect();
        Self { video, audio }
    }

    /// The stream named by an origin segment path (`v137`, `a0`).
    fn find(&self, sid: &str) -> Option<&Stream> {
        self.video
            .iter()
            .chain(self.audio.iter())
            .find(|stream| stream.sid == sid)
    }
}

/// Whether two streams are the same rendition: the same media (itag, codec, dimensions and
/// frame rate for video; track id, language, label and flags for audio), whatever order the
/// answer that carries them lists them in and whatever their fresh addresses are.
fn same_rendition(old: &Stream, new: &Stream) -> bool {
    if old.itag != new.itag || old.codecs != new.codecs {
        return false;
    }
    // The byte layout must be the same too: a replacement with a different length or
    // different init/index ranges would be served at the old offsets.
    if old.content_length != new.content_length
        || (old.init_start, old.init_end) != (new.init_start, new.init_end)
        || (old.index_start, old.index_end) != (new.index_start, new.index_end)
    {
        return false;
    }
    if old.mime == "audio/mp4" {
        // A track id (`es.0`) is the strongest identity; the language, label and flags must
        // agree with it so a track is never handed another language's bytes. An answer that
        // names no track id is matched by its language, label and flags alone.
        (old.track_id.is_empty() || old.track_id == new.track_id)
            && old.language.eq_ignore_ascii_case(&new.language)
            && old.label.eq_ignore_ascii_case(&new.label)
            && old.is_default == new.is_default
            && old.is_original == new.is_original
            && old.is_dubbed == new.is_dubbed
            && old.is_drc == new.is_drc
    } else {
        old.width == new.width
            && old.height == new.height
            && old.fps == new.fps
            && old.video_range == new.video_range
    }
}

impl Streams {
    /// Re-maps a renewed answer's streams onto the original ones, so every rendition the
    /// player may already have selected keeps its origin name (`v137`, `a1`) and therefore
    /// its identity, language, codec and quality, whatever order the fresh answer lists the
    /// formats in. A fresh stream matching no original rendition gets a fresh name. `None`
    /// when an original rendition has no match in the renewed answer: the replacement is
    /// incompatible and must not be served.
    fn reidentify(old: &Streams, video: Vec<Stream>, audio: Vec<Stream>) -> Option<Streams> {
        fn match_into(
            originals: &[Stream],
            fresh: Vec<Stream>,
            next_name: impl Fn(&[Stream], &Stream, usize) -> String,
        ) -> Option<Vec<Stream>> {
            let mut fresh: Vec<Option<Stream>> = fresh.into_iter().map(Some).collect();
            let mut ordered = Vec::with_capacity(originals.len());
            for original in originals {
                let index = fresh
                    .iter()
                    .position(|candidate| candidate.as_ref().is_some_and(|new| same_rendition(original, new)))?;
                let mut stream = fresh[index].take()?;
                stream.sid = original.sid.clone();
                ordered.push(stream);
            }
            // A rendition the original answer did not list keeps a fresh name that collides
            // with no original one.
            for leftover in fresh.into_iter().flatten() {
                let mut stream = leftover;
                let mut attempt = 0usize;
                loop {
                    let candidate = next_name(&ordered, &stream, attempt);
                    if ordered.iter().all(|known| known.sid != candidate) {
                        stream.sid = candidate;
                        break;
                    }
                    attempt += 1;
                }
                ordered.push(stream);
            }
            Some(ordered)
        }
        let video = match_into(&old.video, video, |_, stream, attempt| {
            if attempt == 0 {
                format!("v{}", stream.itag)
            } else {
                format!("v{}_{attempt}", stream.itag)
            }
        })?;
        let audio = match_into(&old.audio, audio, |known, _stream, attempt| {
            format!("a{}", known.len() + attempt)
        })?;
        Some(Streams { video, audio })
    }
}

/// Everything needed to ask YouTube for a fresh answer when a media range is refused
/// mid-play: the same inputs the original `player` call used, so the renewed answer comes
/// from the same route with matching headers and identity.
#[derive(Clone)]
pub struct Renewal {
    pub config: Config,
    pub credential: Option<crate::Credential>,
    /// The video to ask for again; filled from the playback when left empty.
    pub video_id: String,
    pub visitor_data: String,
    pub anonymous_first: bool,
    pub signature_timestamp: i64,
    pub html5_preference: String,
    /// `None` when the caller disabled local delivery (`delivery: false`).
    pub delivery_av1: Option<bool>,
    pub(crate) mode: sabr::Mode,
}

impl Default for Renewal {
    fn default() -> Self {
        Self {
            config: Config::default(),
            credential: None,
            video_id: String::new(),
            visitor_data: String::new(),
            anonymous_first: false,
            signature_timestamp: 0,
            html5_preference: "HTML5_PREF_WANTS".to_string(),
            delivery_av1: Some(true),
            mode: sabr::Mode::Native,
        }
    }
}

/// One delivery: the streams it serves and when its origin forgets them.
struct Delivery {
    playback: Playback,
    sabr: Option<sabr::Session>,
    /// Whether the playback's `n`/signature challenges still need solving before its addresses
    /// serve. An answer from `player` carries them raw; an already-resolved playback does not.
    resolve: bool,
    streams: Mutex<Option<Arc<Streams>>>,
    /// Single-flight resolution: the condition variable the first playlist request waits on
    /// while the background prefetch (or another request) resolves the challenged answer, so
    /// two resolvers never race and a failure is only reported once the wait has elapsed.
    resolved: std::sync::Condvar,
    /// Whether a resolver is currently running (so a second request joins it instead of
    /// starting another solve).
    resolving: Mutex<bool>,
    /// The request headers (User-Agent and friends) of the answer currently serving, replaced
    /// with the renewed answer's headers when a range is refused.
    headers: Mutex<std::collections::BTreeMap<String, String>>,
    /// How to ask YouTube for a fresh answer when a media range is refused mid-play. `None`
    /// when the delivery cannot renew (a playback handed in by a caller with no route).
    renewal: Option<Arc<Renewal>>,
    /// Bumped each time a renewed answer replaces the streams, so a request that saw an old
    /// address knows whether someone else already renewed.
    generation: AtomicU64,
    /// Serialises renewal: the first refused range renews, the others wait and reuse it.
    refresh_lock: Mutex<()>,
    /// Each stream's fragment table, fetched from its `indexRange` on first request, keyed
    /// by the origin's stream name (`v137`, `a0`) so it survives a renewal.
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
    /// The resolved streams, resolving the playback's challenges the first time. Single
    /// flight: the background prefetch (started right after the click) is the one resolver;
    /// a playlist request that arrives while it runs waits for its outcome on a bounded
    /// readiness wait instead of solving a second time, and a failure is reported only after
    /// that wait has elapsed.
    fn streams(&self) -> Option<Arc<Streams>> {
        if let Some(found) = self.streams.lock().ok().and_then(|slot| slot.clone()) {
            return Some(found);
        }
        // Claim the resolver role; a request that loses the claim waits for the winner. The
        // cache is checked again under the resolver lock, so a caller that arrives just as
        // the previous resolver finishes reuses its streams instead of resolving again.
        let mut resolving = self
            .resolving
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(found) = self.streams.lock().ok().and_then(|slot| slot.clone()) {
            return Some(found);
        }
        if *resolving {
            let deadline = Instant::now() + STREAMS_WAIT;
            loop {
                if let Some(found) = self.streams.lock().ok().and_then(|slot| slot.clone()) {
                    return Some(found);
                }
                if !*resolving {
                    // The resolver finished without streams (or failed); nothing more to wait for.
                    return self.streams.lock().ok().and_then(|slot| slot.clone());
                }
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return None;
                }
                let (guard, _) = self
                    .resolved
                    .wait_timeout(resolving, left)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                resolving = guard;
            }
        }
        *resolving = true;
        drop(resolving);
        // This request resolves; release the claim and wake the waiters whatever the outcome.
        let outcome = (|| {
            let playback = self.resolve_playback(self.playback.clone())?;
            let (video, audio) = choose_streams(&playback, self.av1)?;
            let streams = Arc::new(Streams::new(video, audio));
            if let Ok(mut slot) = self.streams.lock() {
                *slot = Some(streams.clone());
            }
            Some(streams)
        })();
        if let Ok(mut resolving) = self.resolving.lock() {
            *resolving = false;
        }
        self.resolved.notify_all();
        outcome
    }

    /// Solves a playback's `n`/signature challenges when it carries them, inside a short
    /// budget, so its addresses serve. An already-resolved playback is returned as is.
    fn resolve_playback(&self, playback: Playback) -> Option<Playback> {
        if !self.resolve || playback.challenges().is_empty() {
            return Some(playback);
        }
        let _budget = crate::deadline::scope(Some(8000));
        let config = self
            .renewal
            .as_ref()
            .map(|renewal| renewal.config.clone())
            .unwrap_or_default();
        match crate::resolve::resolve(
            &config,
            &playback,
            crate::resolve::ResolveOptions {
                fetch: true,
                ..Default::default()
            },
        ) {
            Ok(resolved) if resolved.unresolved.is_empty() => Some(resolved.playback),
            _ => None,
        }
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

    /// The request headers the answer currently serving needs on its media addresses.
    fn headers(&self) -> std::collections::BTreeMap<String, String> {
        self.headers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The stream's fragments from its `sidx`, fetched once. `None` when the index cannot be
    /// read or parsed; the playlist then keeps one whole-stream segment.
    fn fragments(&self, stream: &Stream) -> Option<Arc<Vec<Fragment>>> {
        if let Some(found) = self
            .fragments
            .lock()
            .ok()
            .and_then(|cache| cache.get(&stream.sid).cloned())
        {
            return Some(found);
        }
        let (bytes, _) = self
            .fetch(&stream.sid, stream.index_start, stream.index_end)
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
            cache.insert(stream.sid.clone(), fragments.clone());
        }
        Some(fragments)
    }

    /// Opens `start..=end` of the stream named `sid` from its current source address. A
    /// `403` or `429` renews the source answer (once, shared by every waiting request) and
    /// retries on the new address, so a refusal inside the file costs a short delay and never
    /// reaches the player. Returns the reader, the range's length and the stream's media type.
    fn open(&self, sid: &str, start: u64, end: u64) -> Result<Opened> {
        let mut renewals = 0u32;
        loop {
            let generation = self.generation.load(Ordering::SeqCst);
            let streams = self
                .streams()
                .ok_or_else(|| Error::Transport("The delivery's streams are not resolved.".into()))?;
            let stream = streams
                .find(sid)
                .cloned()
                .ok_or_else(|| Error::Transport(format!("The delivery has no stream {sid}.")))?;
            let headers = self.headers();
            let length = end - start + 1;
            match self.open_range(&stream, &headers, start, end) {
                Ok(reader) => {
                    return Ok(Opened {
                        reader,
                        length,
                        content_type: stream.mime.clone(),
                    });
                }
                Err(RangeError::Refused) => {
                    if renewals >= MAX_RENEWALS || !self.renew(generation) {
                        return Err(Error::Transport(format!(
                            "The stream range of {sid} answered 403 and the source could not be renewed."
                        )));
                    }
                    renewals += 1;
                }
                Err(RangeError::Failed(message)) => return Err(Error::Transport(message)),
            }
        }
    }

    /// Fetches the full bytes of `start..=end` of the stream named `sid`, renewing the source
    /// on a refused range.
    fn fetch(&self, sid: &str, start: u64, end: u64) -> Result<(Vec<u8>, String)> {
        let mut opened = self.open(sid, start, end)?;
        let mut bytes = Vec::with_capacity(opened.length.min(4 * 1024 * 1024) as usize);
        opened
            .reader
            .by_ref()
            .take(opened.length)
            .read_to_end(&mut bytes)
            .map_err(|error| Error::Transport(format!("The stream range was cut short: {error}")))?;
        if bytes.len() as u64 != opened.length {
            return Err(Error::Transport(
                "The stream range was shorter than asked.".into(),
            ));
        }
        Ok((bytes, opened.content_type))
    }

    /// Asks the stream's current address for `start..=end`. A `403`/`429` is retried once on
    /// the same address after a short pause (a freshly issued address can refuse briefly);
    /// still refused, it is reported as `Refused` for the caller to renew the answer.
    fn open_range(
        &self,
        stream: &Stream,
        headers: &std::collections::BTreeMap<String, String>,
        start: u64,
        end: u64,
    ) -> std::result::Result<Box<dyn Read + Send + Sync>, RangeError> {
        let agent = agent_for(&Config::default(), false)
            .map_err(|error| RangeError::Failed(error.to_string()))?;
        let mut attempt = 0;
        loop {
            let mut request = agent
                .get(&stream.url)
                .timeout(RANGE_TIMEOUT)
                .set("Range", &format!("bytes={start}-{end}"));
            for (name, value) in headers {
                request = request.set(name, value);
            }
            match request.call() {
                Ok(response) => {
                    if response.status() != 206 {
                        return Err(RangeError::Failed(format!(
                            "The stream range answered {}.",
                            response.status()
                        )));
                    }
                    return Ok(Box::new(response.into_reader()));
                }
                Err(ureq::Error::Status(status, _)) if status == 403 || status == 429 => {
                    attempt += 1;
                    if attempt > 1 {
                        return Err(RangeError::Refused);
                    }
                    std::thread::sleep(RANGE_PAUSE);
                }
                Err(ureq::Error::Status(status, _)) => {
                    return Err(RangeError::Failed(format!(
                        "The stream range answered {status}."
                    )));
                }
                Err(error) => {
                    return Err(RangeError::Failed(format!(
                        "The stream range failed: {error}"
                    )));
                }
            }
        }
    }

    /// Renews the source answer when its addresses refused a range. `seen` is the generation
    /// the refused request read; when another request already renewed, its answer is reused.
    /// Returns whether the streams now come from a newer answer.
    fn renew(&self, seen: u64) -> bool {
        let _guard = self
            .refresh_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.generation.load(Ordering::SeqCst) != seen {
            return true;
        }
        let Some(renewal) = self.renewal.as_ref() else {
            return false;
        };
        for _ in 0..RENEW_ATTEMPTS {
            let video_id = if renewal.video_id.is_empty() {
                self.playback.video_id.as_str()
            } else {
                renewal.video_id.as_str()
            };
            let Ok(answer) = crate::innertube::renew_delivery(renewal, video_id) else {
                continue;
            };
            let Ok(playback) = serde_json::from_value::<Playback>(
                answer["playback"].clone(),
            ) else {
                continue;
            };
            let Some(resolved) = self.resolve_playback(playback) else {
                continue;
            };
            let Some((video, audio)) = choose_streams(&resolved, self.av1) else {
                continue;
            };
            // Keep every rendition's origin name (and so its identity) from the streams the
            // player is already selecting; a replacement that cannot match them all is
            // rejected and the next fresh answer is asked for.
            let Some(streams) = self
                .streams
                .lock()
                .ok()
                .and_then(|slot| slot.clone())
                .and_then(|old| Streams::reidentify(&old, video, audio))
            else {
                continue;
            };
            let streams = Arc::new(streams);
            if let Ok(mut slot) = self.streams.lock() {
                *slot = Some(streams);
            }
            if let Ok(mut headers) = self.headers.lock() {
                *headers = resolved.request_headers.clone();
            }
            if let Ok(mut cache) = self.fragments.lock() {
                cache.clear();
            }
            self.generation.fetch_add(1, Ordering::SeqCst);
            return true;
        }
        false
    }
}

/// Why one range request did not produce bytes: the address refused it (403/429, the caller
/// renews the answer and retries) or the request failed for another reason.
enum RangeError {
    Refused,
    Failed(String),
}

/// One opened range: the reader for its bytes, the range's length and its media type.
struct Opened {
    reader: Box<dyn Read + Send + Sync>,
    length: u64,
    content_type: String,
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
        if let Some(range) = stream.video_range {
            attributes.push(format!("VIDEO-RANGE={range}"));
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

/// One media playlist: the stream's fragments as segments of the origin's own segment path,
/// which proxies the bytes from YouTube (and renews the source on a refused range), so the
/// player only ever sees the origin. A stream whose index cannot be read keeps one
/// whole-stream segment.
fn media_playlist(stream: &Stream, fragments: Option<&[Fragment]>, duration: f64, base: &str) -> String {
    let segment = |start: u64, length: u64| format!("{base}/s/{}?b={start}-{length}", stream.sid);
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
                    "#EXTINF:{:.3},\n{}\n",
                    fragment.duration,
                    segment(fragment.start, fragment.length)
                ));
            }
            (target, body)
        }
        _ => {
            let target = duration.ceil().max(1.0) as i64;
            (
                target,
                format!(
                    "#EXTINF:{duration:.3},\n{}\n",
                    segment(stream.media_start(), stream.media_length())
                ),
            )
        }
    };
    format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{target}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MAP:URI=\"{map}\"\n{body}#EXT-X-ENDLIST\n",
        map = segment(stream.init_start, stream.init_length()),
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
    rank_streams(video, audio)
}

fn rank_streams(
    mut video: Vec<Stream>,
    mut audio: Vec<Stream>,
) -> Option<(Vec<Stream>, Vec<Stream>)> {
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
            stream.video_range.unwrap_or("SDR"),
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
    if !is_http_url(url) {
        return None;
    }
    let mut stream = stream_metadata(format)?;
    stream.url = url.to_string();
    Some(stream)
}

fn stream_metadata(format: &crate::innertube::StreamFormat) -> Option<Stream> {
    // Only fragmented MP4 can be served as byte ranges: WebM (VP9) is not. The address must
    // be one a player can actually open, and the index must follow the init with at least one
    // byte of media after it.
    if !format.mime_type.starts_with("video/mp4") && !format.mime_type.starts_with("audio/mp4") {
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
        sid: String::new(),
        url: String::new(),
        mime: if format.mime_type.starts_with("audio/mp4") {
            "audio/mp4".to_string()
        } else {
            "video/mp4".to_string()
        },
        sabr: None,
        init_start,
        init_end,
        index_start,
        index_end,
        content_length,
        codecs,
        video_range: match format.color_transfer.as_deref() {
            Some("COLOR_TRANSFER_CHARACTERISTICS_SMPTEST2084") => Some("PQ"),
            Some("COLOR_TRANSFER_CHARACTERISTICS_ARIB_STD_B67") => Some("HLG"),
            Some("COLOR_TRANSFER_CHARACTERISTICS_BT709") => Some("SDR"),
            _ => None,
        },
        width: format.width,
        height: format.height,
        fps: format.fps,
        bitrate: format.bitrate,
        track_id: track.map(|track| track.id.clone()).unwrap_or_default(),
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
        let Some(stream) = stream_metadata(format) else {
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

/// How long the tail check may take, shared by both streams: one small range request per
/// stream, in parallel.
const TAIL_TIMEOUT: Duration = Duration::from_millis(1500);

/// What a tail probe found for one stream: its last 2 KB served, the address refused them
/// (403/429, the prefix-refused answer), or no verdict (another status such as 404/500, a
/// transport failure or a spent deadline).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tail {
    Served,
    Refused,
    Unknown,
}

/// What the top video rendition and the default audio track answer for the last 2 KB of
/// their content. A fresh answer's media address can be served only for a prefix of its
/// bytes and refused (403) beyond it; a player with per-fragment playlists then stops at the
/// prefix. Checks both streams in parallel on one shared short deadline, with the User-Agent
/// the answer carries (`user_agent`; the answer is not finished yet when this runs).
/// `Some(Tail::Served)` only when both answer 2xx; `Some(Tail::Refused)` when either is
/// refused; `Some(Tail::Unknown)` otherwise. `None` when the playback has no delivery pair.
pub fn tail_served(playback: &Playback, av1: bool, user_agent: &str) -> Option<Tail> {
    // The same eligibility `start` uses: a live stream, a missing or non-positive duration,
    // or a challenged playback whose addresses are not resolved yet has no delivery pair.
    if playback.is_live
        || playback.duration_seconds.is_none_or(|seconds| seconds <= 0.0)
        || !playback.challenges().is_empty()
    {
        return None;
    }
    let (video, audio) = choose_streams(playback, av1)?;
    let top_video = video.first()?.clone();
    let default_audio = audio.first()?.clone();
    let mut headers = playback.request_headers.clone();
    if !user_agent.is_empty() {
        headers.insert("User-Agent".to_string(), user_agent.to_string());
    }
    let deadline = Instant::now() + TAIL_TIMEOUT;
    let audio_headers = headers.clone();
    let audio_check = std::thread::spawn(move || tail_answers(&default_audio, &audio_headers, deadline));
    let video = tail_answers(&top_video, &headers, deadline);
    let audio = audio_check.join().unwrap_or(Tail::Unknown);
    Some(match (video, audio) {
        (Tail::Refused, _) | (_, Tail::Refused) => Tail::Refused,
        (Tail::Served, Tail::Served) => Tail::Served,
        _ => Tail::Unknown,
    })
}

/// What a stream's last 2 KB answer with the given headers before `deadline`: a 2xx is
/// served, a 403/429 is the prefix-refused answer; any other status, a transport failure
/// or a spent deadline gives no verdict.
fn tail_answers(
    stream: &Stream,
    headers: &std::collections::BTreeMap<String, String>,
    deadline: Instant,
) -> Tail {
    let Ok(agent) = agent_for(&Config::default(), false) else {
        return Tail::Unknown;
    };
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Tail::Unknown;
    }
    let end = stream.content_length - 1;
    let start = end.saturating_sub(2047);
    let mut request = agent
        .get(&stream.url)
        .timeout(left)
        .set("Range", &format!("bytes={start}-{end}"));
    for (name, value) in headers {
        request = request.set(name, value);
    }
    match request.call() {
        Ok(response) if (200..300).contains(&response.status()) => Tail::Served,
        Ok(_) => Tail::Unknown,
        Err(ureq::Error::Status(status, _)) if status == 403 || status == 429 => Tail::Refused,
        Err(_) => Tail::Unknown,
    }
}

/// Registers a playback with the origin and returns the address a player opens, its quality
/// hints and when the origin forgets it. `None` when the playback has no separate MP4 video
/// and audio streams to serve.
pub fn start(
    playback: &Playback,
    resolve: bool,
    av1: bool,
) -> Option<(String, Option<i64>, Option<f64>, u64)> {
    start_with(playback, resolve, av1, None)
}

/// Registers a playback with the origin, with the renewal context that lets the origin ask
/// YouTube for a fresh answer when a media range is refused mid-play.
pub fn start_with(
    playback: &Playback,
    resolve: bool,
    av1: bool,
    renewal: Option<&Renewal>,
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
    register(
        playback,
        resolve,
        av1,
        challenged,
        choose_streams(playback, av1),
        None,
        renewal,
    )
}

#[allow(clippy::too_many_arguments)]
fn register(
    playback: &Playback,
    resolve: bool,
    av1: bool,
    challenged: bool,
    ladder: Option<(Vec<Stream>, Vec<Stream>)>,
    sabr: Option<sabr::Session>,
    renewal: Option<&Renewal>,
) -> Option<(String, Option<i64>, Option<f64>, u64)> {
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
    let cached = if challenged { None } else { ladder.clone() };
    let now = now_secs();
    let delivery = Arc::new(Delivery {
        playback: playback.clone(),
        sabr,
        resolve,
        streams: Mutex::new(cached.map(|(video, audio)| Arc::new(Streams::new(video, audio)))),
        resolved: std::sync::Condvar::new(),
        resolving: Mutex::new(false),
        headers: Mutex::new(playback.request_headers.clone()),
        renewal: renewal.map(|renewal| Arc::new(renewal.clone())),
        generation: AtomicU64::new(0),
        refresh_lock: Mutex::new(()),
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

/// Register the adaptive formats which have no individual file addresses. A native
/// caller gets a verified delivery. A host with its own script engine supplies the
/// solved values to probe, which primes both tracks before returning success.
pub(crate) fn attach_sabr(
    answer: &mut serde_json::Value,
    config: &Config,
    video_id: &str,
    timestamp: i64,
    av1: bool,
    mode: sabr::Mode,
) -> Result<()> {
    let unavailable = || Error::InvalidResponse("No playable SABR video and audio pair.".into());
    let mut session = sabr::Session::new(answer, video_id)?;
    let mut playback = crate::playback::parse_player_with_id(answer, Some(video_id))?;
    if playback.is_live
        || playback
            .duration_seconds
            .is_none_or(|seconds| seconds <= 0.0)
    {
        return Err(unavailable());
    }
    let streaming = &answer["streamingData"];
    let source = streaming["serverAbrStreamingUrl"]
        .as_str()
        .ok_or_else(unavailable)?;
    let mut video = Vec::new();
    let mut audio = Vec::new();
    let mut vp9 = Vec::new();
    let mut audio_files = Vec::new();
    for raw in streaming["adaptiveFormats"]
        .as_array()
        .ok_or_else(unavailable)?
    {
        let format = crate::playback::stream_format(raw, "");
        if !format.drm_families.is_empty() || raw["drmTrackType"].is_string() {
            continue;
        }
        // VP9 stays outside the fragmented MP4 playlist. MPV can open it
        // alongside a separately seekable AAC track on TVs without AV1.
        if format.mime_type.starts_with("video/webm")
            && format
                .codecs
                .as_deref()
                .is_some_and(|c| c.starts_with("vp9") || c.starts_with("vp09"))
            && let Some((0, init_end)) = range(&format.init_range)
            && let Some((start, end)) = range(&format.index_range)
            && init_end.checked_add(1) == Some(start)
            && let Some(length) = format.content_length.filter(|&n| n > 0)
            && let Some(track) = sabr::Track::new(raw, start, end, length as u64)
        {
            vp9.push((Arc::new(track), raw));
            continue;
        }
        let Some(mut stream) = stream_metadata(&format) else {
            continue;
        };
        if stream.init_start != 0
            || stream.init_end + 1 != stream.index_start
            || (!av1 && stream.codecs.starts_with("av01"))
        {
            continue;
        }
        let Some(track) = sabr::Track::new(
            raw,
            stream.index_start,
            stream.index_end,
            stream.content_length,
        ) else {
            continue;
        };
        stream.sabr = Some(Arc::new(track));
        if format.content == "video_only" {
            video.push(stream);
        } else {
            audio_files.push((stream.sabr.clone().ok_or_else(unavailable)?, raw));
            audio.push(stream);
        }
    }
    let (video, audio) = rank_streams(video, audio).ok_or_else(unavailable)?;
    let mut files = Vec::new();
    let needs_vp9 = vp9.iter().any(|(_, raw)| {
        raw["height"].as_i64() > video[0].height
            || raw["colorInfo"]["transferCharacteristics"]
                .as_str()
                .is_some_and(|c| c.ends_with("SMPTEST2084") || c.ends_with("ARIB_STD_B67"))
    }) || video
        .iter()
        .any(|s| matches!(s.video_range, Some("PQ" | "HLG")));
    if needs_vp9 && !vp9.is_empty() {
        for (track, raw) in vp9.into_iter().chain(audio_files) {
            session.files.push(track);
            let mut file = raw.clone();
            if let Some(fields) = file.as_object_mut() {
                fields.remove("signatureCipher");
                fields.remove("cipher");
            }
            files.push(file);
        }
    }
    let challenges = if mode == sabr::Mode::Host {
        crate::urls::n_values(source)
    } else {
        session.solve(config, timestamp)?;
        session.prime(
            video[0].sabr.as_deref().ok_or_else(unavailable)?,
            audio[0].sabr.as_deref().ok_or_else(unavailable)?,
            &BTreeMap::new(),
        )?;
        Vec::new()
    };
    if let Some(expiry) = crate::urls::expire(source) {
        playback.expires_at = Some(playback.expires_at.map_or(expiry, |old| old.min(expiry)));
    }
    playback.formats.clear();
    let (url, height, fps, expires) = register(
        &playback,
        false,
        av1,
        false,
        Some((video, audio)),
        Some(session),
        None,
    )
    .ok_or_else(unavailable)?;
    let base = url.strip_suffix("/master.m3u8").ok_or_else(unavailable)?;
    for (id, file) in files.iter_mut().enumerate() {
        file["url"] = serde_json::json!(format!("{base}/files/{id}"));
    }
    publish(answer, av1, url, height, fps, expires);
    answer["delivery_formats"] = serde_json::Value::Array(files);
    answer["delivery_transport"] = serde_json::json!("sabr");
    answer["delivery_n"] = serde_json::json!(challenges);
    Ok(())
}

/// A SABR probe checks complete audio and video media, never just the local master.
pub(crate) fn prime_sabr(
    manifest: &str,
    video_id: &str,
    n: &BTreeMap<String, String>,
) -> Option<Result<String>> {
    let token = token_of(manifest)?;
    let server = server()?;
    if manifest != format!("{}/master.m3u8", server.base(token)) {
        return None;
    }
    let delivery = server.deliveries.lock().ok()?.get(token)?.clone();
    let session = delivery.sabr.as_ref()?;
    let now = now_secs();
    if !delivery.is_alive(now) || video_id != delivery.playback.video_id {
        return Some(Err(Error::InvalidInput(
            "Expired or mismatched SABR delivery.".into(),
        )));
    }
    delivery.touch(now);
    let streams = delivery.streams()?;
    let video = streams.video.first()?;
    let audio = streams.audio.first()?;
    Some(
        session
            .prime(video.sabr.as_deref()?, audio.sabr.as_deref()?, n)
            .map(|_| video.itag.clone()),
    )
}

fn sabr_reply(session: &sabr::Session, streams: &Streams, base: &str, resource: &str) -> Reply {
    let missing = || Reply::text(404, "Not Found", "text/plain", b"");
    let unavailable = || Reply::text(503, "Service Unavailable", "text/plain", b"");
    let (name, part) = if let Some(name) = resource.strip_suffix(".m3u8") {
        (name, None)
    } else if let Some((name, part)) = resource.split_once('/') {
        (name, Some(part))
    } else {
        return missing();
    };
    let (video, audio) = if let Some(itag) = name.strip_prefix('v') {
        let Some(video) = streams
            .video
            .iter()
            .find(|s| s.itag == itag)
            .and_then(|s| s.sabr.as_deref())
        else {
            return missing();
        };
        (Some(video), streams.audio[0].sabr.as_deref())
    } else if let Some(i) = name.strip_prefix('a').and_then(|s| s.parse::<usize>().ok()) {
        (None, streams.audio.get(i).and_then(|s| s.sabr.as_deref()))
    } else {
        return missing();
    };
    let Some(audio) = audio else { return missing() };
    let Ok(index) = session.index(video, audio) else {
        return unavailable();
    };
    let body = match part {
        None => {
            let prefix = format!("{base}/{name}");
            let target = index
                .fragments
                .iter()
                .map(|f| f.duration)
                .fold(1.0f64, f64::max)
                .ceil() as u64;
            let mut text = format!(
                "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{target}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MAP:URI=\"{prefix}/init.mp4\"\n"
            );
            for (i, fragment) in index.fragments.iter().enumerate() {
                text.push_str(&format!(
                    "#EXTINF:{:.6},\n{prefix}/{i}.m4s\n",
                    fragment.duration
                ));
            }
            text.push_str("#EXT-X-ENDLIST\n");
            return Reply::text(200, "OK", "application/vnd.apple.mpegurl", text.as_bytes());
        }
        Some("init.mp4") => index.init.clone(),
        Some(part) => {
            let Some(i) = part
                .strip_suffix(".m4s")
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|i| *i < index.fragments.len())
            else {
                return missing();
            };
            let Ok(data) = session.segment(video, audio, i) else {
                return unavailable();
            };
            data
        }
    };
    let content_type = if video.is_some() {
        "video/mp4"
    } else {
        "audio/mp4"
    };
    Reply::bytes(200, "OK", content_type, body)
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
    let url = if delivery.sabr.is_some() {
        format!("{}/v{}/0.m4s", server.base(token), stream.itag)
    } else {
        stream.url.clone()
    };
    Some(((!stream.itag.is_empty()).then(|| stream.itag.clone()), url))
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
pub fn attach(answer: &mut serde_json::Value, av1: bool, renewal: Option<&Renewal>) {
    let Some(playback) = answer
        .get("playback")
        .cloned()
        .and_then(|value| serde_json::from_value::<Playback>(value).ok())
    else {
        return;
    };
    let Some((url, max_height, max_fps, expires_at)) = start_with(&playback, true, av1, renewal) else {
        return;
    };
    publish(answer, av1, url, max_height, max_fps, expires_at);
}

fn publish(
    answer: &mut serde_json::Value,
    av1: bool,
    url: String,
    max_height: Option<i64>,
    max_fps: Option<f64>,
    expires_at: u64,
) {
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
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if !matches!(method, "GET" | "HEAD") {
        return write_reply(
            &mut stream,
            Reply::text(405, "Method Not Allowed", "text/plain", b""),
        );
    }
    let Some((token, resource)) = path.strip_prefix("/d/").and_then(|p| p.split_once('/')) else {
        return write_reply(
            &mut stream,
            Reply::text(404, "Not Found", "text/plain", b""),
        );
    };
    let delivery = server
        .deliveries
        .lock()
        .ok()
        .and_then(|items| items.get(token).cloned());
    let Some(delivery) = delivery else {
        return write_reply(
            &mut stream,
            Reply::text(404, "Not Found", "text/plain", b""),
        );
    };
    let now = now_secs();
    if !delivery.is_alive(now) {
        return write_reply(&mut stream, Reply::text(410, "Gone", "text/plain", b""));
    }
    delivery.touch(now);
    // A proxied segment of a direct (non-SABR) stream: `/s/<sid>?b=<start>-<length>`. The
    // origin fetches the bytes from YouTube itself and renews the source answer when a range
    // is refused, so the player only ever sees 206 from the origin.
    if method == "GET"
        && let Some(sid) = resource.strip_prefix("s/")
    {
        let Some((start, length)) = query
            .strip_prefix("b=")
            .and_then(|value| value.split_once('-'))
            .and_then(|(start, length)| {
                Some((start.parse::<u64>().ok()?, length.parse::<u64>().ok()?))
            })
            .filter(|(_, length)| *length > 0)
        else {
            return write_reply(&mut stream, Reply::text(400, "Bad Request", "text/plain", b""));
        };
        let end = start.saturating_add(length - 1);
        return match delivery.open(sid, start, end) {
            Ok(opened) => write_reply(&mut stream, Reply::stream(206, "Partial Content", opened)),
            Err(_) => write_reply(&mut stream, Reply::text(502, "Bad Gateway", "text/plain", b"")),
        };
    }
    let Some(streams) = delivery.streams() else {
        return write_reply(
            &mut stream,
            Reply::text(503, "Service Unavailable", "text/plain", b""),
        );
    };
    if let Some(id) = resource
        .strip_prefix("files/")
        .and_then(|s| s.parse::<usize>().ok())
        && let Some(session) = &delivery.sabr
        && let Some(track) = session.files.get(id)
        && let Some(audio) = streams.audio.first().and_then(|s| s.sabr.as_deref())
    {
        let range = lines
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("Range"))
            .map(|(_, value)| value.trim());
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;
        return session.write_file(&mut stream, track, audio, range, method == "HEAD");
    }
    if method == "HEAD" {
        return write_reply(
            &mut stream,
            Reply::text(405, "Method Not Allowed", "text/plain", b""),
        );
    }
    let reply = route(server, &delivery, &streams, token, resource);
    write_reply(&mut stream, reply)
}

/// One origin response: a small body (a playlist, a SABR fragment) or a streamed media range.
struct Reply {
    status: u16,
    reason: &'static str,
    content_type: String,
    length: u64,
    body: ReplyBody,
}

enum ReplyBody {
    Bytes(Arc<Vec<u8>>),
    Stream(Box<dyn Read + Send + Sync>),
}

impl Reply {
    fn text(status: u16, reason: &'static str, content_type: &'static str, body: &[u8]) -> Self {
        Self {
            status,
            reason,
            content_type: content_type.to_string(),
            length: body.len() as u64,
            body: ReplyBody::Bytes(Arc::new(body.to_vec())),
        }
    }

    fn bytes(status: u16, reason: &'static str, content_type: &'static str, body: Arc<Vec<u8>>) -> Self {
        Self {
            status,
            reason,
            content_type: content_type.to_string(),
            length: body.len() as u64,
            body: ReplyBody::Bytes(body),
        }
    }

    fn stream(status: u16, reason: &'static str, opened: Opened) -> Self {
        Self {
            status,
            reason,
            content_type: opened.content_type,
            length: opened.length,
            body: ReplyBody::Stream(opened.reader),
        }
    }
}

fn write_reply(stream: &mut TcpStream, reply: Reply) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
        reply.status, reply.reason, reply.content_type, reply.length
    );
    stream.write_all(head.as_bytes())?;
    match reply.body {
        ReplyBody::Bytes(body) => stream.write_all(&body)?,
        ReplyBody::Stream(mut reader) => {
            // A fixed-size buffer: a segment is streamed as YouTube sends it, never held whole.
            let mut buffer = vec![0u8; 64 * 1024];
            let mut left = reply.length;
            while left > 0 {
                let want = left.min(buffer.len() as u64) as usize;
                let read = reader.read(&mut buffer[..want])?;
                if read == 0 {
                    break;
                }
                stream.write_all(&buffer[..read])?;
                left -= read as u64;
            }
        }
    }
    stream.flush()
}

fn route(
    server: &Server,
    delivery: &Delivery,
    streams: &Streams,
    token: &str,
    resource: &str,
) -> Reply {
    let base = server.base(token);
    let duration = delivery.playback.duration_seconds.unwrap_or(1.0).max(1.0);
    let playlist = "application/vnd.apple.mpegurl";
    if resource == "master.m3u8" {
        let text = master_playlist(streams, &base);
        return Reply::text(200, "OK", playlist, text.as_bytes());
    }
    if let Some(session) = &delivery.sabr {
        return sabr_reply(session, streams, &base, resource);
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
        let text = media_playlist(stream, fragments.as_deref().map(|f| f.as_slice()), duration, &base);
        return Reply::text(200, "OK", playlist, text.as_bytes());
    }
    if let Some(itag) = resource.strip_prefix('v').and_then(|name| name.strip_suffix(".m3u8")) {
        let Some(stream) = streams.video.iter().find(|stream| stream.itag == itag) else {
            return Reply::text(404, "Not Found", "text/plain", b"");
        };
        let fragments = delivery.fragments(stream);
        let text = media_playlist(stream, fragments.as_deref().map(|f| f.as_slice()), duration, &base);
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
            sid: "v137".into(),
            url: "https://v.example/137".into(),
            mime: "video/mp4".into(),
            sabr: None,
            init_start: 0,
            init_end: 699,
            index_start: 700,
            index_end: 1699,
            content_length: 10_000_000,
            codecs: "avc1.640028".into(),
            video_range: None,
            width: Some(1920),
            height: Some(1080),
            fps: Some(30.0),
            bitrate: Some(1_000_000),
            track_id: String::new(),
            label: String::new(),
            language: String::new(),
            is_default: false,
            is_original: false,
            is_dubbed: false,
            is_drc: false,
        };
        let text = media_playlist(&stream, None, 600.0, "http://o");
        assert!(text.contains("#EXT-X-MAP:URI=\"http://o/s/v137?b=0-700\""), "{text}");
        assert!(text.contains("http://o/s/v137?b=1700-9998300\n"), "{text}");
        assert!(!text.contains("v.example"), "the player only sees the origin: {text}");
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
        attach(&mut answer, true, None);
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
            sabr: None,
            resolve: false,
            streams: Mutex::new(None),
            resolved: std::sync::Condvar::new(),
            resolving: Mutex::new(false),
            headers: Mutex::new(playback.request_headers.clone()),
            renewal: None,
            generation: AtomicU64::new(0),
            refresh_lock: Mutex::new(()),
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
        attach(&mut answer, true, None);
        assert!(answer.get("delivery_manifest_url").is_none());
        assert_eq!(answer["playback"]["hls_manifest_url"], "https://manifest.example/master.m3u8");
        assert!(answer["playback"].get("source_hls_manifest_url").is_none());
    }

    #[test]
    fn a_playlist_request_joins_the_resolution_in_flight_instead_of_racing_it() {
        let playback = playback_of(vec![
            format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", Some(1080), "https://x/137"),
            format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", None, "https://x/140"),
        ]);
        let delivery = Arc::new(Delivery {
            playback,
            sabr: None,
            resolve: false,
            streams: Mutex::new(None),
            resolved: std::sync::Condvar::new(),
            resolving: Mutex::new(true),
            headers: Mutex::new(std::collections::BTreeMap::new()),
            renewal: None,
            generation: AtomicU64::new(0),
            refresh_lock: Mutex::new(()),
            fragments: Mutex::new(HashMap::new()),
            expires_at: 0,
            source_expires_at: None,
            last_used: Mutex::new(0),
            av1: true,
        });
        // A prefetch in flight: the request waits for its outcome instead of starting its own
        // resolution (which would race and could report 503 while the prefetch succeeds).
        let prefetch = delivery.clone();
        let started = Instant::now();
        let resolver = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let streams = Arc::new(Streams::new(
                vec![Stream {
                    itag: "137".into(),
                    sid: "v137".into(),
                    url: "https://x/137".into(),
                    mime: "video/mp4".into(),
                    sabr: None,
                    init_start: 0, init_end: 699, index_start: 700, index_end: 1699,
                    content_length: 10_000_000, codecs: "avc1.640028".into(), video_range: None,
                    width: Some(1920), height: Some(1080), fps: Some(30.0), bitrate: Some(1_000_000),
                    track_id: String::new(), label: String::new(), language: String::new(), is_default: false,
                    is_original: false, is_dubbed: false, is_drc: false,
                }],
                vec![],
            ));
            *prefetch.streams.lock().unwrap() = Some(streams);
            *prefetch.resolving.lock().unwrap() = false;
            prefetch.resolved.notify_all();
        });
        let streams = delivery.streams().expect("joined the prefetch's streams");
        let waited = started.elapsed();
        resolver.join().unwrap();
        assert!(waited >= Duration::from_millis(180), "the request waited for the prefetch: {waited:?}");
        assert_eq!(streams.video[0].sid, "v137");
    }

    #[test]
    fn a_playlist_request_gives_up_only_after_the_bounded_wait() {
        let playback = playback_of(vec![
            format("137", "video_only", "video/mp4; codecs=\"avc1.640028\"", Some(1080), "https://x/137"),
            format("140", "audio_only", "audio/mp4; codecs=\"mp4a.40.2\"", None, "https://x/140"),
        ]);
        let delivery = Delivery {
            playback,
            sabr: None,
            resolve: false,
            streams: Mutex::new(None),
            resolved: std::sync::Condvar::new(),
            resolving: Mutex::new(true),
            headers: Mutex::new(std::collections::BTreeMap::new()),
            renewal: None,
            generation: AtomicU64::new(0),
            refresh_lock: Mutex::new(()),
            fragments: Mutex::new(HashMap::new()),
            expires_at: 0,
            source_expires_at: None,
            last_used: Mutex::new(0),
            av1: true,
        };
        // Nothing resolves; the wait is bounded by STREAMS_WAIT, not indefinite.
        let started = Instant::now();
        assert!(delivery.streams().is_none());
        assert!(started.elapsed() >= STREAMS_WAIT - Duration::from_millis(100));
    }
}
