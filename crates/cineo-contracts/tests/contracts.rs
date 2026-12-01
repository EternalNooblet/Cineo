use std::collections::HashSet;
use std::path::PathBuf;

use cineo_contracts::{load_routes, load_tools};

fn contracts() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../rust/contracts")
}

#[test]
fn generated_contracts_match_the_reference_counts() {
    let routes = load_routes(&contracts().join("routes.json")).unwrap();
    let tools = load_tools(&contracts().join("tools.json")).unwrap();
    assert_eq!(routes.len(), 252);
    assert_eq!(tools.len(), 208);
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool.group == "composite")
            .count(),
        7
    );
    let routes_without_method: HashSet<_> = routes
        .iter()
        .map(|route| (route.method.as_str(), route.path.as_str()))
        .collect();
    assert_eq!(routes_without_method.len(), routes.len());
    let wires: HashSet<_> = tools.iter().map(|tool| tool.wire.as_str()).collect();
    assert_eq!(wires.len(), tools.len());
}
