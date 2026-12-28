use crate::chapters;
use crate::error::{Error, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

pub use crate::chapters::{Chapter, SpriteCrop, Storyboard, Thumbnail};

/// What kind of YouTube content a video or a card is. A value is set only from a signal
/// YouTube sent; anything else stays `unknown`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentKind {
    pub kind: String,
    /// The signal that decided the kind, or `None` when nothing did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl ContentKind {
    pub fn unknown() -> Self {
        Self {
            kind: "unknown".into(),
            source: None,
        }
    }
    pub fn is_unknown(&self) -> bool {
        self.kind == "unknown" || self.kind.is_empty()
    }
    pub fn new(kind: &str, source: &str) -> Self {
        Self {
            kind: kind.into(),
            source: Some(source.into()),
        }
    }
}

/// The typed details of one video: the fields a caller reads from the player model and from
/// the `video` operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Video {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_title: Option<String>,
    /// Seconds, or `None` when YouTube gave no usable duration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    /// YouTube's publish date as given: a date or a full timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_date: Option<String>,
    /// Unix seconds, only when the publish date carries a time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<u64>,
    #[serde(default)]
    pub content_kind: ContentKind,
    #[serde(default)]
    pub is_private: bool,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default)]
    pub is_live_content: bool,
    #[serde(default)]
    pub is_upcoming: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_start: Option<u64>,
    #[serde(default)]
    pub availability: Playability,
    #[serde(default)]
    pub thumbnails: Vec<Thumbnail>,
    /// Format dimensions and durations without media URLs.
    #[serde(default)]
    pub formats: Vec<FormatSummary>,
    #[serde(default)]
    pub chapters: Vec<Chapter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storyboard: Option<Storyboard>,
    /// Whether the answer came from the account credential.
    #[serde(default)]
    pub authenticated: bool,
    /// Which sources contributed, for example `["player", "watch_page"]`.
    #[serde(default)]
    pub sources: Vec<String>,
    /// Optional enrichment that failed or was skipped, as `<source>: <code>`. An empty list
    /// means every source the answer used was complete.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Video {
    pub fn empty(id: &str) -> Self {
        Self {
            id: id.to_string(),
            title: None,
            description: None,
            channel_id: None,
            channel_title: None,
            duration_seconds: None,
            published_date: None,
            published_at: None,
            content_kind: ContentKind::unknown(),
            is_private: false,
            is_live: false,
            is_live_content: false,
            is_upcoming: false,
            scheduled_start: None,
            availability: Playability::default(),
            thumbnails: Vec::new(),
            formats: Vec::new(),
            chapters: Vec::new(),
            storyboard: None,
            authenticated: false,
            sources: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

/// The typed media and presentation metadata of one player response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Playback {
    pub video_id: String,
    /// Seconds, or `None` when YouTube gave no usable duration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<f64>,
    pub formats: Vec<StreamFormat>,
    /// The address YouTube credits a watch of the video to the account by.
    pub watchtime_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hls_manifest_url: Option<String>,
    /// YouTube's own HLS manifest address when `hls_manifest_url` names the core's delivery
    /// origin instead; `None` when the two are the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hls_manifest_url: Option<String>,
    /// Conservative Unix expiry of the returned media URLs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// When the player answer was received, for relative expiry on a reparse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub received_at: Option<u64>,
    /// The `signatureTimestamp` the player request carried; `resolve` uses the TV player
    /// script that embeds this value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_timestamp: Option<i64>,
    #[serde(default)]
    pub request_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub authenticated: bool,
    #[serde(default)]
    pub playability: Playability,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default)]
    pub is_live_content: bool,
    #[serde(default)]
    pub is_upcoming: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_start: Option<u64>,
    #[serde(default)]
    pub is_private: bool,
    #[serde(default)]
    pub content_kind: ContentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<u64>,
    #[serde(default)]
    pub thumbnails: Vec<Thumbnail>,
    #[serde(default)]
    pub chapters: Vec<Chapter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storyboard: Option<Storyboard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening_thumbnail: Option<Thumbnail>,
    #[serde(default)]
    pub captions: Vec<CaptionTrack>,
    #[serde(default)]
    pub sources: Vec<String>,
    /// Optional enrichment that failed or was skipped; empty when complete.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Playback {
    /// The video record this playback carries.
    pub fn video(&self) -> Video {
        Video {
            id: self.video_id.clone(),
            title: self.title.clone(),
            description: self.description.clone(),
            channel_id: self.channel_id.clone(),
            channel_title: self.channel_title.clone(),
            duration_seconds: self.duration_seconds,
            published_date: self.published_date.clone(),
            published_at: self.published_at,
            content_kind: self.content_kind.clone(),
            is_private: self.is_private,
            is_live: self.is_live,
            is_live_content: self.is_live_content,
            is_upcoming: self.is_upcoming,
            scheduled_start: self.scheduled_start,
            availability: self.playability.clone(),
            thumbnails: self.thumbnails.clone(),
            formats: self.formats.iter().map(FormatSummary::from).collect(),
            chapters: self.chapters.clone(),
            storyboard: self.storyboard.clone(),
            authenticated: self.authenticated,
            sources: self.sources.clone(),
            warnings: self.warnings.clone(),
        }
    }
}

/// One media address that still carries an `n` challenge or an encrypted signature.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Challenge {
    /// The format itag, or `hls` for the manifest address.
    pub itag: String,
    /// The `n` values the address carries.
    pub n: Vec<String>,
    /// The signature the address needs, with its raw `s` value, when the format still
    /// carries an encrypted signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<SignatureChallenge>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignatureChallenge {
    pub sp: String,
    pub s: String,
}

impl Playback {
    /// Every address in this playback that still needs a solved `n` or signature.
    pub fn challenges(&self) -> Vec<Challenge> {
        let mut challenges = Vec::new();
        for format in &self.formats {
            let (url, signature) = match (&format.url, &format.cipher) {
                (Some(url), _) => (Some(url.as_str()), None),
                (None, Some(cipher)) => (
                    Some(cipher.url.as_str()),
                    cipher.s.as_ref().map(|s| SignatureChallenge {
                        sp: cipher.sp.clone().unwrap_or_else(|| "signature".into()),
                        s: s.clone(),
                    }),
                ),
                (None, None) => (None, None),
            };
            let n = url.map(crate::urls::n_values).unwrap_or_default();
            if !n.is_empty() || signature.is_some() {
                challenges.push(Challenge {
                    itag: format.itag.clone(),
                    n,
                    signature,
                });
            }
        }
        if let Some(url) = &self.hls_manifest_url {
            let n = crate::urls::n_values(url);
            if !n.is_empty() {
                challenges.push(Challenge {
                    itag: "hls".into(),
                    n,
                    signature: None,
                });
            }
        }
        challenges
    }

    /// The addresses whose `n` or signature has no solution in the supplied maps.
    pub fn unresolved(
        &self,
        n: &BTreeMap<String, String>,
        signatures: &BTreeMap<String, String>,
    ) -> Vec<Challenge> {
        self.challenges()
            .into_iter()
            .filter_map(|challenge| {
                let missing_n = challenge
                    .n
                    .iter()
                    .filter(|value| !n.contains_key(*value))
                    .cloned()
                    .collect::<Vec<_>>();
                let signature = challenge
                    .signature
                    .filter(|signature| !signatures.contains_key(&signature.s));
                (!missing_n.is_empty() || signature.is_some()).then_some(Challenge {
                    n: missing_n,
                    signature,
                    ..challenge
                })
            })
            .collect()
    }

    /// Applies solved `n` values and solved signatures to every address, returning the final
    /// playback with a `url` on each format and the HLS manifest address. `n` maps a raw `n`
    /// value to its solved value; `signatures` maps a raw `s` value to its solved signature.
    /// A ciphered format whose signature is not yet solved keeps its `cipher` (its `url`
    /// still carries the unsolved `n` and no signature) so a later `resolve` can complete it.
    pub fn resolve(
        &self,
        n: &BTreeMap<String, String>,
        signatures: &BTreeMap<String, String>,
    ) -> Playback {
        let resolve_url = |url: &str| crate::urls::replace_n(url, n);
        let formats = self
            .formats
            .iter()
            .map(|format| {
                let mut format = format.clone();
                // A format that still carries a cipher is resolved from the cipher even
                // when a previous resolve already promoted its address, so the signature is
                // applied once it is solved and the pending cipher is kept until then.
                match format.cipher.take() {
                    Some(cipher) => {
                        let solved = cipher.s.as_deref().and_then(|s| signatures.get(s));
                        let signed = solved
                            .map(|signature| {
                                crate::urls::append_signature(
                                    &cipher.url,
                                    cipher.sp.as_deref(),
                                    signature,
                                )
                            })
                            .unwrap_or_else(|| cipher.url.clone());
                        let url = resolve_url(&signed);
                        if format.expires_at.is_none() {
                            format.expires_at = crate::urls::expire(&url);
                        }
                        format.url = Some(url);
                        if solved.is_none() && cipher.s.is_some() {
                            format.cipher = Some(cipher);
                        }
                    }
                    None => {
                        if let Some(url) = format.url.take() {
                            format.url = Some(resolve_url(&url));
                        }
                    }
                }
                format
            })
            .collect::<Vec<_>>();
        let hls_manifest_url = self.hls_manifest_url.as_deref().map(resolve_url);
        let expires_at = self
            .expires_at
            .into_iter()
            .chain(formats.iter().filter_map(|format| format.expires_at))
            .min();
        Playback {
            formats,
            hls_manifest_url,
            expires_at,
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Playability {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub messages: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptionTrack {
    pub id: String,
    pub language_code: String,
    pub label: String,
    pub url: String,
    pub is_auto_generated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioTrack {
    pub id: String,
    pub language_code: String,
    pub label: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub is_original: bool,
    #[serde(default)]
    pub is_dubbed: bool,
    #[serde(default)]
    pub is_descriptive: bool,
    #[serde(default)]
    pub is_drc: bool,
}

/// The dimensions and timing of one format, without its media address.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormatSummary {
    pub itag: String,
    pub content: String,
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codecs: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approx_duration_ms: Option<f64>,
}

impl From<&StreamFormat> for FormatSummary {
    fn from(format: &StreamFormat) -> Self {
        Self {
            itag: format.itag.clone(),
            content: format.content.clone(),
            mime_type: format.mime_type.clone(),
            codecs: format.codecs.clone(),
            width: format.width,
            height: format.height,
            fps: format.fps,
            bitrate: format.bitrate,
            approx_duration_ms: format.approx_duration_ms,
        }
    }
}

/// A format that carries only an encrypted signature: its address and challenge parameters,
/// with no directly playable URL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cipher {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sp: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamFormat {
    pub itag: String,
    /// The direct media address, or `None` when the format has only a `cipher`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cipher: Option<Cipher>,
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_bitrate: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approx_duration_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_sample_rate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_channels: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_range: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_range: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_length: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codecs: Option<String>,
    /// `progressive`, `video_only` or `audio_only`.
    pub content: String,
    #[serde(default)]
    pub is_drc: bool,
    /// YouTube's Voice Boost copy of a track. It is offered to an account without an `isDrc` flag.
    #[serde(default)]
    pub is_voice_boost: bool,
    /// The integrated loudness YouTube measured for this format's audio, in LKFS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness_lkfs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_transfer: Option<String>,
    #[serde(default)]
    pub drm_families: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_track: Option<AudioTrack>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

/// Parses a player response into the shared typed playback model. No other page is requested.
pub fn parse_player(value: &Value) -> Result<Playback> {
    parse_player_with_id(value, None)
}

/// Parses a player response, using `fallback_id` when a refused answer names no video.
pub fn parse_player_with_id(value: &Value, fallback_id: Option<&str>) -> Result<Playback> {
    if !value.is_object() {
        return Err(Error::InvalidResponse(
            "The player answer is not a JSON object.".into(),
        ));
    }
    let details = &value["videoDetails"];
    let microformat = &value["microformat"]["playerMicroformatRenderer"];
    let status = value["playabilityStatus"]["status"]
        .as_str()
        .unwrap_or_default();
    let verdict = !status.is_empty() && status != "OK";
    // A refusal (`LOGIN_REQUIRED`, `LIVE_STREAM_OFFLINE`, ...) and an `OK` answer that omits
    // the id are both answered about the video the caller asked for. An object with no status
    // at all is not a player answer.
    let answers_for_request = verdict || status == "OK";
    let named_video = details["videoId"]
        .as_str()
        .or_else(|| value["currentVideoEndpoint"]["watchEndpoint"]["videoId"].as_str());
    // The fallback names a refused answer that names no video; it never overrides the video
    // the answer itself names. A named video that disagrees with the requested one is an
    // answer about a different video, not this one.
    let video_id = match (named_video, fallback_id.filter(|id| !id.is_empty())) {
        (Some(named), Some(requested)) if named != requested => {
            return Err(Error::InvalidResponse(format!(
                "The player answer names {named}, not {requested}."
            )));
        }
        (Some(named), _) => named.to_string(),
        (None, Some(requested)) if answers_for_request => requested.to_string(),
        (None, _) if verdict => String::new(),
        (None, _) => {
            return Err(Error::InvalidResponse(
                "The player answer names no video.".into(),
            ));
        }
    };
    let duration = duration(details, microformat, value);
    let mut formats = Vec::new();
    // The progressive file in a SABR answer is independently gated. Its signature
    // and n values have no bearing on the loopback delivery's media.
    let delivered = value["delivery_transport"] == "sabr"
        && value["delivery_manifest_url"].is_string()
        && value["delivery_manifest_url"] == value["streamingData"]["hlsManifestUrl"];
    let lists = if delivered {
        [("", &value["delivery_formats"]), ("", &Value::Null)]
    } else {
        [
            ("progressive", &value["streamingData"]["formats"]),
            ("", &value["streamingData"]["adaptiveFormats"]),
        ]
    };
    for (content, list) in lists {
        for raw in list.as_array().into_iter().flatten() {
            let format = stream_format(raw, content, &value["playerConfig"]["audioConfig"]);
            if format.url.is_some() || format.cipher.is_some() {
                formats.push(format);
            }
        }
    }

    let playability = playability(&value["playabilityStatus"]);
    let live_details = &microformat["liveBroadcastDetails"];
    let is_live = details["isLive"].as_bool().unwrap_or(false)
        || live_details["isLiveNow"].as_bool().unwrap_or(false)
        || playability.status == "LIVE";
    let is_live_content = details["isLiveContent"].as_bool().unwrap_or(false);
    let is_upcoming = upcoming(
        details["isUpcoming"].as_bool(),
        is_live_content,
        live_details,
        &playability.status,
    );
    let scheduled_start = timestamp(live_details["startTimestamp"].as_str());
    let timeline = chapters::timeline(value, duration);
    let title = text_or_str(&details["title"]).or_else(|| text_or_str(&microformat["title"]));
    let description = details["shortDescription"]
        .as_str()
        .map(str::to_string)
        .or_else(|| text_or_str(&microformat["description"]));
    let channel_id = details["channelId"]
        .as_str()
        .map(str::to_string)
        .or_else(|| {
            microformat["externalChannelId"]
                .as_str()
                .map(str::to_string)
        });
    let channel_title = details["author"]
        .as_str()
        .map(str::to_string)
        .or_else(|| microformat["ownerChannelName"].as_str().map(str::to_string));
    let published_date = microformat["publishDate"]
        .as_str()
        .or_else(|| microformat["uploadDate"].as_str())
        .map(str::to_string);
    let published_at = published_date
        .as_deref()
        .and_then(|date| timestamp(Some(date)));
    let thumbnails = chapters::thumbnails(&value["videoDetails"]["thumbnail"]["thumbnails"]);
    let content_kind = content_kind(is_live_content, is_live, is_upcoming, microformat, &formats);
    let is_private =
        details["isPrivate"].as_bool().unwrap_or(false) || private_refusal(&playability);
    let mut expires_at = expiry(value, &formats);
    if delivered && let Some(expiry) = value["delivery_expires_at"].as_u64() {
        expires_at = Some(expires_at.map_or(expiry, |old| old.min(expiry)));
    }
    Ok(Playback {
        video_id,
        duration_seconds: duration,
        formats,
        watchtime_url: value["playbackTracking"]["videostatsWatchtimeUrl"]["baseUrl"]
            .as_str()
            .map(str::to_string),
        hls_manifest_url: value["streamingData"]["hlsManifestUrl"]
            .as_str()
            .map(str::to_string),
        source_hls_manifest_url: None,
        expires_at,
        received_at: value["received_at"].as_u64(),
        signature_timestamp: value["signature_timestamp"].as_i64().filter(|value| *value > 0),
        request_headers: value["request_headers"]
            .as_object()
            .into_iter()
            .flat_map(|headers| {
                headers.iter().filter_map(|(name, value)| {
                    value
                        .as_str()
                        .map(|value| (name.clone(), value.to_string()))
                })
            })
            .collect(),
        authenticated: value["authenticated"].as_bool().unwrap_or(false),
        playability,
        is_live,
        is_live_content,
        is_upcoming,
        scheduled_start,
        is_private,
        content_kind,
        title,
        description,
        channel_id,
        channel_title,
        published_date,
        published_at,
        thumbnails,
        chapters: timeline.chapters,
        storyboard: timeline.storyboard,
        opening_thumbnail: timeline.opening_thumbnail,
        captions: captions(value),
        sources: vec!["player".into()],
        warnings: Vec::new(),
    })
}

/// SABR adaptive tracks carry the same metadata as file formats, without per-track URLs.
pub(crate) fn stream_format(format: &Value, content: &str, audio_config: &Value) -> StreamFormat {
    let direct = format["url"].as_str();
    let cipher = cipher(&format["signatureCipher"]);
    let mime_type = format["mimeType"].as_str().unwrap_or("").to_string();
    let content = if content.is_empty() {
        if mime_type.starts_with("audio") {
            "audio_only"
        } else {
            "video_only"
        }
    } else {
        content
    };
    let expires_at = cipher
        .as_ref()
        .and_then(|cipher| crate::urls::expire(&cipher.url))
        .or_else(|| direct.and_then(crate::urls::expire));
    StreamFormat {
        itag: format["itag"]
            .as_i64()
            .map(|itag| itag.to_string())
            .unwrap_or_default(),
        url: direct.map(str::to_string),
        cipher,
        mime_type: mime_type.clone(),
        width: format["width"].as_i64(),
        height: format["height"].as_i64(),
        fps: format["fps"].as_f64(),
        bitrate: format["bitrate"].as_i64(),
        average_bitrate: format["averageBitrate"].as_i64(),
        approx_duration_ms: number(&format["approxDurationMs"]),
        audio_sample_rate: number(&format["audioSampleRate"]).map(|value| value as u32),
        audio_channels: format["audioChannels"].as_i64().map(|value| value as u32),
        init_range: byte_range(&format["initRange"]),
        index_range: byte_range(&format["indexRange"]),
        content_length: number(&format["contentLength"])
            .map(|value| value as i64)
            .or_else(|| {
                direct
                    .and_then(|url| Url::parse(url).ok())
                    .and_then(|url| {
                        url.query_pairs()
                            .find(|(key, _)| key == "clen")?
                            .1
                            .parse::<u64>()
                            .ok()
                    })
                    .map(|value| value as i64)
            }),
        codecs: codecs(&mime_type),
        content: content.to_string(),
        is_drc: format["isDrc"].as_bool().unwrap_or(false),
        is_voice_boost: is_voice_boost(format),
        loudness_lkfs: if content == "video_only" {
            None
        } else {
            loudness(format, audio_config)
        },
        color_transfer: format["colorInfo"]["transferCharacteristics"]
            .as_str()
            .map(str::to_string),
        drm_families: format["drmFamilies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|family| family.as_str().map(str::to_string))
            .collect(),
        audio_track: audio_track(format),
        expires_at,
    }
}

/// The kind from a player answer or watch page: stream, short, movie, video or unknown.
/// No title, duration, thumbnail shape or channel name decides it.
pub fn content_kind(
    is_live_content: bool,
    is_live: bool,
    is_upcoming: bool,
    microformat: &Value,
    formats: &[StreamFormat],
) -> ContentKind {
    if is_live_content || is_live || is_upcoming {
        return ContentKind::new("stream", "is_live_content");
    }
    if microformat["category"].as_str() == Some("Movies") {
        return ContentKind::new("movie", "category");
    }
    let portrait = formats.iter().any(|format| {
        format.content != "audio_only"
            && format.width.is_some_and(|width| width > 0)
            && format.height.is_some_and(|height| height > 0)
            && format.width < format.height
    });
    if microformat["isShortsEligible"].as_bool() == Some(true) && portrait {
        return ContentKind::new("short", "shorts_eligible");
    }
    if microformat["category"].is_string() || microformat["publishDate"].is_string() {
        return ContentKind::new("video", "video_details");
    }
    ContentKind::unknown()
}

/// Whether a live-broadcast record has yet to start. An archived stream reports
/// `isLiveNow: false` and an end time; a started stream with an end time is never upcoming.
/// An explicit `isUpcoming` flag stands; an offline live status stands unless the record
/// carries an end time or a start already in the past.
pub fn upcoming(
    explicit: Option<bool>,
    is_live_content: bool,
    live_details: &Value,
    playability_status: &str,
) -> bool {
    if explicit == Some(true) {
        return true;
    }
    let has_ended = live_details["endTimestamp"].is_string();
    let is_live_now = live_details["isLiveNow"].as_bool();
    let started =
        timestamp(live_details["startTimestamp"].as_str()).is_some_and(|start| start <= now());
    if has_ended || is_live_now == Some(true) {
        return false;
    }
    let live_shape = is_live_content && is_live_now == Some(false);
    let offline = playability_status == "LIVE_STREAM_OFFLINE";
    (live_shape || offline) && !started
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn duration(details: &Value, microformat: &Value, value: &Value) -> Option<f64> {
    let candidates = [
        number(&details["lengthSeconds"]),
        number(&microformat["lengthSeconds"]),
    ];
    if let Some(seconds) = candidates
        .into_iter()
        .flatten()
        .find(|seconds| seconds.is_finite() && *seconds > 0.0)
    {
        return Some(seconds);
    }
    let streaming = &value["streamingData"];
    streaming["formats"]
        .as_array()
        .into_iter()
        .chain(streaming["adaptiveFormats"].as_array())
        .flatten()
        .filter_map(|format| number(&format["approxDurationMs"]))
        .find(|ms| ms.is_finite() && *ms >= 1000.0)
        .map(|ms| (ms / 1000.0).round())
}

fn cipher(value: &Value) -> Option<Cipher> {
    let raw = value.as_str()?;
    let mut url = None;
    let mut s = None;
    let mut sp = None;
    for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
        match key.as_ref() {
            "url" => url = Some(value.into_owned()),
            "s" => s = Some(value.into_owned()),
            "sp" => sp = Some(value.into_owned()),
            _ => {}
        }
    }
    Some(Cipher { url: url?, s, sp })
}

/// A `text` object: a plain string, `simpleText`, `runs` or `content`.
pub fn text_or_str(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_string)
        .or_else(|| value["simpleText"].as_str().map(str::to_string))
        .or_else(|| value["content"].as_str().map(str::to_string))
        .or_else(|| {
            let runs = value["runs"].as_array()?;
            let text = runs
                .iter()
                .filter_map(|run| run["text"].as_str())
                .collect::<String>();
            (!text.is_empty()).then_some(text)
        })
}

/// Whether a refusal is YouTube's explicit statement that the video is private. A generic
/// sign-in, age or bot gate does not say so and stays `false`.
pub fn private_refusal(playability: &Playability) -> bool {
    if playability.status.is_empty() || playability.status == "OK" {
        return false;
    }
    playability
        .reason
        .iter()
        .chain(playability.messages.iter())
        .any(|text| {
            let lowered = text
                .to_ascii_lowercase()
                .replace(['\u{2019}', '\u{2018}'], "'");
            lowered.contains("this video is private")
                || lowered.contains("video is private")
                || lowered.contains("private video")
        })
}

fn playability(value: &Value) -> Playability {
    let reason = value["reason"]
        .as_str()
        .map(str::to_string)
        .or_else(|| text_or_str(&value["errorScreen"]["playerErrorMessageRenderer"]["reason"]));
    let messages = value["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message.as_str().map(str::to_string))
        .collect();
    Playability {
        status: value["status"].as_str().unwrap_or_default().to_string(),
        reason,
        messages,
    }
}

/// Parses an RFC 3339 timestamp into Unix seconds. A date with no time yields `None`, so a
/// date-only value is never shifted by a timezone.
pub fn timestamp(value: Option<&str>) -> Option<u64> {
    let value = value?.trim();
    let (date, rest) = value.split_once('T')?;
    let mut date_parts = date.split('-');
    let year = date_parts.next()?.parse::<i64>().ok()?;
    let month = date_parts.next()?.parse::<i64>().ok()?;
    let day = date_parts.next()?.parse::<i64>().ok()?;
    if date_parts.next().is_some()
        || !(1..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
    {
        return None;
    }
    let (clock, offset) = match rest.find(['+', '-']) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest.trim_end_matches(['Z', 'z']), ""),
    };
    let mut time_parts = clock.split(':');
    let hour = time_parts.next()?.parse::<i64>().ok()?;
    let minute = time_parts.next()?.parse::<i64>().ok()?;
    let second = time_parts
        .next()
        .unwrap_or("0")
        .split('.')
        .next()?
        .parse::<i64>()
        .ok()?;
    if time_parts.next().is_some() || !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return None;
    }
    if !(0..=60).contains(&second) {
        return None;
    }
    let mut seconds = days_from_civil(year, month, day)
        .checked_mul(86_400)?
        .checked_add(hour * 3600)?
        .checked_add(minute * 60)?
        .checked_add(second)?;
    if !offset.is_empty() {
        let (sign, clock) = offset.split_at_checked(1)?;
        let (oh, om) = clock.split_once(':')?;
        let (oh, om) = (oh.parse::<i64>().ok()?, om.parse::<i64>().ok()?);
        if !(0..=23).contains(&oh) || !(0..=59).contains(&om) {
            return None;
        }
        let delta = oh * 3600 + om * 60;
        seconds = if sign == "+" {
            seconds.checked_sub(delta)?
        } else {
            seconds.checked_add(delta)?
        };
    }
    u64::try_from(seconds).ok()
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `xtags` is base64 protobuf: repeated key and value pairs, here `vb` = `1`.
fn is_voice_boost(format: &Value) -> bool {
    format["xtags"]
        .as_str()
        .and_then(|tags| URL_SAFE_NO_PAD.decode(tags.trim_end_matches('=')).ok())
        .is_some_and(|tags| tags.windows(7).any(|pair| pair == b"\x0a\x02vb\x12\x011"))
}

/// The format's own measurement, then the whole video's. `loudnessDb` is relative to YouTube's
/// -14 LKFS target.
fn loudness(format: &Value, audio_config: &Value) -> Option<f64> {
    let absolute = "trackAbsoluteLoudnessLkfs";
    let relative = "loudnessDb";
    format[absolute]
        .as_f64()
        .or_else(|| audio_config[absolute].as_f64())
        .or_else(|| {
            format[relative]
                .as_f64()
                .or_else(|| audio_config[relative].as_f64())
                .map(|db| db - 14.0)
        })
}

fn audio_track(format: &Value) -> Option<AudioTrack> {
    let track = &format["audioTrack"];
    let id = track["id"].as_str()?.to_string();
    let label = track["displayName"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let is_default = track["audioIsDefault"].as_bool().unwrap_or(false);
    let is_original = is_default || label.to_lowercase().contains("original");
    let is_descriptive = label.to_lowercase().contains("descriptive");
    Some(AudioTrack {
        language_code: id.split('.').next().unwrap_or_default().to_string(),
        id,
        label,
        is_default,
        is_original,
        is_dubbed: !is_original && !is_descriptive,
        is_descriptive,
        is_drc: format["isDrc"].as_bool().unwrap_or(false),
    })
}

fn captions(value: &Value) -> Vec<CaptionTrack> {
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    value["captions"]["playerCaptionsTracklistRenderer"]["captionTracks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|track| {
            let language = track["languageCode"].as_str()?.to_string();
            let generated = track["kind"].as_str() == Some("asr");
            let mut url = Url::parse(track["baseUrl"].as_str()?).ok()?;
            let parameters = url
                .query_pairs()
                .filter(|(name, _)| name != "fmt")
                .map(|(name, value)| (name.into_owned(), value.into_owned()))
                .collect::<Vec<_>>();
            url.query_pairs_mut()
                .clear()
                .extend_pairs(parameters)
                .append_pair("fmt", "vtt");
            // The track's own `vssId` (such as `.en` or `a.en`) distinguishes tracks that
            // share a language; a repeated id still gets a numbered suffix.
            let base_id = track["vssId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if generated {
                        format!("auto-{language}")
                    } else {
                        language.clone()
                    }
                });
            let count = seen.entry(base_id.clone()).or_insert(0);
            *count += 1;
            let id = if *count == 1 {
                base_id
            } else {
                format!("{base_id}-{count}")
            };
            Some(CaptionTrack {
                id,
                label: track["name"]["simpleText"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        track["name"]["runs"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|run| run["text"].as_str())
                            .collect()
                    }),
                language_code: language,
                url: url.to_string(),
                is_auto_generated: generated,
            })
        })
        .collect()
}

fn expiry(value: &Value, formats: &[StreamFormat]) -> Option<u64> {
    let from_urls = value["streamingData"]["hlsManifestUrl"]
        .as_str()
        .into_iter()
        .chain(formats.iter().flat_map(|format| {
            [
                format.url.as_deref(),
                format.cipher.as_ref().map(|cipher| cipher.url.as_str()),
            ]
            .into_iter()
            .flatten()
        }))
        .filter_map(crate::urls::expire)
        .min();
    let fallback = number(&value["streamingData"]["expiresInSeconds"]).map(|seconds| {
        // Relative expiry counts from when the answer was received, so reparsing a cached
        // answer does not extend it.
        let received = value["received_at"].as_u64().unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        });
        received.saturating_add((seconds as u64).saturating_sub(120))
    });
    match (from_urls, fallback) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    }
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

fn byte_range(value: &Value) -> Option<String> {
    let start = value["start"]
        .as_str()
        .map(str::to_string)
        .or_else(|| value["start"].as_i64().map(|v| v.to_string()))?;
    let end = value["end"]
        .as_str()
        .map(str::to_string)
        .or_else(|| value["end"].as_i64().map(|v| v.to_string()))?;
    Some(format!("{start}-{end}"))
}

fn codecs(mime_type: &str) -> Option<String> {
    let start = mime_type.find("codecs=\"")? + "codecs=\"".len();
    let rest = &mime_type[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}
