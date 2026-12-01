//! `/projects/state` extras: approved roots are the manifest's, plus an
//! existing output folder.  The project's media/ folder is a readable area,
//! not an artist-approved root, so it must not appear in that list.

use serde_json::json;

#[test]
fn state_extras_do_not_list_media_as_an_approved_root() {
    let home = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let directory = projects.path().join("Conformance film");
    std::fs::create_dir_all(&directory).unwrap();
    let created =
        cineo_store::project::create_project(home.path(), &directory, "Conformance film").unwrap();

    std::fs::create_dir_all(directory.join("media")).unwrap();
    let extras =
        cineo_store::project::project_state_extras(&directory, &created.project_id).unwrap();
    assert_eq!(extras["approved_roots"], json!([]));

    std::fs::create_dir_all(directory.join("output")).unwrap();
    let extras =
        cineo_store::project::project_state_extras(&directory, &created.project_id).unwrap();
    assert_eq!(
        extras["approved_roots"],
        json!([directory.join("output").to_string_lossy()])
    );
}
