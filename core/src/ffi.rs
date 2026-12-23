use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char};
use std::ptr;

use serde_json::{Value, json};

use crate::Credential;
use crate::auth::{self, Config};
use crate::cards;
use crate::error::{Error, Result};
use crate::hls;
use crate::innertube;
use crate::metadata;
use crate::{CLIENT_VERSION, USER_AGENT};

/// Calls media-resolution operations. Credentials are optional for playback.
///
/// # Safety
/// `request_json` must be valid NUL-terminated UTF-8. Release the result with `yttv_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yttv_player_call(request_json: *const c_char) -> *mut c_char {
    unsafe { call(request_json, Surface::Player) }
}

/// Calls credential, account, catalog, and account-action operations.
///
/// # Safety
/// `request_json` must be valid NUL-terminated UTF-8. Release the result with `yttv_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yttv_control_call(request_json: *const c_char) -> *mut c_char {
    unsafe { call(request_json, Surface::Control) }
}

unsafe fn call(request_json: *const c_char, surface: Surface) -> *mut c_char {
    if request_json.is_null() {
        return response(Err(Error::InvalidInput("The request is null.".into())));
    }
    let request = match unsafe { CStr::from_ptr(request_json) }.to_str() {
        Ok(text) => text,
        Err(_) => return response(Err(Error::InvalidInput("The request is not UTF-8.".into()))),
    };
    // A panic must never cross the `extern "C"` boundary, where it would abort the host.
    response(guarded(|| handle(request, surface)))
}

/// Runs one operation, turning a panic into an `internal` error so the host keeps running.
fn guarded<T>(run: impl FnOnce() -> Result<T>) -> Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(result) => result,
        Err(payload) => {
            let detail = payload
                .downcast_ref::<&str>()
                .map(|text| text.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".into());
            Err(Error::Internal(detail))
        }
    }
}

#[derive(Clone, Copy)]
enum Surface {
    Player,
    Control,
}

impl Surface {
    fn permits(self, operation: &str) -> bool {
        let player = matches!(
            operation,
            "player"
                | "parse_player"
                | "n_parameters"
                | "replace_n"
                | "hls_master"
                | "resolve"
                | "player_script"
                | "probe"
                | "hls_media"
        );
        let control = matches!(
            operation,
            "device_code"
                | "exchange"
                | "credential_validate"
                | "credential_renew"
                | "credential_encode"
                | "credential_decode"
                | "accounts_list"
                | "browse"
                | "search"
                | "next"
                | "rate"
                | "subscribe"
                | "unsubscribe"
                | "watch_later_add"
                | "watch_later_remove"
                | "watch_report"
                | "video"
                | "channel"
                | "uploads"
                | "parse_cards"
                | "parse_video"
                | "parse_channel"
                | "watch_page_diag"
        );
        match self {
            Self::Player => player || !control,
            Self::Control => control || !player,
        }
    }
}

/// Releases a string returned by a player or control call.
///
/// # Safety
/// `string` must be a pointer returned by a player or control call that has not been released.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yttv_string_free(string: *mut c_char) {
    if !string.is_null() {
        drop(unsafe { CString::from_raw(string) });
    }
}

fn response(result: Result<Value>) -> *mut c_char {
    let text = match result {
        Ok(result) => {
            // Put the owned value into the envelope instead of cloning the whole tree.
            let mut envelope = serde_json::Map::with_capacity(2);
            envelope.insert("ok".into(), Value::Bool(true));
            envelope.insert("result".into(), result);
            Value::Object(envelope).to_string()
        }
        Err(error) => {
            let code = error.code();
            let status = match &error {
                Error::Api { status, .. } | Error::AuthenticationRequired { status } => *status,
                _ => None,
            };
            json!({"ok": false, "error": {"code": code, "message": error.to_string(), "status": status}}).to_string()
        }
    };
    CString::new(text)
        .map(CString::into_raw)
        .unwrap_or(ptr::null_mut())
}

fn handle(request: &str, surface: Surface) -> Result<Value> {
    let request: Value = serde_json::from_str(request)
        .map_err(|error| Error::InvalidInput(format!("The request is not valid JSON: {error}")))?;
    let operation = request["type"].as_str().unwrap_or("");
    if !surface.permits(operation) {
        return Err(Error::InvalidInput(
            "The requested operation is not available on this API.".into(),
        ));
    }
    // `timeout_ms` is a positive whole number of milliseconds; anything else present is
    // invalid input, not silently "no deadline".
    let timeout_ms = match request.get("timeout_ms") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|ms| *ms > 0)
                .ok_or_else(|| {
                    Error::InvalidInput(
                        "The request's timeout_ms is not a positive whole number of milliseconds."
                            .into(),
                    )
                })?,
        ),
    };
    let _deadline = crate::deadline::scope(timeout_ms);
    let config: Config = match request.get("config") {
        Some(value) if !value.is_null() => decode_input(value.clone(), "config")?,
        _ => Config::default(),
    };
    match request["type"].as_str() {
        Some("device_code") => {
            let device_id = request["device_id"].as_str().unwrap_or("youtube-tv-core");
            Ok(serde_json::to_value(auth::device_code(
                &config, device_id,
            )?)?)
        }
        Some("exchange") => {
            let code = request["device_code"]
                .as_str()
                .ok_or_else(|| missing("device_code"))?;
            Ok(serde_json::to_value(auth::exchange(&config, code)?)?)
        }
        Some("credential_validate") => {
            let credential = required_credential(&request)?;
            Ok(json!({"valid": innertube::validate_credential(&config, &credential)?}))
        }
        Some("credential_renew") => {
            let credential = required_credential(&request)?;
            Ok(serde_json::to_value(auth::renew(&config, &credential)?)?)
        }
        Some("credential_encode") => {
            let credential = required_credential(&request)?;
            Ok(json!({"encoded": auth::encode_credential(&credential)?}))
        }
        Some("credential_decode") => {
            let encoded = request["encoded"]
                .as_str()
                .ok_or_else(|| missing("encoded"))?;
            Ok(serde_json::to_value(auth::decode_credential(encoded)?)?)
        }
        Some("accounts_list") => {
            let credential = required_auth(&request)?;
            innertube::accounts_list(&config, &credential)
        }
        Some("player") => {
            let credential = optional_credential(&request)?;
            let video_id = request["video_id"]
                .as_str()
                .ok_or_else(|| missing("video_id"))?;
            let visitor_data = request["visitor_data"].as_str().unwrap_or("");
            let timestamp = request["signature_timestamp"].as_i64().unwrap_or(0);
            let preference = request["html5_preference"]
                .as_str()
                .unwrap_or("HTML5_PREF_WANTS");
            // The default is the fast path (anonymous first, signed in only when that is
            // gated); `signed_in: true` asks the account first, `signed_in: false` never
            // uses a credential.
            let signed_in = request["signed_in"].as_bool();
            innertube::player(
                &config,
                credential.as_ref(),
                video_id,
                visitor_data,
                timestamp,
                preference,
                signed_in,
            )
        }
        Some("browse") => catalog(&config, &request, innertube::browse),
        Some("search") => catalog(&config, &request, innertube::search),
        Some("next") => catalog(&config, &request, innertube::next),
        Some("rate") => {
            let credential = required_auth(&request)?;
            let video_id = request["video_id"]
                .as_str()
                .ok_or_else(|| missing("video_id"))?;
            let rating = match request["rating"].as_str() {
                Some("like") => innertube::Rating::Like,
                Some("dislike") => innertube::Rating::Dislike,
                Some("none") => innertube::Rating::None,
                _ => {
                    return Err(Error::InvalidInput(
                        "The rating must be like, dislike, or none.".into(),
                    ));
                }
            };
            innertube::rate(
                &config,
                &credential,
                video_id,
                rating,
                request["visitor_data"].as_str().unwrap_or(""),
            )
        }
        Some("subscribe" | "unsubscribe") => {
            let credential = required_auth(&request)?;
            let channel_id = request["channel_id"]
                .as_str()
                .ok_or_else(|| missing("channel_id"))?;
            let visitor_data = request["visitor_data"].as_str().unwrap_or("");
            if request["type"] == "subscribe" {
                innertube::subscribe(&config, &credential, channel_id, visitor_data)
            } else {
                innertube::unsubscribe(&config, &credential, channel_id, visitor_data)
            }
        }
        Some("watch_later_add" | "watch_later_remove") => {
            let credential = required_auth(&request)?;
            let video_id = request["video_id"]
                .as_str()
                .ok_or_else(|| missing("video_id"))?;
            let visitor_data = request["visitor_data"].as_str().unwrap_or("");
            if request["type"] == "watch_later_add" {
                innertube::watch_later_add(&config, &credential, video_id, visitor_data)
            } else {
                innertube::watch_later_remove(&config, &credential, video_id, visitor_data)
            }
        }
        Some("watch_report") => {
            let credential = required_auth(&request)?;
            let report: innertube::WatchReport = decode_input(request["report"].clone(), "report")?;
            let visitor_data = request["visitor_data"].as_str().unwrap_or("");
            let status = innertube::watch_report(&config, &credential, visitor_data, &report)?;
            Ok(json!({"status": status}))
        }
        Some("video") => {
            let credential = optional_credential(&request)?;
            let video_id = request["video_id"]
                .as_str()
                .ok_or_else(|| missing("video_id"))?;
            let visitor_data = request["visitor_data"].as_str().unwrap_or("");
            let parts = metadata::Parts::from_request(&request);
            let video =
                metadata::video(&config, credential.as_ref(), video_id, visitor_data, &parts)?;
            Ok(serde_json::to_value(video)?)
        }
        Some("channel") => {
            let credential = optional_credential(&request)?;
            let channel_id = request["channel_id"]
                .as_str()
                .ok_or_else(|| missing("channel_id"))?;
            let visitor_data = request["visitor_data"].as_str().unwrap_or("");
            let channel =
                metadata::channel(&config, credential.as_ref(), channel_id, visitor_data)?;
            Ok(serde_json::to_value(channel)?)
        }
        Some("uploads") => {
            let channel_id = request["channel_id"]
                .as_str()
                .ok_or_else(|| missing("channel_id"))?;
            let continuation = request["continuation"].as_str();
            let uploads = metadata::uploads(&config, channel_id, continuation)?;
            Ok(serde_json::to_value(uploads)?)
        }
        Some("parse_video") => {
            let answer = request
                .get("json")
                .or_else(|| request.get("answer"))
                .ok_or_else(|| missing("json"))?;
            let html = request["html"].as_str();
            let video_id = request["video_id"].as_str();
            let parts = metadata::Parts::from_request(&request);
            let video = metadata::parse_video(answer, html, video_id, &parts)?;
            Ok(serde_json::to_value(video)?)
        }
        Some("watch_page_diag") => {
            let credential = optional_credential(&request)?;
            let video_id = request["video_id"]
                .as_str()
                .ok_or_else(|| missing("video_id"))?;
            let visitor_data = request["visitor_data"].as_str().unwrap_or("");
            let diagnostics = metadata::watch_page_diagnostics(
                &config,
                credential.as_ref(),
                video_id,
                visitor_data,
            )?;
            Ok(serde_json::to_value(diagnostics)?)
        }
        Some("parse_channel") => {
            let answer = request.get("json").or_else(|| request.get("answer"));
            let html = request["html"].as_str();
            let channel_id = request["channel_id"]
                .as_str()
                .ok_or_else(|| missing("channel_id"))?;
            let channel = metadata::parse_channel(answer, html, channel_id)?;
            Ok(serde_json::to_value(channel)?)
        }
        Some("parse_cards") => {
            let answer = request
                .get("json")
                .or_else(|| request.get("answer"))
                .ok_or_else(|| missing("json"))?;
            if !answer.is_object() {
                return Err(Error::InvalidInput(
                    "The request's json is not a catalog object.".into(),
                ));
            }
            Ok(serde_json::to_value(cards::parse_cards(answer))?)
        }
        Some("parse_player") => {
            let fallback = request["video_id"].as_str();
            let playback = innertube::parse_player_with_id(&request["json"], fallback)?;
            Ok(serde_json::to_value(playback)?)
        }
        Some("n_parameters") => {
            let playback: innertube::Playback =
                decode_input(request["playback"].clone(), "playback")?;
            Ok(json!(innertube::n_parameters(&playback)))
        }
        Some("replace_n") => {
            let playback: innertube::Playback =
                decode_input(request["playback"].clone(), "playback")?;
            let solved: BTreeMap<String, String> =
                decode_input(request["solved"].clone(), "solved")?;
            let formats = playback
                .formats
                .into_iter()
                .map(|format| {
                    let url = format.url.map(|url| innertube::replace_n(&url, &solved));
                    let cipher = format.cipher.map(|cipher| innertube::Cipher {
                        url: innertube::replace_n(&cipher.url, &solved),
                        ..cipher
                    });
                    innertube::StreamFormat {
                        url,
                        cipher,
                        ..format
                    }
                })
                .collect();
            let hls_manifest_url = playback
                .hls_manifest_url
                .map(|url| innertube::replace_n(&url, &solved));
            Ok(serde_json::to_value(innertube::Playback {
                formats,
                hls_manifest_url,
                ..playback
            })?)
        }
        Some("hls_master") => {
            let playback: innertube::Playback =
                decode_input(request["playback"].clone(), "playback")?;
            let options = hls_options(&request)?;
            Ok(serde_json::to_value(hls::master_with(&playback, &options)?)?)
        }
        Some("hls_media") => {
            let playback: innertube::Playback =
                decode_input(request["playback"].clone(), "playback")?;
            let options = hls_options(&request)?;
            let formats: Option<Vec<usize>> = match request.get("formats") {
                Some(value) if !value.is_null() => Some(decode_input(value.clone(), "formats")?),
                _ => None,
            };
            // `segment_uri` is a template with `{name}` for the media playlist's name, so a
            // host can route segments through its own origin.
            let template = request["segment_uri"]
                .as_str()
                .filter(|template| !template.is_empty())
                .map(str::to_string);
            let map = |name: &str| {
                template
                    .as_ref()
                    .map(|template| template.replace("{name}", name))
                    .unwrap_or_default()
            };
            let segment_uri = template.as_ref().map(|_| {
                &map as &dyn Fn(&str) -> String
            });
            Ok(serde_json::to_value(hls::media_with(
                &config,
                &playback,
                &options,
                formats.as_deref(),
                segment_uri,
            )?)?)
        }
        Some("probe") => {
            let playback: innertube::Playback =
                decode_input(request["playback"].clone(), "playback")?;
            let options = hls_options(&request)?;
            let retry = request["retry_ms"]
                .as_u64()
                .map(std::time::Duration::from_millis)
                .unwrap_or(crate::probe::RETRY_WINDOW);
            Ok(serde_json::to_value(crate::probe::probe(
                &config,
                &playback,
                &options,
                retry,
            )?)?)
        }
        Some("player_script") => {
            let which = match request["kind"].as_str() {
                Some("current") => crate::script::Which::Current,
                _ => crate::script::Which::Downgraded,
            };
            let script = match request["player_id"].as_str() {
                Some(player_id) if !player_id.is_empty() => {
                    crate::script::fetch_script_by_id(&config, player_id, which)?
                }
                _ => crate::script::fetch_script(&config, which)?,
            };
            // The library pays a script version's first compile here, when it first sees the
            // script, rather than on a click's resolve. A failed warm leaves the script cold.
            let _ = crate::solver::warm(&script.source);
            Ok(serde_json::to_value(script)?)
        }
        Some("resolve") => {
            let playback: innertube::Playback =
                decode_input(request["playback"].clone(), "playback")?;
            let mut n: BTreeMap<String, String> = match request.get("n") {
                Some(value) if !value.is_null() => decode_input(value.clone(), "n")?,
                _ => BTreeMap::new(),
            };
            let mut signatures: BTreeMap<String, String> = match request.get("signatures") {
                Some(value) if !value.is_null() => decode_input(value.clone(), "signatures")?,
                _ => BTreeMap::new(),
            };
            // With the player script the answer was built with, the core solves the remaining
            // challenges itself; host-supplied values still win where both are present. A
            // host may pass the script source (`player_script`), or name it (`script` with a
            // `player_id` or `url`) and let the core fetch and cache it.
            //
            // The script-format edge case is bounded to one second when the core fetches the
            // script itself (a changed script format), so a click's resolve stays inside the
            // playback budget; a host-supplied script uses the operation's own deadline.
            // The fetch is bounded to one second; the solve is bounded to one second for a
            // script this process has already compiled (warm) and to the operation's own
            // deadline for a script's first compile (cold), which the library pays once per
            // script version when it first sees it (`player_script`, or this call).
            let host_script = request["player_script"]
                .as_str()
                .is_some_and(|script| !script.is_empty());
            let fetch_budget = |left: std::time::Duration| {
                Some(crate::deadline::scope(Some(
                    left.min(std::time::Duration::from_secs(1)).as_millis() as u64,
                )))
            };
            let mut script_signature_timestamp = None;
            let script_source = match request["player_script"].as_str() {
                Some(script) if !script.is_empty() => Some(script.to_string()),
                _ => {
                    let left = crate::deadline::remaining()
                        .unwrap_or(std::time::Duration::from_secs(1));
                    let _fetch_budget = if host_script { None } else { fetch_budget(left) };
                    match request.get("script") {
                        Some(script) if !script.is_null() => {
                            let player_id = script["player_id"].as_str();
                            Some(
                                crate::script::script_for_timestamp(
                                    &config,
                                    player_id,
                                    playback.signature_timestamp,
                                )?
                                .source,
                            )
                        }
                        // No script named: the core fetches the TV player script whose
                        // timestamp matches the one the player request carried, unless the
                        // host asked for no network (`"fetch": false`).
                        _ if request["fetch"] != false
                            && !playback.unresolved(&n, &signatures).is_empty() =>
                        {
                            Some(
                                crate::script::script_for_timestamp(
                                    &config,
                                    None,
                                    playback.signature_timestamp,
                                )?
                                .source,
                            )
                        }
                        _ => None,
                    }
                }
            };
            if let Some(script) = script_source.as_deref()
                && !script.is_empty()
            {
                let challenges = playback.challenges();
                let mut wanted_n = Vec::new();
                let mut wanted_s = Vec::new();
                for challenge in &challenges {
                    for value in &challenge.n {
                        if !n.contains_key(value) && !wanted_n.contains(value) {
                            wanted_n.push(value.clone());
                        }
                    }
                    if let Some(signature) = &challenge.signature
                        && !signatures.contains_key(&signature.s)
                        && !wanted_s.contains(&signature.s)
                    {
                        wanted_s.push(signature.s.clone());
                    }
                }
                // A warm script solves within one second; a script's first compile gets the
                // operation's own deadline (or the solver's limit without one).
                let solve_limit = if crate::solver::is_warm(script) {
                    crate::deadline::remaining()
                        .map(|left| left.min(std::time::Duration::from_secs(1)))
                        .unwrap_or(std::time::Duration::from_secs(1))
                } else {
                    crate::deadline::remaining()
                        .unwrap_or(std::time::Duration::from_secs(60))
                };
                let _solve_budget =
                    crate::deadline::scope(Some(solve_limit.as_millis() as u64));
                let solved = crate::solver::solve(script, &wanted_n, &wanted_s)?;
                script_signature_timestamp = solved.script_signature_timestamp;
                for (raw, solved) in solved.n {
                    n.entry(raw).or_insert(solved);
                }
                for (raw, solved) in solved.signatures {
                    signatures.entry(raw).or_insert(solved);
                }
            }
            let unresolved = playback.unresolved(&n, &signatures);
            let resolved = playback.resolve(&n, &signatures);
            let mut result = json!({"playback": resolved, "unresolved": unresolved});
            if let Some(timestamp) = script_signature_timestamp {
                result["script_signature_timestamp"] = json!(timestamp);
            }
            Ok(result)
        }
        _ => Err(Error::InvalidInput("Unknown request type.".into())),
    }
}

fn hls_options(request: &Value) -> Result<hls::HlsOptions> {
    match request.get("options") {
        Some(value) if !value.is_null() => decode_input(value.clone(), "options"),
        _ => Ok(hls::HlsOptions::default()),
    }
}

fn optional_credential(request: &Value) -> Result<Option<Credential>> {
    if let Some(encoded) = request["credential"].as_str() {
        return auth::decode_credential(encoded).map(Some);
    }
    if !request["credential"].is_null() {
        return decode_input(request["credential"].clone(), "credential").map(Some);
    }
    Ok(None)
}

fn required_credential(request: &Value) -> Result<Credential> {
    optional_credential(request)?.ok_or_else(|| missing("credential"))
}

fn required_auth(request: &Value) -> Result<Credential> {
    optional_credential(request)?.ok_or(Error::AuthenticationRequired { status: None })
}

type CatalogCall = fn(&Config, Option<&Credential>, &Value, &str, &str, &str) -> Result<Value>;

/// One of the catalog calls, which take the same request shape: a body, the client version the
/// host presents, and an optional credential.
fn catalog(config: &Config, request: &Value, call: CatalogCall) -> Result<Value> {
    let credential = optional_credential(request)?;
    let body = request["body"].clone();
    if credential.is_none() && request["type"] == "browse" && is_personal_browse(&body) {
        return Err(Error::AuthenticationRequired { status: None });
    }
    let visitor_data = request["visitor_data"].as_str().unwrap_or("");
    let client_version = request["client_version"].as_str().unwrap_or(CLIENT_VERSION);
    let user_agent = request["user_agent"].as_str().unwrap_or(USER_AGENT);
    call(
        config,
        credential.as_ref(),
        &body,
        visitor_data,
        client_version,
        user_agent,
    )
}

fn is_personal_browse(body: &Value) -> bool {
    matches!(
        body["browseId"].as_str(),
        Some(
            "default"
                | "FEsubscriptions"
                | "FElibrary"
                | "FEhistory"
                | "VLLL"
                | "VLWL"
                | "FEplaylist_aggregation"
                | "FEchannels"
        )
    )
}

/// Decodes one part of the host's request, blaming the request rather than YouTube when it
/// does not have the expected shape.
fn decode_input<T: serde::de::DeserializeOwned>(value: Value, field: &str) -> Result<T> {
    serde_json::from_value(value)
        .map_err(|error| Error::InvalidInput(format!("The request's {field} is invalid: {error}")))
}

fn missing(field: &str) -> Error {
    Error::InvalidInput(format!("The request has no {field}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_in_an_operation_becomes_an_internal_error() {
        let error = guarded::<()>(|| panic!("boom")).unwrap_err();
        assert_eq!(error, Error::Internal("boom".into()));
    }

    #[test]
    fn a_host_request_that_is_not_json_is_invalid_input() {
        let error = handle("{", Surface::Control).unwrap_err();
        assert!(matches!(error, Error::InvalidInput(_)), "{error:?}");
    }
}
