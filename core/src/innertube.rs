use std::sync::OnceLock;
use std::time::Duration;

use crate::auth::Config;
use crate::error::{Error, Result};
use crate::{CLIENT_NAME, CLIENT_NUMBER, CLIENT_SCREEN, CLIENT_VERSION, Session, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::form_urlencoded::Serializer as FormSerializer;

/// The streams of one video, as YouTube's TV client gives them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Playback {
    pub video_id: String,
    pub duration_seconds: f64,
    pub formats: Vec<StreamFormat>,
    /// The address YouTube credits a watch of the video to the account by.
    pub watchtime_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamFormat {
    pub itag: String,
    pub url: String,
    pub mime_type: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub fps: Option<f64>,
    pub bitrate: Option<i64>,
    pub init_range: Option<String>,
    pub index_range: Option<String>,
    pub content_length: Option<i64>,
    pub codecs: Option<String>,
    /// `progressive`, `video_only` or `audio_only`.
    pub content: String,
}

/// Asks YouTube which account a session belongs to. The answer also names the account's page.
pub fn accounts_list(config: &Config, session: &Session) -> Result<Value> {
    call(
        config,
        Some(session),
        "account/accounts_list",
        &json!({"accountReadMask": {
            "returnOwner": true,
            "returnBrandAccounts": true,
            "returnPersonaAccounts": false,
        }}),
        "",
        CLIENT_VERSION,
        USER_AGENT,
    )
}

/// Asks for a video as the TV client. `signature_timestamp` is the five-digit value inside the
/// older TV app's player script.
pub fn player(
    config: &Config,
    session: &Session,
    video_id: &str,
    visitor_data: &str,
    signature_timestamp: i64,
    html5_preference: &str,
) -> Result<Value> {
    call(
        config,
        Some(session),
        "player",
        &json!({
            "videoId": video_id,
            "contentCheckOk": true,
            "racyCheckOk": true,
            "playbackContext": {"contentPlaybackContext": {
                "html5Preference": html5_preference,
                "signatureTimestamp": signature_timestamp,
            }},
        }),
        visitor_data,
        CLIENT_VERSION,
        USER_AGENT,
    )
}

/// Asks for a page of YouTube's TV catalog: home, subscriptions, a channel, a playlist, or a
/// continuation. `body` carries the browse id, params or continuation the TV app sends.
pub fn browse(
    config: &Config,
    session: Option<&Session>,
    body: &Value,
    visitor_data: &str,
    client_version: &str,
    user_agent: &str,
) -> Result<Value> {
    call(config, session, "browse", body, visitor_data, client_version, user_agent)
}

/// Asks YouTube's TV search for `query`.
pub fn search(
    config: &Config,
    session: Option<&Session>,
    body: &Value,
    visitor_data: &str,
    client_version: &str,
    user_agent: &str,
) -> Result<Value> {
    call(config, session, "search", body, visitor_data, client_version, user_agent)
}

/// Asks for the page that accompanies a video: its details, the viewer's rating and related
/// videos. `body` names the video.
pub fn next(
    config: &Config,
    session: Option<&Session>,
    body: &Value,
    visitor_data: &str,
    client_version: &str,
    user_agent: &str,
) -> Result<Value> {
    call(config, session, "next", body, visitor_data, client_version, user_agent)
}

/// One report to YouTube about a playing of a video, as its TV clients send it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchReport {
    /// `started` or `watched`.
    pub kind: WatchKind,
    pub video_id: String,
    /// YouTube's client playback nonce, the same in every report about one playing.
    pub playback_nonce: String,
    /// `ei`, `vm` and `of` from the watchtime address of the player answer.
    pub event_id: String,
    pub visitor_monitoring: String,
    pub origin: String,
    pub duration_seconds: f64,
    /// Marks the video as watched to its end.
    #[serde(default)]
    pub is_final: bool,
    /// The place a `started` report names.
    #[serde(default)]
    pub at_seconds: Option<f64>,
    /// The stretch a `watched` report names.
    #[serde(default)]
    pub from_seconds: Option<f64>,
    #[serde(default)]
    pub to_seconds: Option<f64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchKind {
    Started,
    Watched,
}

/// The address a watch report is sent to with GET. Exported so a host can show or test what
/// the core sends without giving it a network transport.
pub fn watch_report_url(site_base_url: &str, report: &WatchReport) -> String {
    let path = match report.kind {
        WatchKind::Started => "api/stats/playback",
        WatchKind::Watched => "api/stats/watchtime",
    };
    let mut query = FormSerializer::new(String::new());
    query.append_pair("ns", "yt");
    query.append_pair("ver", "2");
    if report.is_final {
        query.append_pair("final", "1");
    }
    query.append_pair("docid", &report.video_id);
    if !report.is_final {
        query.append_pair("len", &seconds(report.duration_seconds));
    }
    match report.kind {
        WatchKind::Started => {
            if !report.is_final {
                query.append_pair("cmt", &seconds(report.at_seconds.unwrap_or(0.0)));
            }
        }
        WatchKind::Watched => {
            query.append_pair("st", &seconds(report.from_seconds.unwrap_or(0.0)));
            query.append_pair("et", &seconds(report.to_seconds.unwrap_or(0.0)));
            if !report.is_final {
                query.append_pair("cmt", &seconds(report.to_seconds.unwrap_or(0.0)));
            }
        }
    }
    query
        .append_pair("cpn", &report.playback_nonce)
        .append_pair("ei", &report.event_id)
        .append_pair("vm", &report.visitor_monitoring)
        .append_pair("of", &report.origin);
    format!("{}/{path}?{}", site_base_url.trim_end_matches('/'), query.finish())
}

/// Sends one watch report as the account. The stats server credits the watch to the session.
pub fn watch_report(
    config: &Config,
    session: &Session,
    visitor_data: &str,
    report: &WatchReport,
) -> Result<u16> {
    let url = watch_report_url(&config.site_base_url, report);
    let mut request = agent().get(&url)
        .set("Accept", "*/*")
        .set("User-Agent", USER_AGENT)
        .set("Authorization", &format!("Bearer {}", session.access_token));
    if let Some(page_id) = &session.page_id {
        request = request.set("X-Goog-Pageid", page_id);
    }
    if !visitor_data.is_empty() {
        request = request.set("X-Goog-Visitor-Id", visitor_data);
    }
    let response = request.call().map_err(Error::from)?;
    let status = response.status();
    if !(200..300).contains(&status) {
        let message = response.into_string().unwrap_or_default();
        return Err(Error::Api { status: Some(status), message });
    }
    Ok(status)
}

fn call(
    config: &Config,
    session: Option<&Session>,
    command: &str,
    body: &Value,
    visitor_data: &str,
    client_version: &str,
    user_agent: &str,
) -> Result<Value> {
    let url = format!("{}/youtubei/v1/{command}?prettyPrint=false", config.auth_base_url);
    let mut request = agent().post(url.as_str())
        .set("Content-Type", "application/json")
        .set("Accept", "application/json")
        .set("User-Agent", user_agent)
        .set("Origin", "https://www.youtube.com")
        .set("Referer", "https://www.youtube.com/tv")
        .set("X-YouTube-Client-Name", CLIENT_NUMBER)
        .set("X-YouTube-Client-Version", client_version)
        .set("X-Goog-Visitor-Id", visitor_data);
    if let Some(session) = session {
        request = request.set("Authorization", &format!("Bearer {}", session.access_token));
        if let Some(page_id) = &session.page_id {
            request = request.set("X-Goog-Pageid", page_id);
        }
    }
    let body_with_context = request_body(body, visitor_data, client_version, user_agent);
    let response = request.send_json(&body_with_context).map_err(Error::from)?;
    let status = response.status();
    let text = response.into_string().map_err(|error| Error::Transport(error.to_string()))?;
    let value: Value = serde_json::from_str(&text)?;
    if !(200..300).contains(&status) {
        let message = value["error"]["message"]
            .as_str()
            .or_else(|| value["error_description"].as_str())
            .unwrap_or(&text)
            .to_string();
        return Err(Error::Api { status: Some(status), message });
    }
    Ok(value)
}

/// Reads the streams and the watch-tracking address out of a player answer.
pub fn parse_player(value: &Value) -> Result<Playback> {
    let details = &value["videoDetails"];
    let video_id = details["videoId"]
        .as_str()
        .or_else(|| value["currentVideoEndpoint"]["watchEndpoint"]["videoId"].as_str())
        .ok_or_else(|| Error::InvalidResponse("The player answer names no video.".into()))?;
    let duration = details["lengthSeconds"]
        .as_str()
        .and_then(|seconds| seconds.parse::<f64>().ok())
        .or_else(|| details["lengthSeconds"].as_f64())
        .unwrap_or(0.0);
    let mut formats = Vec::new();
    for (content, list) in [("progressive", &value["streamingData"]["formats"]), ("", &value["streamingData"]["adaptiveFormats"])] {
        for format in list.as_array().cloned().unwrap_or_default() {
            let Some(url) = format["url"].as_str() else { continue };
            let mime_type = format["mimeType"].as_str().unwrap_or("").to_string();
            let content = if content.is_empty() {
                if mime_type.starts_with("audio") { "audio_only" } else { "video_only" }
            } else {
                content
            };
            formats.push(StreamFormat {
                itag: format["itag"].as_i64().map(|itag| itag.to_string()).unwrap_or_default(),
                url: url.to_string(),
                mime_type: mime_type.clone(),
                width: format["width"].as_i64(),
                height: format["height"].as_i64(),
                fps: format["fps"].as_f64(),
                bitrate: format["bitrate"].as_i64(),
                init_range: byte_range(&format["initRange"]),
                index_range: byte_range(&format["indexRange"]),
                content_length: format["contentLength"]
                    .as_i64()
                    .or_else(|| format["contentLength"].as_str().and_then(|value| value.parse().ok())),
                codecs: codecs(&mime_type),
                content: content.to_string(),
            });
        }
    }
    Ok(Playback {
        video_id: video_id.to_string(),
        duration_seconds: duration,
        formats,
        watchtime_url: value["playbackTracking"]["videostatsWatchtimeUrl"]["baseUrl"]
            .as_str()
            .map(str::to_string),
    })
}

/// The `n` values in a player answer's stream addresses.
pub fn n_parameters(playback: &Playback) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    for format in &playback.formats {
        if let Some(n) = query_value(&format.url, "n") {
            seen.insert(n);
        }
    }
    seen.into_iter().collect()
}

/// Replaces the `n` value in an address with the one the player script derived.
pub fn replace_n(url: &str, solved: &std::collections::BTreeMap<String, String>) -> String {
    let Some((before, query)) = url.split_once('?') else { return url.to_string() };
    let mut changed = false;
    let query = query
        .split('&')
        .map(|pair| {
            if let Some((key, value)) = pair.split_once('=') {
                if key == "n" {
                    if let Some(replacement) = solved.get(value) {
                        changed = true;
                        return format!("n={replacement}");
                    }
                }
            }
            pair.to_string()
        })
        .collect::<Vec<_>>()
        .join("&");
    if changed { format!("{before}?{query}") } else { url.to_string() }
}

/// The body of an InnerTube call: the client context under `context`, and the call's own
/// fields beside it.
pub(crate) fn request_body(
    body: &Value,
    visitor_data: &str,
    client_version: &str,
    user_agent: &str,
) -> Value {
    let context = json!({
        "client": {
            "clientName": CLIENT_NAME,
            "clientVersion": client_version,
            "clientScreen": CLIENT_SCREEN,
            "userAgent": user_agent,
            "visitorData": visitor_data,
        },
        "user": {"enableSafetyMode": false, "lockedSafetyMode": false},
        "request": {"useSsl": true},
    });
    let mut merged = json!({"context": context});
    if let (Some(target), Some(source)) = (merged.as_object_mut(), body.as_object()) {
        for (key, value) in source {
            target.insert(key.clone(), value.clone());
        }
    }
    merged
}

/// A host's test seam for the body shape, which the C ABI does not expose.
pub fn request_body_for_test(
    body: &Value,
    visitor_data: &str,
    client_version: &str,
    user_agent: &str,
) -> Value {
    request_body(body, visitor_data, client_version, user_agent)
}

fn seconds(value: f64) -> String {
    format!("{:.3}", value.max(0.0))
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(8))
            .timeout_read(Duration::from_secs(15))
            .timeout_write(Duration::from_secs(15))
            .build()
    })
}

fn query_value(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| value.to_string())
    })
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
