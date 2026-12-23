use crate::auth::{Config, agent_for};
use crate::deadline;
use crate::delivery::{Renewal, Tail};
use crate::error::{Error, Result};
use crate::sabr;
use crate::{CLIENT_NAME, CLIENT_NUMBER, CLIENT_SCREEN, CLIENT_VERSION, Credential, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Duration;
use url::form_urlencoded::Serializer as FormSerializer;

pub use crate::playback::*;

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

/// Asks for a video as the TV client. The player request stays direct even when
/// a proxy is configured. Public media retries never carry an account.
fn tv_player(
    config: &Config,
    credential: Option<&Credential>,
    video_id: &str,
    visitor_data: &str,
    signature_timestamp: i64,
    html5_preference: &str,
    version: &str,
) -> Result<Value> {
    let body = json!({
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
        "playbackContext": {"contentPlaybackContext": {
            "html5Preference": html5_preference,
            "signatureTimestamp": signature_timestamp,
        }},
    });
    let body_with_context = request_body(&body, visitor_data, version, USER_AGENT);
    let profile = ClientProfile {
        number: CLIENT_NUMBER,
        version,
        user_agent: USER_AGENT,
        referer: Some("https://www.youtube.com/tv"),
    };
    send(
        config,
        credential,
        "player",
        &body_with_context,
        visitor_data,
        &profile,
        false,
    )
}

/// A host whose anonymous VOD did not serve can retry once over TV SABR.
/// Keep this separate from the direct path so working public streams pay
/// neither a script fetch nor an additional media probe.
pub(crate) fn anonymous_sabr(
    config: &Config,
    video_id: &str,
    visitor_data: &str,
    timestamp: i64,
    html5_preference: &str,
    av1: bool,
    mode: sabr::Mode,
) -> Result<Value> {
    let (timestamp, script) = tv_timestamp(config, timestamp);
    let mut answer = tv_player(
        config,
        None,
        video_id,
        visitor_data,
        timestamp,
        html5_preference,
        sabr::CLIENT_VERSION,
    )?;
    if answer["playabilityStatus"]["status"] == "OK" {
        crate::delivery::attach_sabr(&mut answer, config, video_id, timestamp, av1, mode)?;
    }
    finish_player(answer, USER_AGENT, false, timestamp, script, video_id, None, None, false)
}

fn tv_timestamp(config: &Config, supplied: i64) -> (i64, Option<crate::script::PlayerScript>) {
    if supplied == 0
        && let Ok(script) = crate::script::fetch_script(config, crate::script::Which::Downgraded)
        && let Some(timestamp) = script.signature_timestamp
    {
        return (timestamp, Some(script));
    }
    (supplied, None)
}

/// Asks for a video with one optional stored credential.
///
/// A supplied credential selects the signed-in TV client, unless
/// `signed_in` is `Some(false)`. Without a credential playback is anonymous.
pub fn player(
    config: &Config,
    credential: Option<&Credential>,
    video_id: &str,
    visitor_data: &str,
    signature_timestamp: i64,
    html5_preference: &str,
    signed_in: Option<bool>,
    delivery_av1: bool,
) -> Result<Value> {
    player_with_sabr(
        config,
        credential.filter(|_| signed_in != Some(false)),
        video_id,
        visitor_data,
        signature_timestamp,
        html5_preference,
        false,
        Some(delivery_av1),
        sabr::Mode::Native,
        true,
    )
}

pub(crate) fn player_with_sabr(
    config: &Config,
    account: Option<&Credential>,
    video_id: &str,
    visitor_data: &str,
    signature_timestamp: i64,
    html5_preference: &str,
    anonymous_first: bool,
    delivery_av1: Option<bool>,
    mode: sabr::Mode,
    refresh: bool,
) -> Result<Value> {
    let mut fetched_script = None;
    let mut signature_timestamp = signature_timestamp;

    let authenticated_answer = |credential: &Credential,
                                signature_timestamp: &mut i64,
                                fetched_script: &mut Option<crate::script::PlayerScript>|
     -> Result<Value> {
        // A signed-in TV client must echo the timestamp inside the TV player script it will
        // be solved with. When the host did not supply one, the core fetches the downgraded
        // TV script and uses its timestamp; `resolve` then picks the script with that timestamp.
        (*signature_timestamp, *fetched_script) = tv_timestamp(config, *signature_timestamp);
        let request = |version: &str| {
            tv_player(
                config,
                Some(credential),
                video_id,
                visitor_data,
                *signature_timestamp,
                html5_preference,
                version,
            )
        };
        let Some(av1) = delivery_av1.filter(|_| mode != sabr::Mode::Disabled) else {
            return request(CLIENT_VERSION);
        };
        let mut answer = match request(sabr::CLIENT_VERSION) {
            Ok(answer) => answer,
            Err(Error::Api {
                status: Some(400), ..
            }) => return request(CLIENT_VERSION),
            Err(error) => return Err(error),
        };
        let streaming = &answer["streamingData"];
        if answer["playabilityStatus"]["status"] != "OK"
            || streaming["hlsManifestUrl"].is_string()
            || !streaming["serverAbrStreamingUrl"].is_string()
        {
            return Ok(answer);
        }
        match crate::delivery::attach_sabr(
            &mut answer,
            config,
            video_id,
            *signature_timestamp,
            av1,
            mode,
        ) {
            Ok(()) => Ok(answer),
            Err(
                error @ Error::Api {
                    status: Some(401 | 403 | 429),
                    ..
                },
            ) => Err(error),
            Err(error) if deadline::expired() => Err(error),
            Err(_) => request(CLIENT_VERSION),
        }
    };

    let (answer, user_agent, authenticated) = match (anonymous_first, account) {
        // The caller opted into asking anonymously before trying the account.
        (true, account) => {
            // An anonymous HTTP refusal (rate limit, server error, forbidden) can be about
            // the anonymous request rather than the video; the account is asked then too.
            let anonymous = match anonymous_player(config, video_id, visitor_data, html5_preference)
            {
                Ok(answer) => answer,
                Err(error) if account.is_some() && is_anonymous_http_refusal(&error) => {
                    let credential = account.expect("account is present");
                    match authenticated_answer(
                        credential,
                        &mut signature_timestamp,
                        &mut fetched_script,
                    ) {
                        Ok(account_answer)
                            if has_direct_media(&account_answer)
                                || has_playable_media(&account_answer) =>
                        {
                            let (answer, user_agent, authenticated) =
                                (account_answer, USER_AGENT, true);
                            let renewal = Renewal {
                                config: config.clone(),
                                credential: account.cloned(),
                                video_id: video_id.to_string(),
                                visitor_data: visitor_data.to_string(),
                                anonymous_first,
                                signature_timestamp,
                                html5_preference: html5_preference.to_string(),
                                delivery_av1,
                                mode,
                            };
                            return finish_player(
                                answer,
                                user_agent,
                                authenticated,
                                signature_timestamp,
                                fetched_script,
                                video_id,
                                delivery_av1,
                                Some(&renewal),
                                refresh,
                            );
                        }
                        Ok(_) => return Err(error),
                        Err(account_error) => {
                            return Err(match account_error {
                                Error::AuthenticationRequired { .. } => account_error,
                                _ => error,
                            });
                        }
                    }
                }
                Err(error) => return Err(error),
            };
            // The account is asked only when the anonymous answer is gated: a sign-in gate
            // (`LOGIN_REQUIRED`), or `OK` with no direct streams. Any other verdict
            // (`UNPLAYABLE`, `ERROR`, `LIVE_STREAM_OFFLINE`, ...) is the answer on the video
            // and stands.
            if !is_gated(&anonymous) || account.is_none() {
                (anonymous, ANONYMOUS_USER_AGENT, false)
            } else {
                let credential = account.expect("account is present");
                match authenticated_answer(credential, &mut signature_timestamp, &mut fetched_script)
                {
                    // The account answer serves the video when it is OK and carries media:
                    // directly, or as ciphered/`n`-challenged formats that `resolve` completes
                    // with the TV player script.
                    Ok(account_answer)
                        if has_direct_media(&account_answer) || has_playable_media(&account_answer) =>
                    {
                        (account_answer, USER_AGENT, true)
                    }
                    // The account answer did not serve it either; the anonymous answer stays
                    // the verdict on the video.
                    Ok(_) => (anonymous, ANONYMOUS_USER_AGENT, false),
                    // A refused or expired credential is the account's error, not hidden by
                    // the gated anonymous answer: the host renews it and retries.
                    Err(error) => return Err(error),
                }
            }
        }
        // A transport fallback must not change the viewer. Preserve the signed-in
        // verdict and let the host resolve any legacy account files.
        (false, Some(credential)) => (
            authenticated_answer(credential, &mut signature_timestamp, &mut fetched_script)?,
            USER_AGENT,
            true,
        ),
        (false, None) => (
            anonymous_player(config, video_id, visitor_data, html5_preference)?,
            ANONYMOUS_USER_AGENT,
            false,
        ),
    };
    let renewal = Renewal {
        config: config.clone(),
        credential: account.cloned(),
        video_id: video_id.to_string(),
        visitor_data: visitor_data.to_string(),
        anonymous_first,
        signature_timestamp,
        html5_preference: html5_preference.to_string(),
        delivery_av1,
        mode,
    };
    finish_player(
        answer,
        user_agent,
        authenticated,
        signature_timestamp,
        fetched_script,
        video_id,
        delivery_av1,
        Some(&renewal),
        refresh,
    )
}

/// Asks YouTube for a fresh player answer for the delivery origin when a media range was
/// refused mid-play: the same call `player` makes, with the same route, credential and
/// preferences, so the renewed addresses serve the same way. The renewed answer is already
/// stamped, parsed and given its delivery (without another tail refresh).
pub fn renew_delivery(renewal: &Renewal, video_id: &str) -> Result<Value> {
    player_with_sabr(
        &renewal.config,
        renewal.credential.as_ref(),
        video_id,
        &renewal.visitor_data,
        renewal.signature_timestamp,
        &renewal.html5_preference,
        renewal.anonymous_first,
        renewal.delivery_av1,
        renewal.mode,
        false,
    )
}

/// Adds the request headers, receipt time, script timestamp and parsed playback to a player
/// answer.
#[allow(clippy::too_many_arguments)]
fn finish_player(
    mut answer: Value,
    user_agent: &str,
    authenticated: bool,
    signature_timestamp: i64,
    fetched_script: Option<crate::script::PlayerScript>,
    video_id: &str,
    delivery_av1: Option<bool>,
    renewal: Option<&Renewal>,
    refresh: bool,
) -> Result<Value> {
    let received_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    {
        let object = answer.as_object_mut().ok_or_else(|| {
            Error::InvalidResponse("The player answer is not a JSON object.".into())
        })?;
        object.insert("request_headers".into(), json!({"User-Agent": user_agent}));
        object.insert("authenticated".into(), json!(authenticated));
        // Relative expiry counts from when YouTube answered, not from when a host later
        // parses a cached answer.
        object.insert("received_at".into(), json!(received_at));
        // The timestamp the player request carried, so `resolve` can use the matching script.
        object.insert("signature_timestamp".into(), json!(signature_timestamp));
        if let Some(script) = &fetched_script {
            object.insert(
                "script".into(),
                json!({
                    "player_id": script.player_id,
                    "kind": script.kind,
                    "signature_timestamp": script.signature_timestamp,
                    "url": script.url,
                }),
            );
        }
    }
    let playback = parse_player_with_id(&answer, Some(video_id))?;
    let challenges = playback.challenges();
    if let Some(object) = answer.as_object_mut() {
        object.insert("playback".into(), serde_json::to_value(playback)?);
        object.insert("challenges".into(), serde_json::to_value(challenges)?);
    }
    // The direct (non-SABR) delivery hands the player YouTube's media addresses. A fresh
    // answer's address can be served only for a prefix of its bytes and refused (403) beyond
    // it. Check the top pair's tail: when it is refused and a refresh is allowed, ask once
    // more through the same route and take the fresh answer only when both of its tails are
    // confirmed served. An unknown tail keeps the answer (best effort).
    if let Some(av1) = delivery_av1
        && answer["delivery_transport"] != "sabr"
    {
        if refresh
            && let Some(renewal) = renewal
            && tail_served(&answer, video_id, av1, user_agent) == Some(Tail::Refused)
        {
            match renew_delivery(renewal, video_id) {
                Ok(renewed) => {
                    let renewed_agent = renewed["request_headers"]["User-Agent"]
                        .as_str()
                        .unwrap_or(user_agent)
                        .to_string();
                    if tail_served(&renewed, video_id, av1, &renewed_agent) == Some(Tail::Served) {
                        return Ok(renewed);
                    }
                }
                // A rejected credential on the refresh is the host's to renew; report it
                // rather than hiding it behind the prefix-refused answer.
                Err(error @ Error::AuthenticationRequired { .. }) => return Err(error),
                Err(_) => {}
            }
        }
        crate::delivery::attach(&mut answer, av1, renewal);
    }
    Ok(answer)
}

/// What the stamped answer's delivery pair answers for the last 2 KB of its content. `None`
/// when the answer has no delivery pair to check (a refusal, a live stream, a missing or
/// non-positive duration, no separate MP4 streams, a challenged answer whose addresses are
/// not resolved yet).
fn tail_served(
    answer: &Value,
    video_id: &str,
    delivery_av1: bool,
    user_agent: &str,
) -> Option<Tail> {
    let playback = parse_player_with_id(answer, Some(video_id)).ok()?;
    crate::delivery::tail_served(&playback, delivery_av1, user_agent)
}

/// Whether an error from the anonymous player attempt is an HTTP refusal the account might
/// get past: a 403, a 429 or a 5xx. A transport failure, an unreadable answer or a 4xx
/// other than 403/429 is not about who is asking.
fn is_anonymous_http_refusal(error: &Error) -> bool {
    matches!(error, Error::Api { status: Some(status), .. } if *status == 403 || *status == 429 || *status >= 500)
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

/// Asks for a player answer for metadata only: one anonymous request (plus a visitor when
/// none is cached). An answer that already carries video details is not retried for playable
/// media, because metadata does not need it.
pub fn player_for_metadata(
    config: &Config,
    credential: Option<&Credential>,
    video_id: &str,
    visitor_data: &str,
) -> Result<Value> {
    // With an account, the authenticated answer's details are enough; only when it carries
    // none (or the credential is refused) does the anonymous metadata path run.
    if let Some(credential) = credential {
        // The signed-in TV client echoes the timestamp inside the TV player script, the same
        // one `player` sends.
        let signature_timestamp =
            crate::script::fetch_script(config, crate::script::Which::Downgraded)
                .ok()
                .and_then(|script| script.signature_timestamp)
                .unwrap_or(0);
        match tv_player(
            config,
            Some(credential),
            video_id,
            visitor_data,
            signature_timestamp,
            "HTML5_PREF_WANTS",
            CLIENT_VERSION,
        ) {
            Ok(answer) if !answer["videoDetails"].is_null() => {
                let received_at = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                let mut answer = answer;
                if let Some(object) = answer.as_object_mut() {
                    object.insert("request_headers".into(), json!({"User-Agent": USER_AGENT}));
                    object.insert("authenticated".into(), json!(true));
                    object.insert("received_at".into(), json!(received_at));
                    object.insert("signature_timestamp".into(), json!(signature_timestamp));
                }
                return Ok(answer);
            }
            Ok(_) | Err(Error::AuthenticationRequired { .. }) => {}
            Err(error) => return Err(error),
        }
    }
    let mut visitor = if visitor_data.is_empty() {
        match cached_visitor(config) {
            Some(cached) => cached,
            None => request_visitor_id(config)?,
        }
    } else {
        visitor_data.to_string()
    };
    let mut answer = anonymous_player_once(config, video_id, &visitor, "HTML5_PREF_WANTS")?;
    // A sign-in gate with no video details is a challenge; one retry with the named or a
    // fresh visitor may clear it. An answer with details is already usable.
    let caller_visitor = !visitor_data.is_empty();
    let initial_visitor = visitor.clone();
    if answer["videoDetails"].is_null() && is_retryable(&answer) && !deadline::expired() {
        let rotated = answer["responseContext"]["visitorData"]
            .as_str()
            .filter(|value| is_visitor(value) && *value != visitor)
            .map(str::to_string);
        let next = rotated.or_else(|| request_visitor_id(config).ok());
        if let Some(next) = next
            && let Ok(retried) = anonymous_player_once(config, video_id, &next, "HTML5_PREF_WANTS")
        {
            visitor = next;
            answer = retried;
        }
    }
    if !caller_visitor || visitor != initial_visitor {
        remember_visitor(config, &visitor, is_retryable(&answer));
    }
    let received_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if let Some(object) = answer.as_object_mut() {
        object.insert(
            "request_headers".into(),
            json!({"User-Agent": ANONYMOUS_USER_AGENT}),
        );
        object.insert("authenticated".into(), json!(false));
        object.insert("received_at".into(), json!(received_at));
    }
    Ok(answer)
}

fn anonymous_player(
    config: &Config,
    video_id: &str,
    visitor_data: &str,
    html5_preference: &str,
) -> Result<Value> {
    let mut visitor = if visitor_data.is_empty() {
        match cached_visitor(config) {
            Some(cached) => cached,
            None => request_visitor_id(config)?,
        }
    } else {
        visitor_data.to_string()
    };
    let mut answer = anonymous_player_once(config, video_id, &visitor, html5_preference)?;
    // A sign-in gate or an OK answer with no streams can be a request-trust challenge rather
    // than a verdict on the video, and YouTube localizes or rewords the gate text. Each retry
    // reuses a visitor the answer named or asks for one fresh visitor; a failed retry keeps
    // the answer already received, so a refusal stays a refusal.
    let caller_visitor = !visitor_data.is_empty();
    let initial_visitor = visitor.clone();
    for _ in 0..ANONYMOUS_CHALLENGE_ATTEMPTS {
        if !is_retryable(&answer) || deadline::expired() {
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
    // A caller's own visitor is not shared with other callers; a rotated one (named by
    // YouTube) or a cache-owned one is.
    if !caller_visitor || visitor != initial_visitor {
        remember_visitor(config, &visitor, is_retryable(&answer));
    }
    Ok(answer)
}

/// The last anonymous visitor YouTube accepted, keyed by the base URL it was issued for.
fn visitors() -> &'static Mutex<HashMap<String, String>> {
    static VISITORS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    VISITORS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached_visitor(config: &Config) -> Option<String> {
    visitors()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&config.auth_base_url)
        .cloned()
}

/// Keeps an accepted visitor for later anonymous calls; a challenged one is replaced when a
/// new visitor is accepted, or dropped when the answer stays refused.
fn remember_visitor(config: &Config, visitor: &str, challenged: bool) {
    if !is_visitor(visitor) {
        return;
    }
    let mut visitors = visitors()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if challenged {
        visitors.remove(&config.auth_base_url);
    } else {
        visitors.insert(config.auth_base_url.clone(), visitor.to_string());
    }
}

/// Whether an anonymous answer is worth asking YouTube again for another visitor.
/// Whether an anonymous answer was gated by sign-in rather than refused on the video: a
/// `LOGIN_REQUIRED` gate, or `OK` with no direct streams. A refusal such as `UNPLAYABLE` or
/// `ERROR` is the verdict on the video itself.
/// Whether an answer is `OK` and carries media the core can make playable: a direct stream
/// or a format that needs the player script (`signatureCipher` or an `n` challenge).
fn has_playable_media(answer: &Value) -> bool {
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
            .any(|format| {
                format["url"].as_str().is_some()
                    || format["signatureCipher"].as_str().is_some()
                    || format["cipher"].as_str().is_some()
            })
}

fn is_gated(answer: &Value) -> bool {
    match answer["playabilityStatus"]["status"].as_str() {
        Some("LOGIN_REQUIRED") => true,
        Some("OK") => !has_direct_media(answer),
        _ => false,
    }
}

fn is_retryable(answer: &Value) -> bool {
    is_gated(answer)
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
    // The player request stays direct; only non-player traffic goes through the proxy.
    send(
        config,
        None,
        "player",
        &body,
        visitor_data,
        &ANONYMOUS_PROFILE,
        false,
    )
}

/// The visitor YouTube names in an answer, when it is new and well formed.
fn request_visitor_id(config: &Config) -> Result<String> {
    let body = json!({"context": anonymous_context("")});
    let answer = send(
        config,
        None,
        "visitor_id",
        &body,
        "",
        &ANONYMOUS_PROFILE,
        false,
    )?;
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

/// The anonymous WEB client's player answer carries the `microformat` (publish date,
/// category, Shorts eligibility, live broadcast details) that the TV answer can omit, even
/// when its own playability is UNPLAYABLE. Only the microformat is read from it.
const WEB_CLIENT_NUMBER: &str = "1";
const WEB_CLIENT_VERSION: &str = "2.20241201.00.00";
const WEB_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Asks the anonymous WEB client for a video's player answer, for its microformat alone.
/// The request stays direct, like every player request, and never carries a credential.
pub fn web_metadata(config: &Config, video_id: &str) -> Result<Value> {
    let context = json!({"client": {
        "clientName": "WEB",
        "clientVersion": WEB_CLIENT_VERSION,
        "hl": "en",
        "gl": "US",
    }});
    let body = merge_context(
        &json!({
            "videoId": video_id,
            "contentCheckOk": true,
            "racyCheckOk": true,
        }),
        context,
    );
    let profile = ClientProfile {
        number: WEB_CLIENT_NUMBER,
        version: WEB_CLIENT_VERSION,
        user_agent: WEB_USER_AGENT,
        referer: Some("https://www.youtube.com/"),
    };
    send(config, None, "player", &body, "", &profile, false)
}

/// Asks the anonymous WEB client for a browse answer (a channel's uploads playlist, or its
/// continuation). The TV channel browse mixes Home shelves into the channel's cards; the
/// uploads playlist (`UU` + the channel's id suffix) lists the channel's uploads newest first.
/// The request goes through the configured proxy like other browse calls and never carries a
/// credential.
pub fn web_browse(config: &Config, body: &Value) -> Result<Value> {
    let context = json!({"client": {
        "clientName": "WEB",
        "clientVersion": WEB_CLIENT_VERSION,
        "hl": "en",
        "gl": "US",
    }});
    let body = merge_context(body, context);
    let profile = ClientProfile {
        number: WEB_CLIENT_NUMBER,
        version: WEB_CLIENT_VERSION,
        user_agent: WEB_USER_AGENT,
        referer: Some("https://www.youtube.com/"),
    };
    send(config, None, "browse", &body, "", &profile, true)
}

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
    let mut request = agent_for(config, true)?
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
        .timeout(deadline::limit(Duration::from_secs(15))?)
        .call()
        .map_err(|error| innertube_error("watch_report", error, true))?;
    let status = response.status();
    if !(200..300).contains(&status) {
        let message = crate::error::truncate(response.into_string().unwrap_or_default());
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
        true,
    )
}

fn send(
    config: &Config,
    credential: Option<&Credential>,
    command: &str,
    body: &Value,
    visitor_data: &str,
    profile: &ClientProfile,
    proxied: bool,
) -> Result<Value> {
    let url = format!(
        "{}/youtubei/v1/{command}?prettyPrint=false",
        config.auth_base_url
    );
    let mut request = agent_for(config, proxied)?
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
        .timeout(deadline::limit(Duration::from_secs(15))?)
        .send_json(body)
        .map_err(|error| innertube_error(command, error, credential.is_some()))?;
    let status = response.status();
    let text = response
        .into_string()
        .map_err(|error| Error::Transport(error.to_string()))?;
    let value: Value = serde_json::from_str(&text)?;
    // YouTube sometimes answers a 2xx with an error object instead of the page; that is a
    // refusal, not an empty catalog.
    if (200..300).contains(&status)
        && let Some(error) = value.get("error").filter(|error| error.is_object())
    {
        let message = error["message"]
            .as_str()
            .filter(|message| !message.is_empty())
            .or_else(|| error["status"].as_str())
            .map(str::to_string)
            .unwrap_or_else(|| format!("YouTube {command} returned an error object (HTTP {status})"));
        return Err(Error::Api {
            status: Some(status),
            message: crate::error::truncate(message),
        });
    }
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

fn innertube_error(command: &str, error: ureq::Error, authenticated: bool) -> Error {
    match error {
        // A 401 on an anonymous request is a refusal of the request, not the host's missing or
        // rejected credential: report `request_failed` with status 401. A credential-bearing
        // request's 401 is `auth_required`.
        ureq::Error::Status(401, response) if !authenticated => {
            let text = response.into_string().unwrap_or_default();
            Error::Api {
                status: Some(401),
                message: if text.is_empty() {
                    format!("YouTube {command} HTTP 401")
                } else {
                    crate::error::truncate(text)
                },
            }
        }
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
            let message = crate::error::truncate(message);
            Error::Api {
                status: Some(status),
                message,
            }
        }
        other => Error::from(other),
    }
}

/// The `n` values in a player answer's stream addresses.
pub fn n_parameters(playback: &Playback) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    for url in playback
        .formats
        .iter()
        .flat_map(|format| {
            [
                format.url.as_deref(),
                format.cipher.as_ref().map(|cipher| cipher.url.as_str()),
            ]
            .into_iter()
            .flatten()
        })
        .chain(playback.hls_manifest_url.as_deref())
    {
        seen.extend(crate::urls::n_values(url));
    }
    seen.into_iter().collect()
}

/// Replaces the `n` value in an address with the one the player script derived. The solved
/// value is percent-encoded so a value containing `&`, `=`, `+` or `%` stays one query value.
pub fn replace_n(url: &str, solved: &std::collections::BTreeMap<String, String>) -> String {
    crate::urls::replace_n(url, solved)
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
