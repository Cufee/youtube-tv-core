//! TV VOD over server-driven adaptive bitrate streaming (SABR).
//! The initialization segment includes the MP4 sidx or WebM cues. A seek
//! needs only the time of the requested fragment.
mod files;
#[cfg(test)]
mod tests;
mod webm;
mod wire;

use crate::error::{Error, Result};
use crate::{USER_AGENT, auth::Config, deadline, script, sidx, solver, urls};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use url::Url;

/// Playback only. The older TV version returns direct files which may refuse even
/// their initialization ranges for several seconds after an authenticated answer.
pub(crate) const CLIENT_VERSION: &str = "7.20261220.19.00";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Native,
    Host,
    Disabled,
}

fn invalid() -> Error {
    Error::InvalidResponse("The selected SABR media was unavailable or incomplete.".into())
}

fn endpoint(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || !url
            .host_str()
            .is_some_and(|h| h.ends_with(".googlevideo.com"))
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url)
}

type Bytes = Arc<Vec<u8>>;

/// One shared bound across all accounts and focused videos. A delivery can live
/// for hours, and each video may have a multi-megabyte first fragment.
#[derive(Default)]
struct Cache {
    bytes: usize,
    entries: VecDeque<(u64, u64, Bytes)>,
}

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

impl Cache {
    fn get(&self, track: u64, start: u64) -> Option<Bytes> {
        self.entries
            .iter()
            .rev()
            .find(|(id, offset, _)| (*id, *offset) == (track, start))
            .map(|(_, _, data)| data.clone())
    }

    fn add(&mut self, track: u64, start: u64, data: Vec<u8>) {
        if self.get(track, start).is_some() {
            return;
        }
        self.bytes += data.len();
        self.entries.push_back((track, start, Arc::new(data)));
        while self.bytes > 64 * 1024 * 1024 || self.entries.len() > 128 {
            if let Some((_, _, data)) = self.entries.pop_front() {
                self.bytes -= data.len();
            }
        }
    }
}

pub(crate) struct Index {
    pub init: Bytes,
    file_header: Vec<u8>,
    pub fragments: Vec<sidx::Fragment>,
    times_ms: Vec<i64>,
}

pub(crate) struct Track {
    key: u64,
    id: wire::FormatId,
    audio_track: Option<String>,
    height: i32,
    index_start: usize,
    index_end: usize,
    content_length: u64,
    webm_duration_ms: Option<u64>,
    // Only a WebM track can reference an audio track, never the reverse.
    paired_audio: Mutex<Option<Arc<Track>>>,
    index: OnceLock<Index>,
}

impl Track {
    pub fn new(
        format: &Value,
        index_start: u64,
        index_end: u64,
        content_length: u64,
    ) -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let itag = i32::try_from(format["itag"].as_i64()?).ok()?;
        let modified = &format["lastModified"];
        let last_modified = modified
            .as_u64()
            .or_else(|| modified.as_str()?.parse().ok())?;
        if itag <= 0
            || last_modified == 0
            || index_end >= 1024 * 1024
            || index_start > index_end
            || index_end + 1 >= content_length
        {
            return None;
        }
        let webm_duration_ms = if format["mimeType"]
            .as_str()
            .is_some_and(|s| s.starts_with("video/webm"))
        {
            let raw = &format["approxDurationMs"];
            Some(
                raw.as_u64()
                    .or_else(|| raw.as_str()?.parse().ok())
                    .filter(|&ms| ms > 0)?,
            )
        } else {
            None
        };
        Some(Self {
            key: NEXT.fetch_add(1, Ordering::Relaxed),
            id: wire::FormatId {
                itag,
                last_modified,
                xtags: format["xtags"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            },
            audio_track: format["audioTrack"]["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            height: format["height"]
                .as_i64()
                .and_then(|h| h.try_into().ok())
                .unwrap_or(0),
            index_start: index_start as usize,
            index_end: index_end as usize,
            content_length,
            webm_duration_ms,
            paired_audio: Mutex::new(None),
            index: OnceLock::new(),
        })
    }

    fn parse_index(&self, data: Vec<u8>) -> Result<Index> {
        if data.len() != self.index_end + 1 {
            return Err(invalid());
        }
        let fragments = if let Some(duration) = self.webm_duration_ms {
            webm::fragments(&data, self.index_start, self.content_length, duration)
        } else if data.get(4..8) == Some(b"ftyp") {
            sidx::fragments(
                &data[self.index_start..],
                self.index_start as u64,
                Some(self.content_length),
            )
        } else {
            None
        }
        .ok_or_else(invalid)?;
        if fragments.is_empty() || fragments.iter().any(|f| f.duration <= 0.0) {
            return Err(invalid());
        }
        let mut seconds = 0.0;
        let times_ms = fragments
            .iter()
            .map(|f| {
                // The midpoint avoids straddling a boundary after rounding to milliseconds.
                let time = ((seconds + f.duration / 2.0) * 1000.0) as i64;
                seconds += f.duration;
                time
            })
            .collect();
        Ok(Index {
            init: Arc::new(data[..self.index_start].to_vec()),
            file_header: data,
            fragments,
            times_ms,
        })
    }

    fn cached(&self, number: usize) -> Option<Bytes> {
        let fragment = self.index.get()?.fragments.get(number)?;
        cache().lock().ok()?.get(self.key, fragment.start)
    }

    fn request_time_ms(&self, number: usize) -> Result<i64> {
        let index = self.index.get().ok_or_else(invalid)?;
        let midpoint = *index.times_ms.get(number).ok_or_else(invalid)?;
        if number == 0 {
            // As in prime(), avoid pulling the second fragment on open.
            return Ok(0);
        }
        if self.webm_duration_ms.is_none() || self.cached(number - 1).is_some() {
            return Ok(midpoint);
        }
        // After a jump the viewer may be waiting for this cue. Asking halfway
        // through it can bundle the next large video fragment in the same
        // response. Aim just inside the cue, keeping short cues at the midpoint.
        // Only the upstream fetch changes. The player still gets the exact bytes.
        let start: f64 = index.fragments[..number].iter().map(|f| f.duration).sum();
        Ok(midpoint.min((start * 1000.0).round() as i64 + 50))
    }

    pub(crate) fn itag(&self) -> String {
        self.id.itag.to_string()
    }

    /// Use only an already accepted index. The half-open range starts
    /// at the first whole millisecond in the fragment, unlike the tolerant
    /// cache check which can accept either neighbor at a rounded boundary.
    pub(crate) fn segment_range(&self, time_ms: i64) -> Option<std::ops::Range<i64>> {
        if time_ms <= 0 {
            return None;
        }
        let index = self.index.get()?;
        let mut seconds = 0.0;
        let mut end_ns = 0_u64;
        let mut start_ms = 0;
        for fragment in &index.fragments {
            let end_ms = if self.webm_duration_ms.is_some() {
                // WebM cue differences are integral nanoseconds. Preserve
                // sub-microsecond offsets at whole millisecond boundaries.
                end_ns = end_ns.checked_add((fragment.duration * 1e9).round() as u64)?;
                end_ns.div_ceil(1_000_000) as i64
            } else {
                // Round the cumulative timeline at the playlist's microsecond
                // precision before converting to milliseconds, avoiding drift.
                seconds += fragment.duration;
                let end_us = (seconds * 1_000_000.0).round() as u64;
                end_us.div_ceil(1000) as i64
            };
            if time_ms < end_ms {
                return Some(start_ms..end_ms);
            }
            start_ms = end_ms;
        }
        None
    }

    fn cached_at(&self, time_ms: i64) -> bool {
        if time_ms == 0 {
            return self.cached(0).is_some();
        }
        let Some(index) = self.index.get() else {
            return false;
        };
        // Audio and video have different boundaries. Accept either complete
        // fragment at a boundary rounded to the requested millisecond.
        let target = time_ms as f64;
        let mut end_ms = 0.0;
        for (number, fragment) in index.fragments.iter().enumerate() {
            end_ms += fragment.duration * 1000.0;
            if end_ms >= target - 1.0 && self.cached(number).is_some() {
                return true;
            }
            if end_ms > target + 1.0 {
                break;
            }
        }
        false
    }
}

struct State {
    url: Url,
    number: u64,
    cookie: Option<Vec<u8>>,
    resolved: bool,
}

pub(crate) struct Session {
    video_id: String,
    pub(crate) files: Vec<Arc<Track>>,
    pub(crate) player_page: Option<script::PlayerPage>,
    pub(crate) startup_refusal: OnceLock<Error>,
    config: Vec<u8>,
    started: Instant,
    // A playback cookie and request number belong to a single ordered conversation.
    // Cache hits never wait for the next network request.
    state: Mutex<State>,
}

impl Session {
    pub fn new(answer: &Value, video_id: &str) -> Result<Self> {
        let raw = answer["streamingData"]["serverAbrStreamingUrl"]
            .as_str()
            .ok_or_else(invalid)?;
        let url = endpoint(raw)?;
        let encoded = answer["playerConfig"]["mediaCommonConfig"]["mediaUstreamerRequestConfig"]
            ["videoPlaybackUstreamerConfig"].as_str()
            .filter(|s| !s.is_empty() && s.len() <= 1024 * 1024).ok_or_else(invalid)?;
        let config = URL_SAFE_NO_PAD
            .decode(encoded.trim_end_matches('='))
            .map_err(|_| invalid())?;
        if config.is_empty() || video_id.is_empty() || answer["videoDetails"]["videoId"] != video_id
        {
            return Err(invalid());
        }
        Ok(Self {
            video_id: video_id.to_owned(),
            files: Vec::new(),
            player_page: None,
            startup_refusal: OnceLock::new(),
            config,
            started: Instant::now(),
            state: Mutex::new(State {
                url,
                number: 0,
                cookie: None,
                resolved: urls::n_values(raw).is_empty(),
            }),
        })
    }

    pub fn solve(&self, config: &Config, timestamp: i64) -> Result<()> {
        let mut state = self.state.lock().map_err(|_| invalid())?;
        if !state.resolved {
            let script = script::script_for_timestamp(config, None, Some(timestamp))?;
            let n = urls::n_values(state.url.as_str());
            state.resolve(&solver::solve(&script.source, &n, &[])?.n)?;
        }
        Ok(())
    }

    pub fn prime(
        &self,
        video: &Track,
        audio: &Track,
        n: &BTreeMap<String, String>,
        time_ms: i64,
    ) -> Result<()> {
        let mut state = self.state.lock().map_err(|_| invalid())?;
        state.resolve(n)?;
        let ready = || video.cached_at(time_ms) && audio.cached_at(time_ms);
        if !ready() {
            let first_request = state.number == 0;
            self.fetch(&mut state, Some(video), audio, time_ms)
                .inspect_err(|error| {
                    // Keep the refusal final. A later signed-in play may revalidate
                    // its public player page, never the refused media request.
                    if first_request
                        && let Error::Api {
                            status: Some(403), ..
                        } = error
                    {
                        let _ = self.startup_refusal.set(error.clone());
                        if let Some(page) = &self.player_page {
                            page.request_recheck();
                        }
                    }
                })?;
            if !ready() {
                return Err(invalid());
            }
        }
        Ok(())
    }

    pub fn index<'a>(&self, video: Option<&'a Track>, audio: &'a Track) -> Result<&'a Index> {
        let track = video.unwrap_or(audio);
        if track.index.get().is_none() {
            let mut state = self.state.lock().map_err(|_| invalid())?;
            if track.index.get().is_none() {
                self.fetch(&mut state, video, audio, 0)?;
            }
        }
        track.index.get().ok_or_else(invalid)
    }

    pub fn segment(&self, video: Option<&Track>, audio: &Track, number: usize) -> Result<Bytes> {
        let track = video.unwrap_or(audio);
        if let Some(data) = track.cached(number) {
            return Ok(data);
        }
        self.index(video, audio)?;
        let time = track.request_time_ms(number)?;
        let mut state = self.state.lock().map_err(|_| invalid())?;
        if let Some(data) = track.cached(number) {
            return Ok(data);
        }
        self.fetch(&mut state, video, audio, time)?;
        track.cached(number).ok_or_else(invalid)
    }

    fn fetch(
        &self,
        state: &mut State,
        video: Option<&Track>,
        audio: &Track,
        time_ms: i64,
    ) -> Result<()> {
        if let Some(error) = self.startup_refusal.get() {
            return Err(error.clone());
        }
        if !state.resolved {
            return Err(invalid());
        }
        let payload = wire::encode(wire::Request {
            video: video.map(|v| &v.id),
            audio: Some(&audio.id),
            height: video.map_or(0, |v| v.height),
            audio_track: audio.audio_track.as_deref(),
            time_ms,
            elapsed_ms: self.started.elapsed().as_millis() as i64,
            version: CLIENT_VERSION,
            config: &self.config,
            cookie: state.cookie.as_deref(),
        });
        for _ in 0..3 {
            let mut url = state.url.clone();
            url.query_pairs_mut()
                .append_pair("rn", &state.number.to_string());
            state.number += 1;
            let response = post(url.as_str(), &payload)?;
            if let Some(raw) = response.redirect {
                state.url = endpoint(&raw)?;
                continue;
            }
            self.accept(response.segments, video, audio)?;
            if let Some(cookie) = response.cookie {
                state.cookie = Some(cookie);
            }
            return Ok(());
        }
        Err(invalid())
    }

    fn accept(
        &self,
        segments: Vec<wire::Segment>,
        video: Option<&Track>,
        audio: &Track,
    ) -> Result<()> {
        let mut pending = Vec::new();
        let mut indexes = BTreeMap::new();
        for segment in segments {
            if segment.video_id != self.video_id {
                return Err(invalid());
            }
            let track = video
                .into_iter()
                .chain([audio])
                .find(|t| t.id.itag == segment.itag && segment.format.as_ref() == Some(&t.id));
            // SABR may include an unrequested rendition. Never mix tracks sharing an itag.
            let Some(track) = track else { continue };
            if segment.init {
                if segment.start != 0 {
                    return Err(invalid());
                }
                if track.index.get().is_none()
                    && indexes
                        .insert(track.key, (track, track.parse_index(segment.data)?))
                        .is_some()
                {
                    return Err(invalid());
                }
            } else {
                pending.push((track, segment.start, segment.data));
            }
        }
        if pending.is_empty() {
            return Err(invalid());
        }
        for (track, start, data) in &pending {
            let index = track
                .index
                .get()
                .or_else(|| indexes.get(&track.key).map(|(_, index)| index))
                .ok_or_else(invalid)?;
            let i = index
                .fragments
                .binary_search_by_key(start, |f| f.start)
                .map_err(|_| invalid())?;
            if index.fragments[i].length != data.len() as u64 {
                return Err(invalid());
            }
        }
        let mut media = cache().lock().map_err(|_| invalid())?;
        // Do not expose an index from a batch whose media failed validation.
        for (track, index) in indexes.into_values() {
            track.index.set(index).map_err(|_| invalid())?;
        }
        for (track, start, data) in pending {
            media.add(track.key, start, data);
        }
        Ok(())
    }
}

impl State {
    fn resolve(&mut self, n: &BTreeMap<String, String>) -> Result<()> {
        if !self.resolved {
            let source = self.url.as_str();
            if urls::n_values(source)
                .iter()
                .any(|key| n.get(key).is_none_or(String::is_empty))
            {
                return Err(invalid());
            }
            self.url = endpoint(&urls::replace_n(source, n))?;
            self.resolved = true;
        }
        Ok(())
    }
}

fn post(url: &str, body: &[u8]) -> Result<wire::Response> {
    // Disable HTTP redirects. Only validated SABR redirects may receive the media
    // configuration and cookie. Never send the account's player headers to the CDN.
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = AGENT.get_or_init(|| ureq::AgentBuilder::new().redirects(0).build());
    let response = agent
        .post(url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.yt-ump")
        .set("Accept-Encoding", "identity")
        .set("Content-Type", "application/x-protobuf")
        .timeout(deadline::limit(Duration::from_secs(8))?)
        .send_bytes(body)
        .map_err(|error| match error {
            ureq::Error::Status(status, _) => Error::Api {
                status: Some(status),
                message: "SABR media request declined.".into(),
            },
            _ => Error::Transport("SABR media request failed.".into()),
        })?;
    if response.status() != 200 || response.content_type() != "application/vnd.yt-ump" {
        return Err(invalid());
    }
    wire::read_response(response.into_reader())
}
