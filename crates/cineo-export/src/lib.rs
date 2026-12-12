//! Timeline export: render plan, source resolver, film render, EDL/FCPXML/FCP7/
//! OTIO packages and file QC. Ported from `core/dashboard/timeline_export`.

#![allow(clippy::result_large_err)]

pub mod edl;
pub mod fcp7;
pub mod fcpxml;
pub mod film;
mod frame_chain;
pub mod mix;
pub mod model;
pub mod nest;
pub mod otio;
pub mod package;
pub mod qc;
pub mod resolver;
pub mod timebase;

use serde_json::{json, Value};

/// A refusal or failure of the export pipeline.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ExportError {
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
}

impl ExportError {
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
            details: None,
        }
    }

    pub fn with_details(code: &str, message: &str, details: Value) -> Self {
        Self {
            code: code.to_string(),
            message: message.to_string(),
            details: Some(details),
        }
    }

    pub fn as_dict(&self) -> Value {
        let mut value = json!({"code": self.code, "message": self.message});
        if let Some(details) = &self.details {
            value["details"] = details.clone();
        }
        value
    }
}

pub type ExportResult<T> = Result<T, ExportError>;
