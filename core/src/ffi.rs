use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char};
use std::ptr;

use serde_json::{Value, json};

use crate::auth::{self, Config};
use crate::Session;
use crate::error::{Error, Result};
use crate::hls;
use crate::innertube;
use crate::{CLIENT_VERSION, USER_AGENT};

/// Calls one of the crate's functions. `request_json` is a JSON object with a `type`; the answer
/// is a JSON object with `ok` and either `result` or `error`.
///
/// # Safety
/// `request_json` must point to a valid NUL-terminated UTF-8 string. The returned string must be
/// released with `yttv_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yttv_call(request_json: *const c_char) -> *mut c_char {
    if request_json.is_null() {
        return response(Err(Error::InvalidInput("The request is null.".into())));
    }
    let request = match unsafe { CStr::from_ptr(request_json) }.to_str() {
        Ok(text) => text,
        Err(_) => return response(Err(Error::InvalidInput("The request is not UTF-8.".into()))),
    };
    response(handle(request))
}

/// Releases a string returned by `yttv_call`.
///
/// # Safety
/// `string` must be a pointer returned by `yttv_call` that has not been released before.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yttv_string_free(string: *mut c_char) {
    if !string.is_null() {
        drop(unsafe { CString::from_raw(string) });
    }
}

fn response(result: Result<Value>) -> *mut c_char {
    let text = match result {
        Ok(result) => json!({"ok": true, "result": result}).to_string(),
        Err(error) => {
            let status = match &error {
                Error::Api { status, .. } => *status,
                _ => None,
            };
            json!({"ok": false, "error": {"message": error.to_string(), "status": status}}).to_string()
        }
    };
    CString::new(text).map(CString::into_raw).unwrap_or(ptr::null_mut())
}

fn handle(request: &str) -> Result<Value> {
    let request: Value = serde_json::from_str(request)?;
    let config: Config = request
        .get("config")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    match request["type"].as_str() {
        Some("device_code") => {
            let device_id = request["device_id"].as_str().unwrap_or("youtube-tv-core");
            Ok(serde_json::to_value(auth::device_code(&config, device_id)?)?)
        }
        Some("exchange") => {
            let code = request["device_code"].as_str().ok_or_else(|| missing("device_code"))?;
            Ok(serde_json::to_value(auth::exchange(&config, code)?)?)
        }
        Some("refresh") => {
            let token = request["refresh_token"].as_str().ok_or_else(|| missing("refresh_token"))?;
            Ok(serde_json::to_value(auth::refresh(&config, token)?)?)
        }
        Some("accounts_list") => {
            let session = session(&request)?;
            innertube::accounts_list(&config, &session)
        }
        Some("player") => {
            let session = session(&request)?;
            let video_id = request["video_id"].as_str().ok_or_else(|| missing("video_id"))?;
            let visitor_data = request["visitor_data"].as_str().unwrap_or("");
            let timestamp = request["signature_timestamp"].as_i64().unwrap_or(0);
            let preference = request["html5_preference"].as_str().unwrap_or("HTML5_PREF_WANTS");
            innertube::player(&config, &session, video_id, visitor_data, timestamp, preference)
        }
        Some("browse") => catalog(&config, &request, innertube::browse),
        Some("search") => catalog(&config, &request, innertube::search),
        Some("next") => catalog(&config, &request, innertube::next),
        Some("watch_report") => {
            let session = session(&request)?;
            let report: innertube::WatchReport =
                serde_json::from_value(request["report"].clone())?;
            let visitor_data = request["visitor_data"].as_str().unwrap_or("");
            let status = innertube::watch_report(&config, &session, visitor_data, &report)?;
            Ok(json!({"status": status}))
        }
        Some("parse_player") => {
            let playback = innertube::parse_player(&request["json"])?;
            Ok(serde_json::to_value(playback)?)
        }
        Some("n_parameters") => {
            let playback: innertube::Playback = serde_json::from_value(request["playback"].clone())?;
            Ok(json!(innertube::n_parameters(&playback)))
        }
        Some("replace_n") => {
            let playback: innertube::Playback = serde_json::from_value(request["playback"].clone())?;
            let solved: BTreeMap<String, String> =
                serde_json::from_value(request["solved"].clone())?;
            let formats = playback
                .formats
                .into_iter()
                .map(|format| innertube::StreamFormat {
                    url: innertube::replace_n(&format.url, &solved),
                    ..format
                })
                .collect();
            Ok(serde_json::to_value(innertube::Playback { formats, ..playback })?)
        }
        Some("hls_master") => {
            let playback: innertube::Playback = serde_json::from_value(request["playback"].clone())?;
            Ok(serde_json::to_value(hls::master(&playback)?)?)
        }
        _ => Err(Error::InvalidInput("Unknown request type.".into())),
    }
}

fn session(request: &Value) -> Result<Session> {
    Ok(Session {
        access_token: request["session"]["access_token"]
            .as_str()
            .ok_or_else(|| missing("session.access_token"))?
            .to_string(),
        page_id: request["session"]["page_id"].as_str().map(str::to_string),
    })
}

fn optional_session(request: &Value) -> Result<Option<Session>> {
    if request["session"].is_null() || request["session"]["access_token"].as_str().is_none() {
        return Ok(None);
    }
    session(request).map(Some)
}

/// One of the catalog calls, which take the same request shape: a body, the client version the
/// host presents, and an optional session.
fn catalog(
    config: &Config,
    request: &Value,
    call: fn(&Config, Option<&Session>, &Value, &str, &str, &str) -> Result<Value>,
) -> Result<Value> {
    let session = optional_session(request)?;
    let body = request["body"].clone();
    let visitor_data = request["visitor_data"].as_str().unwrap_or("");
    let client_version = request["client_version"].as_str().unwrap_or(CLIENT_VERSION);
    let user_agent = request["user_agent"].as_str().unwrap_or(USER_AGENT);
    call(config, session.as_ref(), &body, visitor_data, client_version, user_agent)
}

fn missing(field: &str) -> Error {
    Error::InvalidInput(format!("The request has no {field}."))
}
