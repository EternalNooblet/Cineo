//! `create_project` with `copy_state`: the copied state keeps its content,
//! the new project owns its approved folders, and the whole copy is validated
//! as the v2.0 renderer state — a copy that does not validate is refused.

use serde_json::{json, Value};

fn full_state(roots: &[&str]) -> Value {
    json!({
        "mode": "text_to_video",
        "aspectRatio": "", "durationText": "", "audio": true, "grounding": true,
        "outputFolder": "", "filename": "", "prompt": "copied prompt", "seed": "", "version": "",
        "image": "", "video": "", "parent": null, "approvedRoots": roots,
        "mediaAudit": [], "musicTrack": "", "musicSelection": null,
        "keyframes": [],
        "jobs": [], "pending": [], "outgoing": null, "lastSubmitAt": 0, "sequence": 1,
        "selectedProviderId": "comfyui-local", "selectedTargetId": "minimax-h3-t2v",
        "heldQueue": [], "queueSchemaVersion": 2, "drafts": {},
        "h3Prompt": "", "h3Duration": 5, "h3Seed": "", "h3Aspect": "", "h3Megapixels": ""
    })
}

#[test]
fn copy_state_keeps_content_and_the_new_project_owns_its_roots() {
    let home = tempfile::tempdir().unwrap();
    let films = tempfile::tempdir().unwrap();
    let target = films.path().join("Copied film");
    std::fs::create_dir_all(&target).unwrap();
    let old_root = tempfile::tempdir().unwrap();
    let new_root = tempfile::tempdir().unwrap();

    // The copy names another folder; the new project's roots win.
    let copy_state = full_state(&[&old_root.path().to_string_lossy()]);
    let created = cineo_store::project::create_project_with_copy(
        home.path(),
        &target,
        "Copied film",
        &[new_root.path().to_string_lossy().to_string()],
        Some(&copy_state),
    )
    .unwrap();

    let stored: Value = serde_json::from_slice(
        &std::fs::read(target.join("state/shoot.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(stored["state"]["prompt"], "copied prompt");
    let new_root = std::fs::canonicalize(new_root.path()).unwrap();
    assert_eq!(
        stored["state"]["approvedRoots"],
        json!([new_root.to_string_lossy()])
    );
    assert_eq!(created.state["prompt"], "copied prompt");
}

#[test]
fn copy_state_that_is_not_a_full_state_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let films = tempfile::tempdir().unwrap();
    let target = films.path().join("Bad copy");
    std::fs::create_dir_all(&target).unwrap();
    let error = cineo_store::project::create_project_with_copy(
        home.path(),
        &target,
        "Bad copy",
        &[],
        Some(&json!({"mode": "text_to_video", "prompt": "partial"})),
    )
    .unwrap_err();
    assert_eq!(error.code, "invalid_project");
    assert!(!target.join("state/shoot.json").exists());
}

#[test]
fn copy_state_resets_the_queues_and_the_submit_marker() {
    let home = tempfile::tempdir().unwrap();
    let films = tempfile::tempdir().unwrap();
    let target = films.path().join("Reset film");
    std::fs::create_dir_all(&target).unwrap();
    let mut copy_state = full_state(&[]);
    let identity = json!({"providerId": "comfyui-local", "targetId": "minimax-h3-t2v"});
    copy_state["jobs"] = json!([identity.clone()]);
    copy_state["pending"] = json!([identity.clone()]);
    copy_state["heldQueue"] = json!([identity]);
    copy_state["outgoing"] = identity;
    copy_state["lastSubmitAt"] = json!(12345);

    cineo_store::project::create_project_with_copy(
        home.path(),
        &target,
        "Reset film",
        &[],
        Some(&copy_state),
    )
    .unwrap();

    let stored: Value = serde_json::from_slice(
        &std::fs::read(target.join("state/shoot.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(stored["state"]["jobs"], json!([]));
    assert_eq!(stored["state"]["pending"], json!([]));
    assert_eq!(stored["state"]["heldQueue"], json!([]));
    assert!(stored["state"]["outgoing"].is_null());
    assert_eq!(stored["state"]["lastSubmitAt"], 0);
}
