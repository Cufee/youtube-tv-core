use std::fmt;

/// A failure of one of the crate's calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The request could not reach YouTube.
    Transport(String),
    /// YouTube answered with something that could not be read.
    InvalidResponse(String),
    /// YouTube refused the request.
    Api {
        status: Option<u16>,
        message: String,
    },
    /// The values given to the crate did not describe what was asked for.
    InvalidInput(String),
    /// The operation needs an account credential, or YouTube rejected the supplied one.
    AuthenticationRequired { status: Option<u16> },
    /// The core failed internally; the host can keep running.
    Internal(String),
    /// A sign-in step has a stable state the host polls on: `authorization_pending`,
    /// `slow_down`, `expired_token` or `access_denied`.
    SignIn { code: &'static str, message: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(message) => write!(f, "could not reach YouTube: {message}"),
            Self::InvalidResponse(message) => {
                write!(f, "YouTube sent an unreadable answer: {message}")
            }
            Self::Api {
                status: Some(status),
                message,
            } => {
                write!(f, "YouTube refused the request (HTTP {status}): {message}")
            }
            Self::Api {
                status: None,
                message,
            } => write!(f, "YouTube refused the request: {message}"),
            Self::InvalidInput(message) => write!(f, "invalid input: {message}"),
            Self::AuthenticationRequired { .. } => {
                write!(f, "this operation requires an account credential")
            }
            Self::Internal(message) => write!(f, "the core failed internally: {message}"),
            Self::SignIn { code, message } => write!(f, "sign-in state {code}: {message}"),
        }
    }
}

impl Error {
    /// The stable code the C envelope reports for this error.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Transport(_) => "network",
            Self::InvalidResponse(_) => "invalid_response",
            Self::Api { .. } => "request_failed",
            Self::InvalidInput(_) => "invalid_input",
            Self::AuthenticationRequired { .. } => "auth_required",
            Self::Internal(_) => "internal",
            Self::SignIn { code, .. } => code,
        }
    }
}

impl std::error::Error for Error {}

impl From<ureq::Error> for Error {
    fn from(error: ureq::Error) -> Self {
        match error {
            ureq::Error::Status(status, response) => {
                let message = truncate(response.into_string().unwrap_or_default());
                Self::Api {
                    status: Some(status),
                    message,
                }
            }
            // A proxy that refuses the credentials answers the CONNECT with 407; keep the
            // status so a host can tell an auth failure from an unreachable proxy.
            ureq::Error::Transport(transport)
                if transport.kind() == ureq::ErrorKind::ProxyUnauthorized =>
            {
                Self::Api {
                    status: Some(407),
                    message: format!("the proxy refused the credentials (HTTP 407): {transport}"),
                }
            }
            // Any other CONNECT refusal (403, 429, 502, ...) keeps the status the proxy
            // answered with, so a host can tell a rate limit from an unreachable proxy.
            ureq::Error::Transport(transport)
                if transport.kind() == ureq::ErrorKind::ProxyConnect =>
            {
                let status = transport
                    .message()
                    .and_then(|message| message.strip_prefix("CONNECT answered HTTP "))
                    .and_then(|code| code.parse::<u16>().ok());
                match status {
                    Some(status) => Self::Api {
                        status: Some(status),
                        message: format!("the proxy answered the CONNECT with HTTP {status}"),
                    },
                    None => Self::Transport(transport.to_string()),
                }
            }
            other => Self::Transport(other.to_string()),
        }
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::InvalidResponse(error.to_string())
    }
}

/// A diagnostic message from an upstream body is kept to one short line so an HTML error page
/// does not travel through the C boundary in full.
pub(crate) fn truncate(message: String) -> String {
    const LIMIT: usize = 300;
    if message.chars().count() <= LIMIT {
        return message;
    }
    let mut short = message.chars().take(LIMIT).collect::<String>();
    short.push('…');
    short
}

pub type Result<T> = std::result::Result<T, Error>;
