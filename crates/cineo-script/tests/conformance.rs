use std::path::PathBuf;

use cineo_script::{apply_write, parse, write_fountain};
use serde_json::json;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../rust/fixtures")
        .join(name)
}

#[test]
fn whole_script_write_matches_the_python_bytes() {
    let state = json!({
        "title_page": [{"key": "Title", "value": "The Last Ferry"}],
        "scenes": {
            "s-11111111": {
                "text": "INT. FERRY CABIN - NIGHT\n\nOne lamp.",
                "synopsis": "The cabin.",
                "card": null,
                "number": null,
                "numbered": false,
                "omitted": false,
                "revision": 1,
                "by": "artist"
            },
            "s-22222222": {
                "text": "EXT. HARBOUR - DUSK\n\nThe ferry waits.",
                "synopsis": "",
                "card": null,
                "number": null,
                "numbered": false,
                "omitted": false,
                "revision": 1,
                "by": "artist"
            }
        },
        "order": ["s-11111111", "s-22222222"],
        "order_revision": 1,
        "numbers_locked": false
    });
    let fountain = "Title: The Last Ferry\n\n[[s-11111111]]\nINT. FERRY CABIN - NIGHT\n\n= The cabin.\n\nOne lamp.\n\n[[s-22222222]]\nEXT. HARBOUR - DUSK\n\nThe ferry is gone.\n";
    let parsed = parse(fountain);
    let (next, report) = apply_write(&state, 1, 2, "artist", &parsed).unwrap();
    assert_eq!(report["changed"], json!(["s-22222222"]));
    let envelope = json!({
        "schema": "studio.script/1",
        "project_id": "prj_11111111111111111111111111111111",
        "revision": 2,
        "updated_at": "2026-01-02T00:00:00Z",
        "label": "write script",
        "by": "artist",
        "state": next
    });
    let expected = std::fs::read(fixture("script-write.expected.json")).unwrap();
    assert_eq!(serde_json::to_vec(&envelope).unwrap(), expected);
    let expected_fountain =
        std::fs::read_to_string(fixture("script-write.expected.fountain")).unwrap();
    assert_eq!(write_fountain(&envelope["state"], false), expected_fountain);
}

#[test]
fn scene_write_matches_the_python_bytes() {
    let state = json!({
        "title_page": [{"key": "Title", "value": "The Last Ferry"}],
        "scenes": {
            "s-11111111": {
                "text": "INT. FERRY CABIN - NIGHT\n\nOne lamp.",
                "synopsis": "The cabin.",
                "card": null,
                "number": null,
                "numbered": false,
                "omitted": false,
                "revision": 1,
                "by": "artist"
            },
            "s-22222222": {
                "text": "EXT. HARBOUR - DUSK\n\nThe ferry waits.",
                "synopsis": "",
                "card": null,
                "number": null,
                "numbered": false,
                "omitted": false,
                "revision": 1,
                "by": "artist"
            }
        },
        "order": ["s-11111111", "s-22222222"],
        "order_revision": 1,
        "numbers_locked": false
    });
    let (next, result) = cineo_script::apply_operation(
        &state,
        "scene_write",
        &json!({"scene": "s-22222222", "text": "EXT. HARBOUR - DUSK\n\nChanged."}),
        1,
        2,
        "artist",
    )
    .unwrap();
    assert_eq!(result["scene"], "s-22222222");
    let envelope = json!({
        "schema": "studio.script/1",
        "project_id": "prj_11111111111111111111111111111111",
        "revision": 2,
        "updated_at": "2026-01-02T00:00:00Z",
        "label": "write scene",
        "by": "artist",
        "state": next
    });
    let expected = std::fs::read(fixture("script-scene-write.expected.json")).unwrap();
    assert_eq!(serde_json::to_vec(&envelope).unwrap(), expected);
}
