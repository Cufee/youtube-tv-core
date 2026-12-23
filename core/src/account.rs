//! Signed-in TV recommendation actions. Menu parameters and feedback tokens are opaque.
use crate::auth::Config;
use crate::error::{Error, Result};
use crate::{CLIENT_VERSION, Credential, USER_AGENT, innertube};
use serde_json::{Value, json};

pub(crate) fn recommendation(
    config: &Config,
    credential: &Credential,
    request: &Value,
) -> Result<Value> {
    if credential.access_token.trim().is_empty() {
        return Err(Error::AuthenticationRequired { status: None });
    }
    let post = |command: &str, body: Value| {
        innertube::call(
            config,
            Some(credential),
            command,
            &body,
            request["visitor_data"].as_str().unwrap_or(""),
            request["client_version"].as_str().unwrap_or(CLIENT_VERSION),
            request["user_agent"].as_str().unwrap_or(USER_AGENT),
        )
    };
    let required = |field: &str| {
        opaque(&request[field]).ok_or_else(|| Error::InvalidInput(format!("Invalid {field}.")))
    };
    match request["type"].as_str() {
        Some("recommendation_menu") => {
            let params = required("panel_params")?;
            let panel = post(
                "get_panel",
                json!({"panelId": "PAcontext_menu", "params": params}),
            )?;
            Ok(json!({"feedback_token": feedback_token(&panel)?}))
        }
        Some("not_interested") => {
            let token = required("feedback_token")?;
            let answer = post("feedback", json!({"feedbackTokens": [token]}))?;
            match answer["feedbackResponses"][0]["isProcessed"].as_bool() {
                Some(true) => Ok(json!({"processed": true})),
                Some(false) => Err(Error::Api {
                    status: None,
                    message: "Feedback was not processed.".into(),
                }),
                None => Err(invalid_response()),
            }
        }
        _ => Err(Error::InvalidInput("Unknown recommendation action.".into())),
    }
}

fn opaque(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || c.is_control()))
}

// Never search recursively. A follow-up overlay can contain other feedback commands,
// including the much broader "Don't recommend channel" action.
fn feedback_token(panel: &Value) -> Result<Option<&str>> {
    let items = panel["content"]["engagementPanelSectionListRenderer"]["content"]["listViewModel"]
        ["listItems"]
        .as_array()
        .ok_or_else(invalid_response)?;
    let mut matches = items
        .iter()
        .map(|item| &item["listItemViewModel"])
        .filter(|item| item["title"]["content"] == "Not interested");
    let Some(item) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(invalid_response());
    }
    let endpoint =
        &item["rendererContext"]["commandContext"]["onTap"]["innertubeCommand"]["feedbackEndpoint"];
    let follow_up = endpoint["actions"].as_array().is_some_and(|actions| {
        actions.iter().any(|action| {
            action["openClientOverlayAction"]["type"] == "CLIENT_OVERLAY_TYPE_DISMISSAL_FOLLOW_UP"
        })
    });
    if !follow_up {
        return Ok(None);
    }
    Ok(opaque(&endpoint["feedbackToken"]))
}

fn invalid_response() -> Error {
    Error::InvalidResponse("Invalid recommendation response.".into())
}

/// Only the error class and HTTP status are safe to return across this boundary.
pub(crate) fn public_error(error: Error) -> Error {
    match error {
        Error::AuthenticationRequired { .. } => error,
        Error::Api { status, .. } => Error::Api {
            status,
            message: "Recommendation request declined.".into(),
        },
        Error::Transport(_) => Error::Transport("Recommendation request failed.".into()),
        Error::InvalidInput(_) => Error::InvalidInput("Invalid recommendation request.".into()),
        Error::InvalidResponse(_) => invalid_response(),
        Error::Internal(_) | Error::SignIn { .. } => {
            Error::Internal("Recommendation request failed.".into())
        }
    }
}
