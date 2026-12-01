use std::path::Path;

use serde_json::json;

fn write_source(root: &Path, clips: &[&str]) {
    std::fs::create_dir_all(root.join("clips")).unwrap();
    std::fs::create_dir_all(root.join("sound")).unwrap();
    std::fs::create_dir_all(root.join("pictures")).unwrap();
    for clip in clips {
        std::fs::write(root.join(clip), b"not really a video").unwrap();
    }
    std::fs::write(root.join("sound/pad.mp3"), b"not really a song").unwrap();
    std::fs::write(root.join("pictures/shot.jpg"), b"not really a picture").unwrap();
    std::fs::write(
        root.join("script.fountain"),
        "EXT. HARBOUR - DAY\n\nWIDE ON THE PIER\n\nInes waits.\n",
    )
    .unwrap();
    let shots: Vec<serde_json::Value> = clips
        .iter()
        .map(|clip| {
            json!({
                "clip": clip,
                "picture": "pictures/shot.jpg",
                "label": "Harbour",
                "duration_frames": 96
            })
        })
        .collect();
    std::fs::write(
        root.join("sample.json"),
        serde_json::to_vec(&json!({
            "schema": "film-suite.sample-project/1",
            "name": "Sample film",
            "rate": {"num": 24, "den": 1},
            "format": {"width": 1280, "height": 720},
            "script": "script.fountain",
            "shots": shots,
            "music": "sound/pad.mp3"
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn a_failed_sample_build_removes_the_folder_and_recent_entry() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    write_source(source.path(), &["clips/shot-01.mp4"]);
    std::fs::remove_file(source.path().join("clips/shot-01.mp4")).unwrap();

    let error = cineo_store::project::open_sample(
        home.path(),
        source.path(),
        Some(parent.path().to_str().unwrap()),
    )
    .unwrap_err();
    assert_eq!(error.code, "sample_folder_unavailable");
    assert!(!parent.path().join("Sample film").exists());
    let registry = home
        .path()
        .join("plugin-data/film-suite/recent-projects.json");
    if registry.is_file() {
        let entries: serde_json::Value =
            serde_json::from_slice(&std::fs::read(registry).unwrap()).unwrap();
        assert_eq!(entries, json!([]));
    }
}

#[test]
fn a_missing_manifest_leaves_no_folder() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let error = cineo_store::project::open_sample(
        home.path(),
        source.path(),
        Some(parent.path().to_str().unwrap()),
    )
    .unwrap_err();
    assert_eq!(error.code, "sample_unavailable");
    assert!(!parent.path().join("Sample film").exists());
}

#[test]
fn a_sample_build_reads_back_through_the_store() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    write_source(source.path(), &["clips/shot-01.mp4", "clips/shot-02.mp4"]);

    let value = cineo_store::project::open_sample(
        home.path(),
        source.path(),
        Some(parent.path().to_str().unwrap()),
    )
    .unwrap();
    let project_id = value["project"]["project_id"].as_str().unwrap();
    assert_eq!(value["sample"]["clips"], 2);
    assert_eq!(value["sample"]["timeline_revision"], 2);
    let target = parent.path().join("Sample film");
    let project = cineo_store::project::read_project(&target, Some(project_id)).unwrap();
    assert_eq!(project.name, "Sample film");
    assert_eq!(
        project.state["musicTrack"],
        target.join("sound/pad.mp3").to_string_lossy().to_string()
    );
    let timeline: serde_json::Value =
        serde_json::from_slice(&std::fs::read(target.join("state/timeline.json")).unwrap())
            .unwrap();
    assert_eq!(timeline["revision"], 2);
    assert_eq!(
        timeline["state"]["timelines"][0]["tracks"][0]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        timeline["state"]["timelines"][0]["tracks"][3]["items"][0]["id"],
        "a1"
    );
}
