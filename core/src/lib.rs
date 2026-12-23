//! Portable YouTube TV authentication and InnerTube client.
//!
//! The crate has no platform dependencies. It performs the protocol's HTTP calls, owns the
//! request/response shapes, and runs YouTube's player script in its embedded JavaScript engine
//! to solve `n` and signature challenges. Hosts keep credentials wherever they choose.

pub mod auth;
pub mod cards;
pub mod chapters;
pub mod deadline;
pub mod delivery;
pub mod error;
pub mod ffi;
pub mod hls;
pub mod innertube;
pub mod metadata;
pub mod playback;
pub mod probe;
pub mod resolve;
pub mod script;
pub mod sidx;
pub mod solver;
pub mod urls;

pub use error::{Error, Result};

/// The TV client this crate presents itself as. The older client is the one YouTube still
/// answers with account streams.
pub const CLIENT_NAME: &str = "TVHTML5";
pub const CLIENT_VERSION: &str = "5.20260901";
pub const CLIENT_NUMBER: &str = "7";
pub const CLIENT_SCREEN: &str = "WATCH";
pub const USER_AGENT: &str =
    "Mozilla/5.0 (DirectFB; Linux x86_64) Cobalt/4.13031-qa (unlike Gecko) Starboard/1";

/// The TV app's OAuth client, shipped inside its public page.
pub const OAUTH_CLIENT_ID: &str =
    "861556708454-d6dlm3lh05idd8npek18k6be8ba3oc68.apps.googleusercontent.com";
pub const OAUTH_CLIENT_SECRET: &str = "SboVhoG9s0rNafixCSGGKXAT";
pub const OAUTH_SCOPE: &str =
    "http://gdata.youtube.com https://www.googleapis.com/auth/youtube-paid-content";
pub const DEVICE_MODEL: &str = "ytlr::";

/// A storable credential returned by the device-flow exchange. Supplying it is optional for
/// playback; without one, the core resolves playback anonymously.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Credential {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Unix time after which the access token should be renewed.
    pub expires_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_id: Option<String>,
}

/// Secrets stay out of logs: a credential prints its expiry and which optional fields are
/// present, never the token values.
impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_at", &self.expires_at)
            .field("page_id", &self.page_id)
            .finish()
    }
}
