//! Unified error type for SpotiRust core and downstream crates.

use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Network(String),
    HttpStatus { status: u16, body: String },
    RateLimited { retry_after_secs: u64 },
    QuotaExhausted,
    SignInExpired,
    Auth(String),
    Decode(String),
    Io(String),
    Audio(String),
    InvalidInput(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Network(msg) => write!(f, "Network error: {}", msg),
            Error::HttpStatus { status, body } => {
                if body.is_empty() {
                    write!(f, "HTTP status {}", status)
                } else {
                    write!(f, "HTTP status {}: {}", status, body)
                }
            }
            Error::RateLimited { retry_after_secs } => {
                write!(f, "Rate limited; retry after {}s", retry_after_secs)
            }
            Error::QuotaExhausted => write!(f, "API quota exhausted"),
            Error::SignInExpired => write!(f, "Sign-in session expired"),
            Error::Auth(msg) => write!(f, "Authentication error: {}", msg),
            Error::Decode(msg) => write!(f, "Decode error: {}", msg),
            Error::Io(msg) => write!(f, "I/O error: {}", msg),
            Error::Audio(msg) => write!(f, "Audio error: {}", msg),
            Error::InvalidInput(msg) => write!(f, "Invalid input: {}", msg),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Error::Io(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_display_and_io_from() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "missing file");
        let err: Error = io_err.into();
        match &err {
            Error::Io(s) => assert!(s.contains("missing file")),
            _ => panic!("expected Error::Io"),
        }
        assert!(err.to_string().contains("I/O error"));
        assert_eq!(
            Error::RateLimited { retry_after_secs: 30 }.to_string(),
            "Rate limited; retry after 30s"
        );
        assert_eq!(Error::SignInExpired.to_string(), "Sign-in session expired");
        assert_eq!(Error::QuotaExhausted.to_string(), "API quota exhausted");
    }
}
