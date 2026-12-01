use std::path::Path;

use serde_json::json;

fn project(home: &Path, folder: &Path) -> (String, std::path::PathBuf) {
    std::fs::create_dir_all(folder).unwrap();
    let created = cineo_store::project::create_project(home, folder, "Timeline film").unwrap();
    (created.project_id, folder.to_path_buf())
}

fn envelope(project_id: &str, revision: u64, label: &str) -> serde_json::Value {
    json!({
        "schema": "studio.timeline/1",
        "project_id": project_id,
        "revision": revision,
        "updated_at": format!("2026-01-01T00:00:0{revision}Z"),
        "label": label,
        "by": "artist",
        "state": {"active": "tl_1", "timelines": []}
    })
}

#[test]
fn revision_listing_and_reads_match_the_reference() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let (project_id, directory) = project(home.path(), &projects.path().join("Film"));
    let state = directory.join("state");
    std::fs::write(
        state.join("timeline.json"),
        envelope(&project_id, 3, "current").to_string(),
    )
    .unwrap();
    std::fs::write(
        state.join("timeline.json.r1"),
        envelope(&project_id, 1, "first").to_string(),
    )
    .unwrap();
    std::fs::write(
        state.join("timeline.json.r2"),
        envelope(&project_id, 2, "second").to_string(),
    )
    .unwrap();

    let listed = cineo_store::project::timeline_revisions(home.path(), &project_id, None).unwrap();
    assert_eq!(listed["revision"], 3);
    let rows = listed["revisions"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["revision"], 1);
    assert_eq!(rows[0]["label"], "first");
    assert_eq!(rows[1]["revision"], 2);

    let read =
        cineo_store::project::read_timeline_revision(home.path(), &project_id, None, 2).unwrap();
    assert_eq!(read["exists"], true);
    assert_eq!(read["revision"], 2);
    assert_eq!(read["label"], "second");
    assert_eq!(read["state"]["active"], "tl_1");

    let unknown = cineo_store::project::read_timeline_revision(home.path(), &project_id, None, 9)
        .unwrap_err();
    assert_eq!(unknown.code, "revision_unknown");
    assert_eq!(unknown.message, "revision 9 is not kept");
}

#[test]
fn a_revision_file_with_another_number_is_invalid() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let (project_id, directory) = project(home.path(), &projects.path().join("Film"));
    std::fs::write(
        directory.join("state/timeline.json"),
        envelope(&project_id, 2, "current").to_string(),
    )
    .unwrap();
    std::fs::write(
        directory.join("state/timeline.json.r1"),
        envelope(&project_id, 5, "wrong").to_string(),
    )
    .unwrap();
    let error =
        cineo_store::project::timeline_revisions(home.path(), &project_id, None).unwrap_err();
    assert_eq!(error.code, "invalid_timeline");
    assert_eq!(error.message, "timeline.json.r1 holds revision 5");
}
