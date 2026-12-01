//! Shared Cineo types and process-wide constants.

use chrono::{SecondsFormat, Utc};

pub const UPSTREAM_VERSION: &str = "1.2.2";
pub const UPSTREAM_COMMIT: &str = "0b72b1f";

/// The one JSON error envelope the host routes answer with.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ErrorDetail {
    pub code: String,
    pub message: String,
}

impl ErrorBody {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            error: ErrorDetail {
                code: code.into(),
                message: message.into(),
            },
        }
    }
}

pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
