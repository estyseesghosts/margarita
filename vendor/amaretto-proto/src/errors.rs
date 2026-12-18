//! Error codes (task I-11).
//!
//! These are the only codes allowed in `error.code`. Adding a code
//! means editing `docs/00-INIT.md` task I-11 first.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// A machine-readable error code, serialised as its snake_case string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Unparseable frame (the connection is closed).
    BadFrame,
    /// A well-formed frame with missing or invalid fields.
    BadRequest,
    /// Unknown request type.
    UnknownType,
    /// `hello` version mismatch.
    ProtocolMismatch,
    /// Session, file, prompt or blob does not exist.
    NotFound,
    /// The operation is not allowed in the current state.
    Busy,
    /// Fs write outside allowed roots.
    OutsideRoots,
    /// Fs write with a stale `expected_mtime_ms`.
    Conflict,
    /// The fs path is a directory.
    IsDirectory,
    /// The file is not UTF-8 text.
    Binary,
    /// Over a size cap.
    TooLarge,
    /// Other OS error (the message includes the OS error text).
    Io,
    /// HTTP or process timeout.
    Timeout,
    /// Cancelled by request or interrupt.
    Cancelled,
    /// `http.stream` names an unknown provider.
    ProviderNotFound,
    /// The provider's key could not be loaded.
    AuthMissing,
    /// The core tried to set an auth header.
    ForbiddenHeader,
    /// A fetch target is private, loopback or link-local, or is
    /// not http/https.
    ForbiddenDestination,
    /// Transport-level HTTP failure (DNS, TLS, connection reset).
    Http,
    /// The core failed to start, or crashed while handling a request.
    CoreUnavailable,
    /// The feature is disabled or its tool is missing (git, worktrees).
    Unavailable,
    /// A bug. Always log it with a backtrace.
    Internal,
    /// The daemon needs the user's approval before proceeding
    /// (the single-writer-outside-git spawn rule); the core asks
    /// and retries with the approval recorded in the request.
    ApprovalRequired,
}

/// Every error code, in catalogue order.
pub const ALL_ERROR_CODES: &[ErrorCode] = &[
    ErrorCode::BadFrame,
    ErrorCode::BadRequest,
    ErrorCode::UnknownType,
    ErrorCode::ProtocolMismatch,
    ErrorCode::NotFound,
    ErrorCode::Busy,
    ErrorCode::OutsideRoots,
    ErrorCode::Conflict,
    ErrorCode::IsDirectory,
    ErrorCode::Binary,
    ErrorCode::TooLarge,
    ErrorCode::Io,
    ErrorCode::Timeout,
    ErrorCode::Cancelled,
    ErrorCode::ProviderNotFound,
    ErrorCode::AuthMissing,
    ErrorCode::ForbiddenHeader,
    ErrorCode::ForbiddenDestination,
    ErrorCode::Http,
    ErrorCode::CoreUnavailable,
    ErrorCode::Unavailable,
    ErrorCode::Internal,
    ErrorCode::ApprovalRequired,
];

impl ErrorCode {
    /// Returns the wire string for this code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BadFrame => "bad_frame",
            Self::BadRequest => "bad_request",
            Self::UnknownType => "unknown_type",
            Self::ProtocolMismatch => "protocol_mismatch",
            Self::NotFound => "not_found",
            Self::Busy => "busy",
            Self::OutsideRoots => "outside_roots",
            Self::Conflict => "conflict",
            Self::IsDirectory => "is_directory",
            Self::Binary => "binary",
            Self::TooLarge => "too_large",
            Self::Io => "io",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::ProviderNotFound => "provider_not_found",
            Self::AuthMissing => "auth_missing",
            Self::ForbiddenHeader => "forbidden_header",
            Self::ForbiddenDestination => "forbidden_destination",
            Self::Http => "http",
            Self::CoreUnavailable => "core_unavailable",
            Self::Unavailable => "unavailable",
            Self::Internal => "internal",
            Self::ApprovalRequired => "approval_required",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An unknown error code string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownErrorCode(pub String);

impl fmt::Display for UnknownErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown error code {:?}", self.0)
    }
}

impl std::error::Error for UnknownErrorCode {}

impl FromStr for ErrorCode {
    type Err = UnknownErrorCode;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        ALL_ERROR_CODES
            .iter()
            .copied()
            .find(|code| code.as_str() == text)
            .ok_or_else(|| UnknownErrorCode(text.to_owned()))
    }
}

/// The `{"code": "...", "message": "..."}` error object in replies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// Machine-readable error code.
    pub code: ErrorCode,
    /// Human-readable detail. Never contains secrets.
    pub message: String,
}

impl ErrorBody {
    /// Creates an error body.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_round_trips_through_its_wire_string() {
        assert_eq!(ALL_ERROR_CODES.len(), 23);
        for code in ALL_ERROR_CODES {
            let text = serde_json::to_string(code).expect("serialise");
            assert_eq!(text, format!("\"{}\"", code.as_str()));
            let back: ErrorCode = serde_json::from_str(&text).expect("deserialise");
            assert_eq!(back, *code);
            assert_eq!(code.as_str().parse::<ErrorCode>().expect("parse"), *code);
        }
    }

    #[test]
    fn unknown_codes_are_rejected() {
        assert!("nope".parse::<ErrorCode>().is_err());
        assert!(serde_json::from_str::<ErrorCode>("\"nope\"").is_err());
    }

    #[test]
    fn error_body_shape_matches_the_catalogue() {
        let body = ErrorBody::new(ErrorCode::NotFound, "session 01J... does not exist");
        let value = serde_json::to_value(&body).expect("serialise");
        assert_eq!(
            value,
            serde_json::json!({
                "code": "not_found",
                "message": "session 01J... does not exist",
            })
        );
    }
}
