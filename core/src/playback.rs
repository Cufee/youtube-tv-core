use crate::chapters;
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

pub use crate::chapters::{Chapter, SpriteCrop, Storyboard, Thumbnail};

/// The typed media and presentation metadata of one player response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Playback {
    pub video_id: String,
    pub duration_seconds: f64,
    pub formats: Vec<StreamFormat>,
    /// The address YouTube credits a watch of the video to the account by.
    pub watchtime_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hls_manifest_url: Option<String>,
    /// Conservative Unix expiry of the returned media URLs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub request_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub authenticated: bool,
    #[serde(default)]
    pub playability: Playability,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default)]
    pub is_upcoming: bool,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub chapters: Vec<Chapter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storyboard: Option<Storyboard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening_thumbnail: Option<Thumbnail>,
    #[serde(default)]
    pub captions: Vec<CaptionTrack>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Playability {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamFormat {
    pub itag: String,
    pub url: String,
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
    let details = &value["videoDetails"];
    let named_video = details["videoId"]
        .as_str()
        .or_else(|| value["currentVideoEndpoint"]["watchEndpoint"]["videoId"].as_str());
    // A challenge or unavailable answer carries only playability, so it still parses as a
    // playback with its status rather than as an unreadable answer.
    let status = value["playabilityStatus"]["status"].as_str().unwrap_or_default();
    let verdict = !status.is_empty() && status != "OK";
    let video_id = match named_video {
        Some(video_id) => video_id,
        None if verdict => "",
        None => return Err(Error::InvalidResponse("The player answer names no video.".into())),
    };
    let duration = number(&details["lengthSeconds"]).unwrap_or(0.0);
    let mut formats = Vec::new();
    for (content, list) in [
        ("progressive", &value["streamingData"]["formats"]),
        ("", &value["streamingData"]["adaptiveFormats"]),
    ] {
        for format in list.as_array().cloned().unwrap_or_default() {
            let Some(url) = format["url"].as_str() else {
                continue;
            };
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
            formats.push(StreamFormat {
                itag: format["itag"]
                    .as_i64()
                    .map(|itag| itag.to_string())
                    .unwrap_or_default(),
                url: url.to_string(),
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
                    .or_else(|| query_number(url, "clen").map(|value| value as i64)),
                codecs: codecs(&mime_type),
                content: content.to_string(),
                is_drc: format["isDrc"].as_bool().unwrap_or(false),
                color_transfer: format["colorInfo"]["transferCharacteristics"]
                    .as_str()
                    .map(str::to_string),
                drm_families: format["drmFamilies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|family| family.as_str().map(str::to_string))
                    .collect(),
                audio_track: audio_track(&format),
                expires_at: query_number(url, "expire"),
            });
        }
    }

    let timeline = chapters::timeline(value, duration);
    Ok(Playback {
        video_id: video_id.to_string(),
        duration_seconds: duration,
        formats: formats.clone(),
        watchtime_url: value["playbackTracking"]["videostatsWatchtimeUrl"]["baseUrl"]
            .as_str()
            .map(str::to_string),
        hls_manifest_url: value["streamingData"]["hlsManifestUrl"]
            .as_str()
            .map(str::to_string),
        expires_at: expiry(value, &formats),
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
        playability: Playability {
            status: value["playabilityStatus"]["status"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            reason: value["playabilityStatus"]["reason"]
                .as_str()
                .or_else(|| {
                    value["playabilityStatus"]["errorScreen"]["playerErrorMessageRenderer"]
                        ["reason"]["simpleText"]
                        .as_str()
                })
                .or_else(|| {
                    value["playabilityStatus"]["errorScreen"]["playerErrorMessageRenderer"]
                        ["reason"]["runs"][0]["text"]
                        .as_str()
                })
                .map(str::to_string),
        },
        is_live: details["isLive"].as_bool().unwrap_or(false),
        is_upcoming: details["isUpcoming"].as_bool().unwrap_or(false),
        title: details["title"].as_str().map(str::to_string),
        chapters: timeline.chapters,
        storyboard: timeline.storyboard,
        opening_thumbnail: timeline.opening_thumbnail,
        captions: captions(value),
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
            Some(CaptionTrack {
                id: if generated {
                    format!("auto-{language}")
                } else {
                    language.clone()
                },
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
        .chain(formats.iter().map(|format| format.url.as_str()))
        .filter_map(|url| query_number(url, "expire"))
        .min();
    let fallback = number(&value["streamingData"]["expiresInSeconds"]).map(|seconds| {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        now.saturating_add((seconds as u64).saturating_sub(120))
    });
    match (from_urls, fallback) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    }
}

fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

fn query_number(url: &str, name: &str) -> Option<u64> {
    Url::parse(url)
        .ok()?
        .query_pairs()
        .find(|(key, _)| key == name)?
        .1
        .parse()
        .ok()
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
