use std::collections::HashSet;
use std::path::PathBuf;

use cineo_contracts::{
    is_static_path, load_routes, load_tools, ToolContract, COMPOSITE_TOOL_COUNT, ROUTE_TOOL_COUNT,
    TOOL_METHODS,
};

fn contracts() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../rust/contracts")
}

fn tools() -> Vec<ToolContract> {
    load_tools(&contracts().join("tools.json")).unwrap()
}

#[test]
fn generated_contracts_match_the_reference_counts() {
    let routes = load_routes(&contracts().join("routes.json")).unwrap();
    let tools = tools();
    assert_eq!(routes.len(), 252);
    assert_eq!(tools.len(), 208);
    assert_eq!(tools.len(), ROUTE_TOOL_COUNT + COMPOSITE_TOOL_COUNT);
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool.group == "composite")
            .count(),
        COMPOSITE_TOOL_COUNT
    );
    let routes_without_method: HashSet<_> = routes
        .iter()
        .map(|route| (route.method.as_str(), route.path.as_str()))
        .collect();
    assert_eq!(routes_without_method.len(), routes.len());
    let wires: HashSet<_> = tools.iter().map(|tool| tool.wire.as_str()).collect();
    assert_eq!(wires.len(), tools.len());
    assert!(tools.iter().all(|tool| !tool.full_description.is_empty()));
}

#[test]
fn route_tools_dispatch_to_static_unprefixed_paths() {
    let tools = tools();
    let mut targets = HashSet::new();
    let mut route_count = 0;
    for tool in tools.iter().filter(|tool| !tool.composite) {
        let (method, path) = tool
            .route_target()
            .unwrap_or_else(|| panic!("{} has no static route target", tool.wire));
        assert!(TOOL_METHODS.contains(&method), "{}: {method}", tool.wire);
        assert!(path.starts_with('/'), "{}: {path}", tool.wire);
        assert!(
            !path.starts_with("/api/"),
            "{} keeps the /api prefix: {path}",
            tool.wire
        );
        assert!(is_static_path(path), "{}: {path}", tool.wire);
        assert!(!path.contains('{'), "{}: {path}", tool.wire);
        assert!(
            targets.insert((method, path)),
            "{} repeats a route: {method} {path}",
            tool.wire
        );
        route_count += 1;
    }
    assert_eq!(route_count, ROUTE_TOOL_COUNT);
    assert_eq!(targets.len(), route_count);
}

#[test]
fn composites_are_in_process_and_have_no_route() {
    let tools = tools();
    let composites: Vec<_> = tools.iter().filter(|tool| tool.composite).collect();
    assert_eq!(composites.len(), COMPOSITE_TOOL_COUNT);
    for tool in composites {
        assert!(tool.method.is_none(), "{} has a method", tool.wire);
        assert!(tool.path.is_none(), "{} has a path", tool.wire);
        assert!(
            tool.route_target().is_none(),
            "{} dispatches a route",
            tool.wire
        );
        assert!(!tool.core, "composite {} is a core tool", tool.wire);
    }
}

#[test]
fn core_membership_matches_the_generated_catalog() {
    let tools = tools();
    let core: HashSet<_> = tools
        .iter()
        .filter(|tool| tool.core)
        .map(|tool| tool.wire.as_str())
        .collect();
    // local/cineo/catalog.py CORE_TOOLS and CORE_PROFILE_TOOL_COUNT both say 43.
    assert_eq!(core.len(), cineo_contracts::CORE_PROFILE_TOOL_COUNT);
    assert!(tools
        .iter()
        .filter(|tool| tool.core)
        .all(|tool| !tool.composite));
    assert!(tools
        .iter()
        .filter(|tool| tool.core)
        .all(|tool| tool.route_target().is_some()));
}

#[test]
fn generation_catalog_matches_the_python_projection() {
    let catalog = cineo_contracts::generation_catalog();
    assert_eq!(catalog["schema"], "studio.generation-catalog/1");
    let providers = catalog["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["id"], "comfyui-local");
    let targets: Vec<&str> = providers[0]["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|target| target["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        targets,
        [
            "minimax-h3-t2v",
            "minimax-h3-t2v-sampling-v2",
            "minimax-h3-frames-v1",
            "minimax-h3-references-v1",
            "minimax-h3-extend-mctx-v1",
            "minimax-h3-prepend-mctx-v1",
            "minimax-h3-bridge-mctx-v1"
        ]
    );
}

#[test]
fn image_catalog_contracts_match_the_python_projection() {
    let catalog = cineo_contracts::image_builder_catalog();
    assert_eq!(catalog["schema"], "studio.krea2-builder-catalog/1");
    assert!(catalog["options"].is_array());
    let spec = cineo_contracts::krea2_render_spec_v2();
    assert_eq!(spec["schema"], "studio.krea2-render-spec/2");
    assert_eq!(spec["batch"]["max"], 8);
    assert_eq!(spec["size"]["step"], 16);
    assert_eq!(spec["profiles"]["turbo"]["negative_allowed"], false);
    assert_eq!(spec["profiles"]["raw"]["negative_allowed"], true);
    assert!(spec["samplers"].as_array().unwrap().len() > 10);
    assert_eq!(
        spec["files"]["diffusion_model"].as_array().unwrap().len(),
        2
    );
}

#[test]
fn video_steps_match_the_python_projection() {
    let steps = cineo_contracts::video_steps();
    let steps = steps.as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["schema"], "studio.video-step/1");
    assert_eq!(steps[0]["id"], "minimax-h3-frames-v1");
    assert_eq!(steps[0]["frame_grid"]["modulus"], 17);
    assert_eq!(steps[1]["id"], "minimax-h3-references-v1");
    assert_eq!(steps[1]["motion_guide"]["max"], 1);
}

#[test]
fn route_tools_resolve_to_the_generated_route_table() {
    let routes = load_routes(&contracts().join("routes.json")).unwrap();
    let mounted: HashSet<(&str, &str)> = routes
        .iter()
        .map(|route| (route.method.as_str(), route.path.as_str()))
        .collect();
    for tool in tools().iter().filter(|tool| !tool.composite) {
        let (method, path) = tool.route_target().unwrap();
        let prefixed = format!("/api{path}");
        assert!(
            mounted.contains(&(method, prefixed.as_str())),
            "{} does not resolve to {method} /api{path}",
            tool.wire
        );
    }
}
