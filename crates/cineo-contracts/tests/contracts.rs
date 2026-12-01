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
    // local/cineo/catalog.py CORE_TOOLS has 43 entries. CORE_PROFILE_TOOL_COUNT
    // still says 45; that unrelated constant is left untouched by this change.
    assert_eq!(core.len(), 43);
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
