use cineo_script::{apply_write, parse, write_fountain};
use serde_json::json;

fn state() -> serde_json::Value {
    json!({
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
    })
}

#[test]
fn parse_and_write_round_trip_the_editor_shape() {
    let fountain = "Title: The Last Ferry\n\n[[s-11111111]]\nINT. FERRY CABIN - NIGHT\n\n= The cabin.\n\nOne lamp.\n\n[[s-22222222]]\nEXT. HARBOUR - DUSK\n\nThe ferry waits.\n";
    let parsed = parse(fountain);
    assert_eq!(parsed.title_page[0].key, "Title");
    assert_eq!(parsed.items.len(), 2);
    let written = write_fountain(&state(), true);
    assert!(written.contains("[[s-11111111]]"));
    assert!(written.contains("[[s-22222222]]"));
    assert!(written.contains("INT. FERRY CABIN - NIGHT"));
}

#[test]
fn changing_one_scene_keeps_ids_and_the_order_revision() {
    let current = state();
    let fountain = "Title: The Last Ferry\n\n[[s-11111111]]\nINT. FERRY CABIN - NIGHT\n\n= The cabin.\n\nOne lamp.\n\n[[s-22222222]]\nEXT. HARBOUR - DUSK\n\nThe ferry is gone.\n";
    let parsed = parse(fountain);
    let (next, report) = apply_write(&current, 1, 2, "artist", &parsed).unwrap();
    println!("report {}", serde_json::to_string_pretty(&report).unwrap());
    println!(
        "scenes {}",
        serde_json::to_string_pretty(&next["scenes"]).unwrap()
    );
    assert_eq!(report["changed"], json!(["s-22222222"]));
    assert_eq!(next["scenes"]["s-22222222"]["revision"], 2);
    assert_eq!(next["scenes"]["s-22222222"]["by"], "artist");
    assert_eq!(next["order_revision"], 1);
    assert_eq!(next["order"], json!(["s-11111111", "s-22222222"]));
}

#[test]
fn stale_scene_changes_are_refused() {
    let current = state();
    let fountain = "[[s-22222222]]\nEXT. HARBOUR - DUSK\n\nChanged.\n";
    let parsed = parse(fountain);
    let error = apply_write(&current, 0, 1, "artist", &parsed).unwrap_err();
    assert_eq!(error.code, "scene_conflict");
}

#[test]
fn new_scenes_get_a_stable_shape_and_title_page_is_kept() {
    let current = state();
    let fountain = "Title: New Title\n\n[[s-11111111]]\nINT. FERRY CABIN - NIGHT\n\nOne lamp.\n\nINT. NEW ROOM - DAY\n\nA new line.\n";
    let parsed = parse(fountain);
    let (next, report) = apply_write(&current, 1, 2, "artist", &parsed).unwrap();
    assert_eq!(report["structure_changed"], true);
    assert_eq!(next["title_page"][0]["value"], "New Title");
    assert_eq!(next["scenes"].as_object().unwrap().len(), 3);
    assert_eq!(next["order"].as_array().unwrap().len(), 2);
    assert_eq!(report["set_aside"], json!(["s-22222222"]));
}

#[test]
fn shot_notes_stay_out_of_the_text_and_keep_their_ids() {
    let mut current = state();
    current["scenes"]["s-11111111"]["text"] =
        json!("INT. FERRY CABIN - NIGHT\n\nWIDE ON THE PIER\n\nOne lamp.");
    current["scenes"]["s-11111111"]["shots"] = json!(["sh-11111111"]);
    println!(
        "shots {:?} indices {:?}",
        current["scenes"]["s-11111111"]["shots"],
        cineo_script::shot_line_indices(current["scenes"]["s-11111111"]["text"].as_str().unwrap())
    );
    assert!(
        !cineo_script::shot_line_indices(current["scenes"]["s-11111111"]["text"].as_str().unwrap())
            .is_empty(),
        "no shot lines"
    );
    let fountain = write_fountain(&current, true);
    assert!(fountain.contains("[[shot sh-11111111]]"));
    let parsed = parse(&fountain);
    let (next, _report) = apply_write(&current, 1, 2, "artist", &parsed).unwrap();
    assert_eq!(
        next["scenes"]["s-11111111"]["shots"],
        json!(["sh-11111111"])
    );
    assert!(!next["scenes"]["s-11111111"]["text"]
        .as_str()
        .unwrap()
        .contains("[[shot"));
}

#[test]
fn scene_level_operations_update_the_document() {
    let current = state();
    let (next, result) = cineo_script::apply_operation(
        &current,
        "scene_write",
        &json!({"scene": "s-22222222", "text": "EXT. HARBOUR - DUSK\n\nChanged."}),
        1,
        2,
        "artist",
    )
    .unwrap();
    assert_eq!(result["scene"], "s-22222222");
    assert_eq!(
        next["scenes"]["s-22222222"]["text"],
        "EXT. HARBOUR - DUSK\n\nChanged."
    );
    assert_eq!(next["scenes"]["s-22222222"]["shots"], json!([]));

    let (next, result) = cineo_script::apply_operation(
        &next,
        "scene_omit",
        &json!({"scene": "s-22222222", "omitted": true}),
        2,
        3,
        "artist",
    )
    .unwrap();
    assert_eq!(result["scene"], "s-22222222");
    assert_eq!(next["scenes"]["s-22222222"]["omitted"], true);

    let (next, _) = cineo_script::apply_operation(
        &next,
        "move",
        &json!({"items": ["s-22222222"], "at": {"index": 0}}),
        3,
        4,
        "artist",
    )
    .unwrap();
    assert_eq!(next["order"], json!(["s-22222222", "s-11111111"]));

    let (next, _) = cineo_script::apply_operation(
        &next,
        "aside",
        &json!({"scenes": ["s-22222222"], "aside": true}),
        4,
        5,
        "artist",
    )
    .unwrap();
    assert_eq!(next["order"], json!(["s-11111111"]));

    let (next, _) = cineo_script::apply_operation(
        &next,
        "aside",
        &json!({"scenes": ["s-22222222"], "aside": false, "at": {"after": "s-11111111"}}),
        5,
        6,
        "artist",
    )
    .unwrap();
    assert_eq!(next["order"], json!(["s-11111111", "s-22222222"]));

    let (next, result) = cineo_script::apply_operation(
        &next,
        "break_add",
        &json!({"title": "ACT TWO", "at": {"index": 1}}),
        6,
        7,
        "artist",
    )
    .unwrap();
    assert!(result["break"].as_str().unwrap().starts_with("a-"));

    let (next, result) = cineo_script::apply_operation(
        &next,
        "numbers_lock",
        &json!({"locked": true}),
        7,
        8,
        "artist",
    )
    .unwrap();
    assert_eq!(result["locked"], true);
    assert!(next["scenes"]["s-11111111"]["number"].is_string());

    let (next, _) = cineo_script::apply_operation(
        &next,
        "title_page",
        &json!({"entries": [{"key": "Title", "value": "Changed"}]}),
        8,
        9,
        "artist",
    )
    .unwrap();
    assert_eq!(next["title_page"][0]["value"], "Changed");
}

#[test]
fn scene_add_and_delete_manage_the_order() {
    let current = state();
    let (next, result) = cineo_script::apply_operation(
        &current,
        "scene_add",
        &json!({"text": "INT. NEW ROOM - DAY\n\nA new scene.", "synopsis": ""}),
        1,
        2,
        "artist",
    )
    .unwrap();
    let id = result["scene"].as_str().unwrap().to_string();
    assert_eq!(next["order"].as_array().unwrap().len(), 3);
    assert!(next["scenes"].get(&id).is_some());

    let (next, result) = cineo_script::apply_operation(
        &next,
        "scene_delete",
        &json!({"scene": id, "force": false}),
        2,
        3,
        "artist",
    )
    .unwrap();
    assert_eq!(result["deleted"], true);
    assert_eq!(next["order"].as_array().unwrap().len(), 2);
    assert!(next["scenes"].get(&id).is_none());
}

#[test]
fn fdx_and_pdf_exports_are_valid_shapes() {
    let current = state();
    let fdx = cineo_script::write_fdx(&current);
    assert!(fdx.contains("<FinalDraft"));
    assert!(fdx.contains("Scene Heading"));
    let (imported, report) = cineo_script::import_fdx(&fdx, 2, "artist").unwrap();
    assert!(report["scenes"].as_u64().unwrap() >= 1);
    assert_eq!(imported["order"].as_array().unwrap().len(), 2);
    let pdf = cineo_script::write_pdf(&current);
    assert!(pdf.starts_with(b"%PDF-1.4"));
    assert!(pdf.ends_with(b"%%EOF\n"));
}
