use std::sync::OnceLock;
use std::time::Duration;

use crate::auth::Config;
use crate::error::{Error, Result};
use crate::{CLIENT_NAME, CLIENT_NUMBER, CLIENT_SCREEN, CLIENT_VERSION, Credential, USER_AGENT};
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

/// Asks YouTube which account a credential belongs to. The answer also names the account's page.
pub fn accounts_list(config: &Config, credential: &Credential) -> Result<Value> {
    call(
        config,
        Some(credential),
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

/// Asks for a video as the authenticated TV client.
fn authenticated_player(
    config: &Config,
    credential: &Credential,
    video_id: &str,
    visitor_data: &str,
    signature_timestamp: i64,
    html5_preference: &str,
) -> Result<Value> {
    call(
        config,
        Some(credential),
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

/// Asks for a video with one optional stored credential. An omitted credential uses anonymous
/// playback; a supplied credential keeps the authenticated TV-client behavior.
pub fn player(
    config: &Config,
    credential: Option<&Credential>,
    video_id: &str,
    visitor_data: &str,
    signature_timestamp: i64,
    html5_preference: &str,
) -> Result<Value> {
    let (mut answer, user_agent, authenticated) = match credential {
        Some(credential) => {
            let account = authenticated_player(
                config,
                credential,
                video_id,
                visitor_data,
                signature_timestamp,
                html5_preference,
            )?;
            if has_direct_media(&account) {
                (account, USER_AGENT, true)
            } else {
                // Account responses can offer only streams that still need player-script work.
                // Prefer a directly playable anonymous answer, but retain the account answer when
                // the anonymous path cannot serve the video either.
                match anonymous_player(config, video_id, visitor_data, html5_preference) {
                    Ok(anonymous) if has_direct_media(&anonymous) => {
                        (anonymous, ANONYMOUS_USER_AGENT, false)
                    }
                    _ => (account, USER_AGENT, true),
                }
            }
        }
        None => (
            anonymous_player(config, video_id, visitor_data, html5_preference)?,
            ANONYMOUS_USER_AGENT,
            false,
        ),
    };
    let object = answer
        .as_object_mut()
        .ok_or_else(|| Error::InvalidResponse("The player answer is not a JSON object.".into()))?;
    object.insert("request_headers".into(), json!({"User-Agent": user_agent}));
    object.insert("authenticated".into(), json!(authenticated));
    Ok(answer)
}

fn has_direct_media(answer: &Value) -> bool {
    if answer["playabilityStatus"]["status"].as_str() != Some("OK") {
        return false;
    }
    let streaming = &answer["streamingData"];
    streaming["hlsManifestUrl"].as_str().is_some()
        || streaming["formats"]
            .as_array()
            .into_iter()
            .chain(streaming["adaptiveFormats"].as_array())
            .flatten()
            .any(|format| format["url"].as_str().is_some())
}

/// Checks an account credential without returning any account information.
pub fn validate_credential(config: &Config, credential: &Credential) -> Result<bool> {
    match accounts_list(config, credential) {
        Ok(_) => Ok(true),
        Err(Error::AuthenticationRequired { .. }) => Ok(false),
        Err(Error::Api {
            status: Some(403), ..
        }) => Ok(false),
        Err(error) => Err(error),
    }
}

fn anonymous_player(
    config: &Config,
    video_id: &str,
    visitor_data: &str,
    html5_preference: &str,
) -> Result<Value> {
    let mut visitor = if visitor_data.is_empty() {
        request_visitor_id(config)?
    } else {
        visitor_data.to_string()
    };
    let mut answer = anonymous_player_once(config, video_id, &visitor, html5_preference)?;
    // A sign-in gate or an OK answer with no streams can be a request-trust challenge rather
    // than a verdict on the video, and YouTube localizes or rewords the gate text. Retrying
    // costs at most two extra requests, and only a challenge clears for another visitor. A
    // failed retry keeps the answer already received, so a refusal stays a refusal.
    for _ in 0..ANONYMOUS_CHALLENGE_ATTEMPTS {
        if !is_retryable(&answer) {
            break;
        }
        // The answer already names the visitor YouTube would accept next; use it when it is
        // new and well formed, and ask for a fresh one otherwise.
        let rotated = answer["responseContext"]["visitorData"]
            .as_str()
            .filter(|value| is_visitor(value) && *value != visitor)
            .map(str::to_string);
        let next = match rotated {
            Some(rotated) => Some(rotated),
            None => request_visitor_id(config).ok(),
        };
        let Some(next) = next else { break };
        match anonymous_player_once(config, video_id, &next, html5_preference) {
            Ok(retried) => {
                visitor = next;
                answer = retried;
            }
            Err(_) => break,
        }
    }
    Ok(answer)
}

/// Whether an anonymous answer is worth asking YouTube again for another visitor.
fn is_retryable(answer: &Value) -> bool {
    match answer["playabilityStatus"]["status"].as_str() {
        Some("LOGIN_REQUIRED") => true,
        Some("OK") => !has_direct_media(answer),
        _ => false,
    }
}

fn is_visitor(value: &str) -> bool {
    value.len() > 8 && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

fn anonymous_player_once(
    config: &Config,
    video_id: &str,
    visitor_data: &str,
    html5_preference: &str,
) -> Result<Value> {
    let body = merge_context(
        &json!({
            "videoId": video_id,
            "contentCheckOk": true,
            "racyCheckOk": true,
            "playbackContext": {"contentPlaybackContext": {
                "html5Preference": html5_preference,
            }},
        }),
        anonymous_context(visitor_data),
    );
    send(
        config,
        None,
        "player",
        &body,
        visitor_data,
        &ANONYMOUS_PROFILE,
    )
}

fn request_visitor_id(config: &Config) -> Result<String> {
    let body = json!({"context": anonymous_context("")});
    let answer = send(config, None, "visitor_id", &body, "", &ANONYMOUS_PROFILE)?;
    let visitor = answer["responseContext"]["visitorData"]
        .as_str()
        .filter(|visitor| visitor.len() > 8)
        .ok_or_else(|| {
            Error::InvalidResponse("The visitor response names no visitor credential.".into())
        })?;
    Ok(visitor.to_string())
}

fn anonymous_context(visitor_data: &str) -> Value {
    let mut context = json!({"client": {
        "clientName": ANONYMOUS_CLIENT_NAME,
        "clientVersion": ANONYMOUS_CLIENT_VERSION,
        "deviceMake": "Apple",
        "deviceModel": "RealityDevice17,1",
        "userAgent": ANONYMOUS_USER_AGENT,
        "osName": "visionOS",
        "osVersion": "26.5.23O471",
        "hl": "en",
        "gl": "US",
        "timeZone": "UTC",
        "utcOffsetMinutes": 0,
    }});
    if !visitor_data.is_empty() {
        context["client"]["visitorData"] = json!(visitor_data);
    }
    context
}

/// How many times a challenged anonymous answer is retried with another visitor.
const ANONYMOUS_CHALLENGE_ATTEMPTS: usize = 2;

const ANONYMOUS_CLIENT_NAME: &str = "VISIONOS";
const ANONYMOUS_CLIENT_NUMBER: &str = "101";
const ANONYMOUS_CLIENT_VERSION: &str = "1.02";
const ANONYMOUS_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

struct ClientProfile<'a> {
    number: &'a str,
    version: &'a str,
    user_agent: &'a str,
    referer: Option<&'a str>,
}

const ANONYMOUS_PROFILE: ClientProfile<'static> = ClientProfile {
    number: ANONYMOUS_CLIENT_NUMBER,
    version: ANONYMOUS_CLIENT_VERSION,
    user_agent: ANONYMOUS_USER_AGENT,
    referer: None,
};

/// Asks for a page of YouTube's TV catalog: home, subscriptions, a channel, a playlist, or a
/// continuation. `body` carries the browse id, params or continuation the TV app sends.
pub fn browse(
    config: &Config,
    credential: Option<&Credential>,
    body: &Value,
    visitor_data: &str,
    client_version: &str,
    user_agent: &str,
) -> Result<Value> {
    call(
        config,
        credential,
        "browse",
        body,
        visitor_data,
        client_version,
        user_agent,
    )
}

/// Asks YouTube's TV search for `query`.
pub fn search(
    config: &Config,
    credential: Option<&Credential>,
    body: &Value,
    visitor_data: &str,
    client_version: &str,
    user_agent: &str,
) -> Result<Value> {
    call(
        config,
        credential,
        "search",
        body,
        visitor_data,
        client_version,
        user_agent,
    )
}

/// Asks for the page that accompanies a video: its details, the viewer's rating and related
/// videos. `body` names the video.
pub fn next(
    config: &Config,
    credential: Option<&Credential>,
    body: &Value,
    visitor_data: &str,
    client_version: &str,
    user_agent: &str,
) -> Result<Value> {
    call(
        config,
        credential,
        "next",
        body,
        visitor_data,
        client_version,
        user_agent,
    )
}

/// An account's rating of a video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rating {
    Like,
    Dislike,
    None,
}

/// Sets an account's rating of a video.
pub fn rate(
    config: &Config,
    credential: &Credential,
    video_id: &str,
    rating: Rating,
    visitor_data: &str,
) -> Result<Value> {
    let command = match rating {
        Rating::Like => "like/like",
        Rating::Dislike => "like/dislike",
        Rating::None => "like/removelike",
    };
    call(
        config,
        Some(credential),
        command,
        &json!({"target": {"videoId": video_id}}),
        visitor_data,
        CLIENT_VERSION,
        USER_AGENT,
    )
}

/// Subscribes an account to a channel.
pub fn subscribe(
    config: &Config,
    credential: &Credential,
    channel_id: &str,
    visitor_data: &str,
) -> Result<Value> {
    subscription(config, credential, channel_id, visitor_data, false)
}

/// Unsubscribes an account from a channel.
pub fn unsubscribe(
    config: &Config,
    credential: &Credential,
    channel_id: &str,
    visitor_data: &str,
) -> Result<Value> {
    subscription(config, credential, channel_id, visitor_data, true)
}

fn subscription(
    config: &Config,
    credential: &Credential,
    channel_id: &str,
    visitor_data: &str,
    unsubscribe: bool,
) -> Result<Value> {
    let (command, params) = if unsubscribe {
        ("subscription/unsubscribe", "CgIIAhgA")
    } else {
        ("subscription/subscribe", "EgIIAhgA")
    };
    call(
        config,
        Some(credential),
        command,
        &json!({"channelIds": [channel_id], "params": params}),
        visitor_data,
        CLIENT_VERSION,
        USER_AGENT,
    )
}

/// Adds a video to an account's Watch Later list.
pub fn watch_later_add(
    config: &Config,
    credential: &Credential,
    video_id: &str,
    visitor_data: &str,
) -> Result<Value> {
    watch_later(config, credential, video_id, visitor_data, true)
}

/// Removes a video from an account's Watch Later list.
pub fn watch_later_remove(
    config: &Config,
    credential: &Credential,
    video_id: &str,
    visitor_data: &str,
) -> Result<Value> {
    watch_later(config, credential, video_id, visitor_data, false)
}

fn watch_later(
    config: &Config,
    credential: &Credential,
    video_id: &str,
    visitor_data: &str,
    add: bool,
) -> Result<Value> {
    let action = if add {
        json!({"action": "ACTION_ADD_VIDEO", "addedVideoId": video_id})
    } else {
        json!({"action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID", "removedVideoId": video_id})
    };
    call(
        config,
        Some(credential),
        "browse/edit_playlist",
        &json!({"playlistId": "WL", "actions": [action]}),
        visitor_data,
        CLIENT_VERSION,
        USER_AGENT,
    )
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
    format!(
        "{}/{path}?{}",
        site_base_url.trim_end_matches('/'),
        query.finish()
    )
}

/// Sends one watch report as the account. The stats server credits the watch to the credential.
pub fn watch_report(
    config: &Config,
    credential: &Credential,
    visitor_data: &str,
    report: &WatchReport,
) -> Result<u16> {
    let url = watch_report_url(&config.site_base_url, report);
    let mut request = agent()
        .get(&url)
        .set("Accept", "*/*")
        .set("User-Agent", USER_AGENT)
        .set(
            "Authorization",
            &format!("Bearer {}", credential.access_token),
        );
    if let Some(page_id) = &credential.page_id {
        request = request.set("X-Goog-Pageid", page_id);
    }
    if !visitor_data.is_empty() {
        request = request.set("X-Goog-Visitor-Id", visitor_data);
    }
    let response = request
        .call()
        .map_err(|error| innertube_error("watch_report", error))?;
    let status = response.status();
    if !(200..300).contains(&status) {
        let message = response.into_string().unwrap_or_default();
        return Err(Error::Api {
            status: Some(status),
            message,
        });
    }
    Ok(status)
}

fn call(
    config: &Config,
    credential: Option<&Credential>,
    command: &str,
    body: &Value,
    visitor_data: &str,
    client_version: &str,
    user_agent: &str,
) -> Result<Value> {
    let body_with_context = request_body(body, visitor_data, client_version, user_agent);
    let profile = ClientProfile {
        number: CLIENT_NUMBER,
        version: client_version,
        user_agent,
        referer: Some("https://www.youtube.com/tv"),
    };
    send(
        config,
        credential,
        command,
        &body_with_context,
        visitor_data,
        &profile,
    )
}

fn send(
    config: &Config,
    credential: Option<&Credential>,
    command: &str,
    body: &Value,
    visitor_data: &str,
    profile: &ClientProfile,
) -> Result<Value> {
    let url = format!(
        "{}/youtubei/v1/{command}?prettyPrint=false",
        config.auth_base_url
    );
    let mut request = agent()
        .post(url.as_str())
        .set("Content-Type", "application/json")
        .set("Accept", "application/json")
        .set("User-Agent", profile.user_agent)
        .set("Origin", "https://www.youtube.com")
        .set("X-YouTube-Client-Name", profile.number)
        .set("X-YouTube-Client-Version", profile.version);
    if let Some(referer) = profile.referer {
        request = request.set("Referer", referer);
    }
    if !visitor_data.is_empty() {
        request = request.set("X-Goog-Visitor-Id", visitor_data);
    }
    if let Some(credential) = credential {
        request = request.set(
            "Authorization",
            &format!("Bearer {}", credential.access_token),
        );
        if let Some(page_id) = &credential.page_id {
            request = request.set("X-Goog-Pageid", page_id);
        }
    }
    let response = request
        .send_json(body)
        .map_err(|error| innertube_error(command, error))?;
    let status = response.status();
    let text = response
        .into_string()
        .map_err(|error| Error::Transport(error.to_string()))?;
    let value: Value = serde_json::from_str(&text)?;
    if !(200..300).contains(&status) {
        let message = value["error"]["message"]
            .as_str()
            .or_else(|| value["error_description"].as_str())
            .unwrap_or(&text)
            .to_string();
        return Err(Error::Api {
            status: Some(status),
            message,
        });
    }
    Ok(value)
}

fn innertube_error(command: &str, error: ureq::Error) -> Error {
    match error {
        ureq::Error::Status(401, _) => Error::AuthenticationRequired { status: Some(401) },
        ureq::Error::Status(status, response) => {
            let text = response.into_string().unwrap_or_default();
            let value: Value = serde_json::from_str(&text).unwrap_or_default();
            let message = value["error"]["message"]
                .as_str()
                .or_else(|| value["error_description"].as_str())
                .map(str::to_string)
                .filter(|message| !message.is_empty())
                .unwrap_or_else(|| {
                    if text.is_empty() {
                        format!("YouTube {command} HTTP {status}")
                    } else {
                        text
                    }
                });
            Error::Api {
                status: Some(status),
                message,
            }
        }
        other => Error::from(other),
    }
}

/// Reads the streams and the watch-tracking address out of a player answer. A challenge or
/// unavailable answer without video details still parses, with an empty `video_id`.
pub fn parse_player(value: &Value) -> Result<Playback> {
    let details = &value["videoDetails"];
    let named_video = details["videoId"]
        .as_str()
        .or_else(|| value["currentVideoEndpoint"]["watchEndpoint"]["videoId"].as_str());
    let status = value["playabilityStatus"]["status"].as_str().unwrap_or_default();
    let verdict = !status.is_empty() && status != "OK";
    let video_id = match named_video {
        Some(video_id) => video_id,
        None if verdict => "",
        None => return Err(Error::InvalidResponse("The player answer names no video.".into())),
    };
    let duration = details["lengthSeconds"]
        .as_str()
        .and_then(|seconds| seconds.parse::<f64>().ok())
        .or_else(|| details["lengthSeconds"].as_f64())
        .unwrap_or(0.0);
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
                init_range: byte_range(&format["initRange"]),
                index_range: byte_range(&format["indexRange"]),
                content_length: format["contentLength"].as_i64().or_else(|| {
                    format["contentLength"]
                        .as_str()
                        .and_then(|value| value.parse().ok())
                }),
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

/// Replaces the `n` value in an address with the one the player script derived. The solved
/// value is percent-encoded so a value containing `&`, `=`, `+` or `%` stays one query value.
pub fn replace_n(url: &str, solved: &std::collections::BTreeMap<String, String>) -> String {
    let Some((before, query)) = url.split_once('?') else {
        return url.to_string();
    };
    let mut changed = false;
    let query = query
        .split('&')
        .map(|pair| {
            if let Some((key, value)) = pair.split_once('=')
                && key == "n"
                && let Some(replacement) = solved.get(value)
            {
                changed = true;
                // Form encoding writes a space as `+`; use `%20` so the address matches the
                // one a host builds by replacing the query item itself.
                let encoded = url::form_urlencoded::byte_serialize(replacement.as_bytes())
                    .collect::<String>()
                    .replace('+', "%20");
                return format!("n={encoded}");
            }
            pair.to_string()
        })
        .collect::<Vec<_>>()
        .join("&");
    if changed {
        format!("{before}?{query}")
    } else {
        url.to_string()
    }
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
    merge_context(body, context)
}

fn merge_context(body: &Value, context: Value) -> Value {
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
