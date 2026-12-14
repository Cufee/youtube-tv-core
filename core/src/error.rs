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
        }
    }
}

impl std::error::Error for Error {}

impl From<ureq::Error> for Error {
    fn from(error: ureq::Error) -> Self {
        match error {
            ureq::Error::Status(status, response) => {
                let message = response.into_string().unwrap_or_default();
                Self::Api {
                    status: Some(status),
                    message,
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

pub type Result<T> = std::result::Result<T, Error>;
