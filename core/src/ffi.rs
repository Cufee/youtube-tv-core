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
                | "delivery"
                | "delivery_status"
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
                | "member_access"
                | "recommendation_menu"
                | "not_interested"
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
    let config = match request.get("config") {
        Some(value) if !value.is_null() => decode_input(value.clone(), "config"),
        _ => Ok(Config::default()),
    };
    if matches!(operation, "recommendation_menu" | "not_interested") {
        // Both input decoding and an upstream refusal can echo private request values.
        return guarded(|| {
            crate::account::recommendation(&config?, &required_auth(&request)?, &request)
        })
        .map_err(crate::account::public_error);
    }
    let config = config?;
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
        Some("member_access") => {
            let credential = required_auth(&request)?;
            let video_id = request["video_id"]
                .as_str()
                .ok_or_else(|| missing("video_id"))?;
            let timestamp = match request.get("signature_timestamp") {
                None => 0,
                Some(value) => value
                    .as_i64()
                    .filter(|&t| t > 0)
                    .ok_or_else(|| Error::InvalidInput("Invalid signature_timestamp.".into()))?,
            };
            let allowed = innertube::member_access(&config, &credential, video_id, timestamp)?;
            Ok(json!({"allowed": allowed}))
        }
        Some("player") => {
            let video_id = request["video_id"]
                .as_str()
                .ok_or_else(|| missing("video_id"))?;
            let visitor_data = request["visitor_data"].as_str().unwrap_or("");
            let timestamp = request["signature_timestamp"].as_i64().unwrap_or(0);
            let preference = request["html5_preference"]
                .as_str()
                .unwrap_or("HTML5_PREF_WANTS");
            let signed_in = request["signed_in"].as_bool();
            // Whether the caller's player decodes AV1 (VTIsHardwareDecodeSupported on Apple).
            // When false, AV1 renditions are left out of the delivery ladder and its hints.
            // Servers proxying upstream HLS cannot share this process's loopback origin.
            let delivery_av1 = (request["delivery"] != false)
                .then(|| request["delivery_av1"].as_bool().unwrap_or(true));
            let mode = match &request["sabr"] {
                Value::Bool(false) => crate::sabr::Mode::Disabled,
                Value::String(value) if value == "host" => crate::sabr::Mode::Host,
                _ => crate::sabr::Mode::Native,
            };
            if request["anonymous_sabr"] == true {
                let Some(av1) = delivery_av1.filter(|_| mode != crate::sabr::Mode::Disabled) else {
                    return Err(Error::InvalidInput(
                        "Anonymous SABR requires local delivery.".into(),
                    ));
                };
                if signed_in == Some(true) {
                    return Err(Error::InvalidInput(
                        "Anonymous SABR cannot be signed in.".into(),
                    ));
                }
                return innertube::anonymous_sabr(
                    &config,
                    video_id,
                    visitor_data,
                    timestamp,
                    preference,
                    av1,
                    mode,
                );
            }
            // An explicit signed_in choice takes precedence over anonymous_first.
            let credential = if signed_in == Some(false) {
                None
            } else {
                optional_credential(&request)?
            };
            innertube::player_with_sabr(
                &config,
                credential.as_ref(),
                video_id,
                visitor_data,
                timestamp,
                preference,
                signed_in.is_none() && request["anonymous_first"] == true,
                delivery_av1,
                mode,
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
        Some("delivery") => {
            let playback: innertube::Playback =
                decode_input(request["playback"].clone(), "playback")?;
            let resolved = request["resolved"].as_bool() == Some(true);
            let av1 = request["delivery_av1"].as_bool().unwrap_or(true);
            let (url, max_height, max_fps, expires_at) =
                crate::delivery::start(&playback, !resolved, av1).ok_or_else(|| {
                    Error::InvalidInput(
                        "The playback has no separate video and audio streams to deliver.".into(),
                    )
                })?;
            Ok(json!({
                "url": url,
                "max_height": max_height,
                "max_fps": max_fps,
                "expires_at": expires_at,
                "av1": av1,
            }))
        }
        Some("delivery_status") => {
            let url = request["url"]
                .as_str()
                .ok_or_else(|| missing("url"))?;
            let (pair, start_ms) = sabr_startup(&request, false);
            let video_id = request.get("video_id").map(|id| id.as_str().unwrap_or(""));
            let (valid, expires_at, segment) =
                crate::delivery::status_with_segment(url, video_id, pair, start_ms);
            let result = json!({
                "valid": valid, "expires_at": expires_at,
                "delivery_listener_restarts": crate::delivery::listener_restarts(),
            });
            Ok(with_sabr_segment(result, segment))
        }
        Some("probe") => {
            let playback: innertube::Playback =
                decode_input(request["playback"].clone(), "playback")?;
            let options = hls_options(&request)?;
            let retry = request["retry_ms"]
                .as_u64()
                .map(std::time::Duration::from_millis)
                .unwrap_or(crate::probe::RETRY_WINDOW);
            let n = match request.get("n") {
                Some(value) if !value.is_null() => decode_input(value.clone(), "n")?,
                _ => BTreeMap::new(),
            };
            let (pair, start_ms) = sabr_startup(&request, playback.is_live);
            let (probe, segment) = crate::probe::probe_with_n(
                &config, &playback, &options, retry, &n, pair, start_ms,
            )?;
            Ok(with_sabr_segment(serde_json::to_value(probe)?, segment))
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
            // A host which runs the script itself only needs the shared source cache.
            if request["warm"] != false {
                let _ = crate::solver::warm(&script.source);
            }
            Ok(serde_json::to_value(script)?)
        }
        Some("resolve") => {
            let playback: innertube::Playback =
                decode_input(request["playback"].clone(), "playback")?;
            let n: BTreeMap<String, String> = match request.get("n") {
                Some(value) if !value.is_null() => decode_input(value.clone(), "n")?,
                _ => BTreeMap::new(),
            };
            let signatures: BTreeMap<String, String> = match request.get("signatures") {
                Some(value) if !value.is_null() => decode_input(value.clone(), "signatures")?,
                _ => BTreeMap::new(),
            };
            let player_script = request["player_script"]
                .as_str()
                .filter(|script| !script.is_empty())
                .map(str::to_string);
            let script: Option<crate::resolve::ScriptChoice> = match request.get("script") {
                Some(value) if !value.is_null() => Some(decode_input(value.clone(), "script")?),
                _ => None,
            };
            let options = crate::resolve::ResolveOptions {
                n,
                signatures,
                player_script,
                script,
                fetch: request["fetch"] != false,
            };
            let resolved = crate::resolve::resolve(&config, &playback, options)?;
            let mut result = json!({
                "playback": resolved.playback,
                "unresolved": resolved.unresolved,
            });
            if let Some(timestamp) = resolved.script_signature_timestamp {
                result["script_signature_timestamp"] = json!(timestamp);
            }
            Ok(result)
        }
        _ => Err(Error::InvalidInput("Unknown request type.".into())),
    }
}

fn sabr_startup(request: &Value, is_live: bool) -> (Option<(&str, &str)>, i64) {
    let startup = &request["sabr_startup"];
    let pair = startup["video_url"]
        .as_str()
        .zip(startup["audio_url"].as_str());
    let key = if pair.is_some() {
        "sabr_file_start_ms"
    } else {
        "sabr_start_ms"
    };
    let start_ms = request[key]
        .as_i64()
        .filter(|&ms| ms > 0 && !is_live)
        .unwrap_or(0);
    (pair, start_ms)
}

fn with_sabr_segment(mut result: Value, segment: Option<crate::delivery::SabrSegment>) -> Value {
    use crate::delivery::SabrSegment;
    match segment {
        Some(SabrSegment::Hls(range)) => {
            result["sabr_video_segment"] = json!({"start_ms": range.start, "end_ms": range.end});
        }
        Some(SabrSegment::File { itag, range }) => {
            result["sabr_file_segment"] = json!({
                "itag": itag, "start_ms": range.start, "end_ms": range.end,
            });
        }
        None => {}
    }
    result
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
    fn sabr_probe_resumes_only_hls_vod_inside_the_registered_duration() {
        let request = |fragment| {
            let playback = crate::delivery::tests::sabr_fixture(fragment);
            json!({"type": "probe", "playback": {
                "video_id": playback.video_id, "hls_manifest_url": playback.hls_manifest_url,
                "formats": []
            }})
        };
        let probe = |request: &Value, segment: Option<Value>| {
            let result = handle(&request.to_string(), Surface::Player).unwrap();
            assert_eq!(result["served"], true);
            assert_eq!(result["kind"], "sabr");
            assert_eq!(result["attempts"], 1);
            assert_eq!(result.get("sabr_video_segment"), segment.as_ref());
            assert!(result.get("sabr_file_segment").is_none());
            result["itag"].clone()
        };

        // The HLS tracks have only the second fragment. The WebM and its
        // selected AAC language have only the first.
        let mut resume = request(1);
        resume["sabr_start_ms"] = json!(2500);
        let segment = json!({"start_ms": 2000, "end_ms": 5000});
        assert_eq!(probe(&resume, Some(segment)), "137");
        let base = resume["playback"]["hls_manifest_url"]
            .as_str()
            .unwrap()
            .strip_suffix("/master.m3u8")
            .unwrap();
        resume["sabr_startup"] = json!({
            "video_url": format!("{base}/files/0"), "audio_url": format!("{base}/files/2")
        });
        assert_eq!(probe(&resume, None), "313");

        let mut initial = request(0);
        assert_eq!(probe(&initial, None), "137");
        initial["playback"]["duration_seconds"] = json!(60);
        for hint in [
            json!(null),
            json!(0),
            json!(-1),
            json!(2500.5),
            json!("2500"),
            json!(5000),
            json!(5500),
            json!(u64::MAX),
        ] {
            initial["sabr_start_ms"] = hint;
            assert_eq!(probe(&initial, None), "137");
        }
        initial["playback"]["is_live"] = json!(true);
        initial["sabr_start_ms"] = json!(2500);
        assert_eq!(probe(&initial, None), "137");
    }

    #[test]
    fn sabr_file_hint_uses_the_selected_webm_cue_without_seeking_during_prime() {
        let playback = crate::delivery::tests::sabr_fixture(0);
        let url = playback.hls_manifest_url.as_deref().unwrap();
        let base = url.strip_suffix("/master.m3u8").unwrap();
        let call = |request: &Value| handle(&request.to_string(), Surface::Player).unwrap();
        let mut request = json!({
            "type": "probe", "playback": playback,
            "sabr_startup": {
                "video_url": format!("{base}/files/0"), "audio_url": format!("{base}/files/2")
            },
            "sabr_file_start_ms": 2500, "sabr_start_ms": 2100
        });
        // Both files have only their first fragment cached. HLS has
        // a different second boundary, even for this same video.
        let second = json!({"itag": "313", "start_ms": 2400, "end_ms": 5000});
        let probe = call(&request);
        assert_eq!(probe["served"], true);
        assert_eq!(probe["kind"], "sabr");
        assert_eq!(probe["itag"], "313");
        assert_eq!(probe["sabr_file_segment"], second);
        assert!(probe.get("sabr_video_segment").is_none());
        request["playback"]["is_live"] = json!(true);
        assert!(call(&request).get("sabr_file_segment").is_none());

        request["type"] = json!("delivery_status");
        request["url"] = json!(url);
        for id in [None, Some(json!("other")), Some(json!(null))] {
            if let Some(id) = id {
                request["video_id"] = id;
            }
            let result = call(&request);
            assert_eq!(result["valid"], true);
            assert!(result.get("sabr_file_segment").is_none());
        }
        request["video_id"] = json!(playback.video_id);
        for invalid in [
            format!("{base}/files/0"),
            format!("{url}?other"),
            format!("{base}x/master.m3u8"),
        ] {
            request["url"] = json!(invalid);
            assert!(call(&request).get("sabr_file_segment").is_none());
        }
        request["url"] = json!(url);
        for hint in [
            json!(0),
            json!(-1),
            json!(1.2),
            json!("1"),
            json!(5000),
            json!(u64::MAX),
        ] {
            request["sabr_file_start_ms"] = hint;
            assert!(call(&request).get("sabr_file_segment").is_none());
        }
        request["sabr_file_start_ms"] = json!(2400);
        assert_eq!(call(&request)["sabr_file_segment"], second);
        request["sabr_file_start_ms"] = json!(2399);
        assert_eq!(
            call(&request)["sabr_file_segment"],
            json!({"itag":"313", "start_ms":0, "end_ms":2400})
        );
        request["sabr_startup"] = Value::Null;
        let hls = call(&request);
        assert!(hls.get("sabr_file_segment").is_none());
        assert_eq!(hls["sabr_video_segment"]["start_ms"], 2000);
    }

    #[test]
    fn delivery_status_uses_the_current_hint_and_only_the_registered_master() {
        // Only the second fragment is cached. A status request can still
        // describe the first directly from the index, without another probe.
        let playback = crate::delivery::tests::sabr_fixture(1);
        let url = playback.hls_manifest_url.unwrap();
        let status = |request: &Value| handle(&request.to_string(), Surface::Player).unwrap();
        let mut request = json!({"type": "delivery_status", "url": url});
        let plain = status(&request);
        assert_eq!(plain["valid"], true);
        assert!(plain.get("sabr_video_segment").is_none());
        let first = json!({"start_ms": 0, "end_ms": 2000});
        let second = json!({"start_ms": 2000, "end_ms": 5000});
        for (ms, segment) in [
            (4999, &second),
            (1999, &first),
            (2000, &second),
            (1, &first),
        ] {
            request["sabr_start_ms"] = json!(ms);
            let result = status(&request);
            assert_eq!(&result["sabr_video_segment"], segment);
            assert_eq!(result["expires_at"], plain["expires_at"]);
            request["video_id"] = json!(playback.video_id);
        }
        for hint in [json!(0), json!(-1), json!(1.2), json!("1"), json!(5000)] {
            request["sabr_start_ms"] = hint;
            assert!(status(&request).get("sabr_video_segment").is_none());
        }
        request["sabr_start_ms"] = json!(2500);
        request["video_id"] = json!("other");
        let mismatch = status(&request);
        assert_eq!(mismatch["valid"], true);
        assert!(mismatch.get("sabr_video_segment").is_none());
        request["video_id"] = json!(playback.video_id);
        let base = url.strip_suffix("/master.m3u8").unwrap();
        for invalid in [
            format!("{base}/files/0"),
            format!("{url}?other"),
            format!("{base}x/master.m3u8"),
        ] {
            request["url"] = json!(invalid);
            assert!(status(&request).get("sabr_video_segment").is_none());
        }
        request["url"] = json!(url);
        request["sabr_startup"] = json!({
            "video_url": format!("{base}/files/0"), "audio_url": format!("{base}/files/2")
        });
        assert!(status(&request).get("sabr_video_segment").is_none());
    }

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
