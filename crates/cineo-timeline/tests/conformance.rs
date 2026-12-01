use std::path::PathBuf;

use cineo_timeline::{apply_ops, changes_of, default_state};
use serde_json::json;

#[test]
fn add_marker_matches_the_python_bytes() {
    let before = default_state();
    let (after, results) = apply_ops(
        &before,
        &[json!({"op": "add_marker", "frame": 48, "name": "Review"})],
        false,
    )
    .unwrap();
    assert_eq!(
        results,
        vec![json!({"op": "add_marker", "created": ["m1"]})]
    );
    let envelope = json!({
        "schema": "studio.timeline/1",
        "project_id": "prj_11111111111111111111111111111111",
        "revision": 1,
        "updated_at": "2026-01-02T00:00:00Z",
        "label": "Add marker",
        "by": "artist",
        "state": after,
        "changes": changes_of(&before, &after),
        "reason": ""
    });
    let expected = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../rust/fixtures/timeline-apply.expected.json"),
    )
    .unwrap();
    assert_eq!(serde_json::to_vec(&envelope).unwrap(), expected);
}
