use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::deadline;
use crate::error::{Error, Result};
use crate::{Credential, DEVICE_MODEL, OAUTH_CLIENT_ID, OAUTH_CLIENT_SECRET, OAUTH_SCOPE};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The OAuth client and device to sign in as. The defaults are the TV app's.
#[derive(Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_client_id")]
    pub client_id: String,
    #[serde(default = "default_client_secret")]
    pub client_secret: String,
    #[serde(default = "default_scope")]
    pub scope: String,
    #[serde(default = "default_device_model")]
    pub device_model: String,
    #[serde(default = "default_auth_base")]
    pub auth_base_url: String,
    /// The site that serves watch reports and the public TV page.
    #[serde(default = "default_site_base")]
    pub site_base_url: String,
    /// An optional HTTP proxy URL for non-player requests: catalog calls (`browse`, `search`,
    /// `next`), `video`'s watch page, `channel`'s browse and page, and account actions. The
    /// `player` operation and `video`'s player request stay direct. When set, every proxied
    /// request goes through the proxy and a failed proxy is an error, never a direct retry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
}

/// The client secret and any proxy credentials stay out of logs.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("scope", &self.scope)
            .field("device_model", &self.device_model)
            .field("auth_base_url", &self.auth_base_url)
            .field("site_base_url", &self.site_base_url)
            .field("proxy_url", &self.proxy_url.as_ref().map(|_| "<set>"))
            .finish()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            client_id: default_client_id(),
            client_secret: default_client_secret(),
            scope: default_scope(),
            device_model: default_device_model(),
            auth_base_url: default_auth_base(),
            site_base_url: default_site_base(),
            proxy_url: None,
        }
    }
}

fn default_client_id() -> String {
    OAUTH_CLIENT_ID.to_string()
}
fn default_client_secret() -> String {
    OAUTH_CLIENT_SECRET.to_string()
}
fn default_scope() -> String {
    OAUTH_SCOPE.to_string()
}
fn default_device_model() -> String {
    DEVICE_MODEL.to_string()
}
fn default_auth_base() -> String {
    "https://www.youtube.com".to_string()
}
fn default_site_base() -> String {
    "https://www.youtube.com".to_string()
}

/// A sign-in code the user enters on another device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// Starts the device sign-in flow.
pub fn device_code(config: &Config, device_id: &str) -> Result<DeviceCode> {
    let body = json!({
        "client_id": config.client_id,
        "scope": config.scope,
        "device_id": device_id,
        "device_model": config.device_model,
    });
    let value = post_json(
        &format!("{}/o/oauth2/device/code", config.auth_base_url),
        &body,
    )?;
    let device_code = value["device_code"]
        .as_str()
        .ok_or_else(|| missing("device_code"))?;
    let user_code = value["user_code"]
        .as_str()
        .ok_or_else(|| missing("user_code"))?;
    Ok(DeviceCode {
        device_code: device_code.to_string(),
        user_code: user_code.to_string(),
        verification_url: value["verification_url"]
            .as_str()
            .or_else(|| value["verification_uri"].as_str())
            .or_else(|| value["verification_url_complete"].as_str())
            .unwrap_or("https://www.google.com/device")
            .to_string(),
        expires_in: value["expires_in"].as_u64().unwrap_or(1800),
        interval: value["interval"].as_u64().unwrap_or(5).max(1),
    })
}

/// Waits for the user to approve a sign-in. Hosts repeat this until it returns or the code expires.
pub fn exchange(config: &Config, device_code: &str) -> Result<Credential> {
    let body = json!({
        "client_id": config.client_id,
        "client_secret": config.client_secret,
        "code": device_code,
        "grant_type": "http://oauth.net/grant_type/device/1.0",
    });
    token(&format!("{}/o/oauth2/token", config.auth_base_url), &body)
}

fn refresh(config: &Config, refresh_token: &str) -> Result<Credential> {
    let body = json!({
        "client_id": config.client_id,
        "client_secret": config.client_secret,
        "refresh_token": refresh_token,
        "grant_type": "refresh_token",
    });
    token(&format!("{}/o/oauth2/token", config.auth_base_url), &body)
}

/// Renews a stored credential, preserving its refresh token and selected page when YouTube does
/// not return replacements.
pub fn renew(config: &Config, credential: &Credential) -> Result<Credential> {
    let refresh_token = credential
        .refresh_token
        .as_deref()
        .ok_or_else(|| Error::InvalidInput("The credential has no refresh_token.".into()))?;
    let mut renewed = refresh(config, refresh_token)?;
    if renewed.refresh_token.is_none() {
        renewed.refresh_token = credential.refresh_token.clone();
    }
    renewed.page_id = credential.page_id.clone();
    Ok(renewed)
}

/// Encodes a credential as one versioned, URL-safe string for portable storage. This encoding is
/// not encryption; hosts must protect the stored string as a credential.
pub fn encode_credential(credential: &Credential) -> Result<String> {
    let envelope = json!({"version": 1, "credential": credential});
    Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&envelope)?))
}

/// Restores a credential produced by `encode_credential`.
pub fn decode_credential(encoded: &str) -> Result<Credential> {
    let invalid = || Error::InvalidInput("The encoded credential is invalid.".into());
    let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| invalid())?;
    let envelope: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if envelope["version"].as_u64() != Some(1) {
        return Err(Error::InvalidInput(
            "The encoded credential version is not supported.".into(),
        ));
    }
    serde_json::from_value(envelope["credential"].clone()).map_err(|_| invalid())
}

/// A sign-in error from the OAuth token endpoint. The polling states keep their stable code;
/// a refused grant means the stored credential is no longer accepted.
fn token_error(error: &str, status: Option<u16>) -> Error {
    match error {
        "authorization_pending" | "slow_down" | "expired_token" | "access_denied" => {
            Error::SignIn {
                code: match error {
                    "authorization_pending" => "authorization_pending",
                    "slow_down" => "slow_down",
                    "expired_token" => "expired_token",
                    _ => "access_denied",
                },
                message: error.to_string(),
            }
        }
        "invalid_grant" => Error::AuthenticationRequired { status },
        other => Error::Api {
            status,
            message: other.to_string(),
        },
    }
}

fn token(url: &str, body: &Value) -> Result<Credential> {
    let value = post_json(url, body)?;
    if let Some(error) = value["error"].as_str() {
        return Err(token_error(error, None));
    }
    let access_token = value["access_token"]
        .as_str()
        .ok_or_else(|| missing("access_token"))?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let expires_at = now + value["expires_in"].as_u64().unwrap_or(3600);
    Ok(Credential {
        access_token: access_token.to_string(),
        refresh_token: value["refresh_token"].as_str().map(str::to_string),
        expires_at,
        page_id: None,
    })
}

fn post_json(url: &str, body: &Value) -> Result<Value> {
    let response = agent()
        .post(url)
        .timeout(deadline::limit(Duration::from_secs(15))?)
        .set("Content-Type", "application/json")
        .set("Accept", "application/json")
        .send_json(body.clone());
    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            // A pending device sign-in often answers HTTP 428 with the state in the JSON body.
            let text = response.into_string().unwrap_or_default();
            if let Ok(value) = serde_json::from_str::<Value>(&text)
                && let Some(error) = value["error"].as_str()
            {
                return Err(token_error(error, Some(status)));
            }
            return Err(Error::Api {
                status: Some(status),
                message: crate::error::truncate(text),
            });
        }
        Err(other) => return Err(Error::from(other)),
    };
    let text = response
        .into_string()
        .map_err(|error| Error::Transport(error.to_string()))?;
    serde_json::from_str(&text).map_err(Into::into)
}

fn build_agent(proxy: Option<ureq::Proxy>) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(15))
        .timeout_write(Duration::from_secs(15))
        // A whole-request timeout also covers a connection taken from the pool: ureq clears
        // the socket read timeout when it pools a stream and does not restore it.
        .timeout(Duration::from_secs(15))
        .max_idle_connections_per_host(8);
    if let Some(proxy) = proxy {
        builder = builder.proxy(proxy);
    }
    builder.build()
}

/// The one shared direct agent, so every module reuses the same connections.
pub fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| build_agent(None))
}

/// The HTTP agent for a request: the direct shared agent, or a shared agent through the
/// configured proxy. A set proxy is always used, with no direct fallback.
pub fn agent_for(config: &Config, proxied: bool) -> Result<ureq::Agent> {
    if !proxied {
        return Ok(agent().clone());
    }
    let Some(url) = config
        .proxy_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
    else {
        return Ok(agent().clone());
    };
    // Proxied agents are cached per proxy URL, least recently used first. A host that
    // rotates proxy sessions must not keep a socket open for every URL it ever used, so the
    // cache is bounded and an evicted agent is dropped (closing its pooled sockets).
    let mut agents = proxied_agents()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(index) = agents.iter().position(|(known, _)| known == url) {
        let (known, agent) = agents.remove(index);
        agents.push((known, agent.clone()));
        return Ok(agent);
    }
    let proxy = ureq::Proxy::new(url)
        .map_err(|error| Error::InvalidInput(format!("The proxy_url is invalid: {error}")))?;
    let agent = build_agent(Some(proxy));
    agents.push((url.to_string(), agent.clone()));
    while agents.len() > PROXY_AGENT_CACHE {
        agents.remove(0);
    }
    Ok(agent)
}

/// How many proxied agents are kept, one per proxy URL in least-recently-used order.
const PROXY_AGENT_CACHE: usize = 8;

fn proxied_agents() -> &'static Mutex<Vec<(String, ureq::Agent)>> {
    static PROXIED: OnceLock<Mutex<Vec<(String, ureq::Agent)>>> = OnceLock::new();
    PROXIED.get_or_init(|| Mutex::new(Vec::new()))
}

fn missing(field: &str) -> Error {
    Error::InvalidResponse(format!("YouTube's answer has no {field}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotating_proxy_urls_keep_a_bounded_agent_cache() {
        let config = |port: u16| Config {
            proxy_url: Some(format!("http://127.0.0.1:{port}")),
            ..Config::default()
        };
        // Twenty distinct proxy URLs: the cache keeps only the most recent few.
        for port in 20_000..20_020 {
            agent_for(&config(port), true).unwrap();
        }
        let agents = proxied_agents().lock().unwrap();
        assert!(
            agents.len() <= PROXY_AGENT_CACHE,
            "the proxy agent cache grew to {} entries",
            agents.len()
        );
        // The most recently used URL is still cached.
        assert!(agents.iter().any(|(url, _)| url == "http://127.0.0.1:20019"));
    }
}
