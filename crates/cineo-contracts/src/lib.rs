//! Generated compatibility contracts.
//!
//! Phase 0 turns the Python route, tool and workflow tables into JSON under
//! `rust/contracts`. The shell can run before those files exist, so the counts
//! below are the checked-in baseline from Cineo 0.6.0.

use std::path::Path;

use serde::{Deserialize, Serialize};

pub const CORE_ROUTE_COUNT: usize = 227;
pub const HOST_ROUTE_COUNT: usize = 27;
pub const ROUTE_TOOL_COUNT: usize = 201;
pub const COMPOSITE_TOOL_COUNT: usize = 7;
pub const MCP_TOOL_COUNT: usize = ROUTE_TOOL_COUNT + COMPOSITE_TOOL_COUNT;
pub const WORKFLOW_COUNT: usize = 35;
pub const CORE_PROFILE_TOOL_COUNT: usize = 45;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteContract {
    pub name: String,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub area: String,
    #[serde(default = "python_status")]
    pub status: String,
}

fn python_status() -> String {
    "python".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolContract {
    pub wire: String,
    pub upstream: String,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub input_schema: serde_json::Value,
    #[serde(default)]
    pub annotations: serde_json::Value,
}

#[derive(Debug, thiserror::Error)]
pub enum ContractError {
    #[error("contract file {path} could not be read: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("contract file {path} is not valid JSON: {source}")]
    Json {
        path: String,
        #[source]
        source: serde_json::Error,
    },
}

fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, ContractError> {
    let text = std::fs::read_to_string(path).map_err(|source| ContractError::Read {
        path: path.display().to_string(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|source| ContractError::Json {
        path: path.display().to_string(),
        source,
    })
}

pub fn load_routes(path: &Path) -> Result<Vec<RouteContract>, ContractError> {
    read(path)
}

pub fn load_tools(path: &Path) -> Result<Vec<ToolContract>, ContractError> {
    read(path)
}
