//! Nested-cut verb-layer conformance: the Python reference (`ops.apply_ops` +
//! `nest.media_info`) is the ground truth. `rust/fixtures/verb-cases.json` stages,
//! for each case, a schema-valid base state, the ops (or the media ref/outer), and
//! the reference's outcome. This test re-runs the Rust port and requires the state,
//! results and refusals (code + message + op_index) to agree.
//!
//! The timelines are kept clean (no attach/markers/transitions/sound), so the
//! reference's `_post_pass` ripple is a no-op and the Rust port — which defers
//! `_post_pass` and self-checks nest invariants — must agree byte-for-byte.

use std::path::PathBuf;

use cineo_timeline::{apply_ops, nest_media_info};
use serde_json::Value;

fn error_of(value: &Value) -> Option<&Value> {
    value.get("error")
}

#[test]
fn nested_cut_verbs_match_the_python_reference() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../rust/fixtures/verb-cases.json");
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let cases: Vec<Value> = serde_json::from_str(&raw).expect("fixture parses");
    assert_eq!(cases.len(), 105, "fixture has 105 cases");

    for case in &cases {
        let name = case["name"].as_str().unwrap_or("?");
        let kind = case["kind"].as_str().unwrap_or("?");
        let base = &case["base"];
        let expected = &case["result"];

        if kind == "apply_ops" {
            let ops = case["ops"].as_array().cloned().unwrap_or_default();
            match error_of(expected) {
                Some(expected_error) => {
                    let error = apply_ops(base, &ops, false)
                        .err()
                        .unwrap_or_else(|| panic!("{name}: expected a refusal"));
                    assert_eq!(error.code, expected_error["code"].as_str().unwrap(), "{name}: code");
                    assert_eq!(error.message, expected_error["message"].as_str().unwrap(), "{name}: message");
                    if let Some(op_index) = expected_error.get("op_index") {
                        assert_eq!(
                            error.op_index,
                            Some(op_index.as_u64().unwrap() as usize),
                            "{name}: op_index"
                        );
                    }
                }
                None => {
                    let (state, results) = apply_ops(base, &ops, false)
                        .unwrap_or_else(|error| panic!("{name}: expected ok, got {}: {}", error.code, error.message));
                    assert_eq!(&state, &expected["ok"]["state"], "{name}: state");
                    assert_eq!(
                        &results,
                        expected["ok"]["results"].as_array().unwrap(),
                        "{name}: results"
                    );
                }
            }
        } else if kind == "media_info" {
            let media_ref = case.get("media_ref").cloned().unwrap_or(Value::Null);
            let outer = case["outer_id"].as_str().and_then(|id| {
                base["timelines"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|timeline| timeline.get("id").and_then(Value::as_str) == Some(id))
            });
            match error_of(expected) {
                Some(expected_error) => {
                    let error = nest_media_info(base, &media_ref, outer)
                        .err()
                        .unwrap_or_else(|| panic!("{name}: expected a refusal"));
                    assert_eq!(error.code, expected_error["code"].as_str().unwrap(), "{name}: code");
                    assert_eq!(error.message, expected_error["message"].as_str().unwrap(), "{name}: message");
                }
                None => {
                    let (info, source_rate) = nest_media_info(base, &media_ref, outer)
                        .unwrap_or_else(|error| panic!("{name}: expected ok, got {}: {}", error.code, error.message));
                    assert_eq!(&info, &expected["ok"]["media_info"], "{name}: media_info");
                    assert_eq!(&source_rate, &expected["ok"]["source_rate"], "{name}: source_rate");
                }
            }
        } else {
            panic!("{name}: unknown kind {kind}");
        }
    }
}