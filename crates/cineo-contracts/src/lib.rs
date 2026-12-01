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
pub const CORE_PROFILE_TOOL_COUNT: usize = 43;

/// The static generation catalog, generated from
/// `core/dashboard/generation/registry.py` by
/// `scripts/export_generation_catalog.py`.
pub fn generation_catalog() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../rust/contracts/generation-catalog.json"
    ))
    .expect("the generation catalog contract is valid JSON")
}

/// The video-step manifests, generated from
/// `core/dashboard/generation/video_steps.py`.
pub fn video_steps() -> serde_json::Value {
    serde_json::from_str(include_str!("../../../rust/contracts/video-steps.json"))
        .expect("the video steps contract is valid JSON")
}

/// The bundled Krea 2 builder catalog, generated from Python.
pub fn image_builder_catalog() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../rust/contracts/image-builder-catalog.json"
    ))
    .expect("the image builder catalog is valid JSON")
}

/// The Krea 2 render-spec v2 limits and file choices, generated from Python.
pub fn krea2_render_spec_v2() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../rust/contracts/krea2-render-spec-v2.json"
    ))
    .expect("the Krea 2 render-spec contract is valid JSON")
}

/// The model source table, generated from
/// `core/dashboard/workflows/model-sources.json`.
pub fn model_sources() -> serde_json::Value {
    serde_json::from_str(include_str!("../../../rust/contracts/model-sources.json"))
        .expect("the model sources contract is valid JSON")
}

/// The model family catalog, generated from
/// `core/dashboard/generation/model_catalog.v1.json`.
pub fn model_catalog_v1() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../rust/contracts/model-catalog.v1.json"
    ))
    .expect("the model catalog contract is valid JSON")
}

/// The render evidence table, generated from
/// `core/dashboard/generation/model_evidence.v1.json`.
pub fn model_evidence_v1() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../rust/contracts/model-evidence.v1.json"
    ))
    .expect("the model evidence contract is valid JSON")
}

/// The catalog Image workflow targets, generated from the Python model catalog.
pub fn image_workflows() -> serde_json::Value {
    serde_json::from_str(include_str!("../../../rust/contracts/image-workflows.json"))
        .expect("the image workflow contract is valid JSON")
}

/// The per-family image edit capabilities, copied from
/// `core/dashboard/generation/image_edit_capabilities.v1.json`.
pub fn image_edit_capabilities() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../rust/contracts/image-edit-capabilities.json"
    ))
    .expect("the image edit capabilities contract is valid JSON")
}

/// The 208 MCP tool contracts, embedded so the binary needs no checkout.
pub fn tools() -> Vec<ToolContract> {
    serde_json::from_str(include_str!("../../../rust/contracts/tools.json"))
        .expect("the tool contracts are valid JSON")
}

/// HTTP methods a route tool may dispatch with.
pub const TOOL_METHODS: [&str; 3] = ["GET", "POST", "PUT"];

/// A path is static when it is absolute and carries no path parameters.
pub fn is_static_path(path: &str) -> bool {
    path.starts_with('/') && !path.contains('{') && !path.contains('}')
}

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
    pub full_description: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub composite: bool,
    #[serde(default)]
    pub core: bool,
    #[serde(default)]
    pub input_schema: serde_json::Value,
    #[serde(default)]
    pub annotations: serde_json::Value,
}

impl ToolContract {
    /// The `(method, path)` a route tool dispatches to.
    ///
    /// Composites run in process and have no route. A route tool with a
    /// missing, unsupported method or a non-static path returns `None`.
    pub fn route_target(&self) -> Option<(&str, &str)> {
        if self.composite {
            return None;
        }
        let method = self.method.as_deref()?;
        let path = self.path.as_deref()?;
        if !TOOL_METHODS.contains(&method) || !is_static_path(path) {
            return None;
        }
        Some((method, path))
    }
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
