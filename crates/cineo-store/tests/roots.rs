use std::fs;
use std::path::{Path, PathBuf};

use cineo_store::roots::{resolve_roots, Caller, RootsError};
use serde_json::json;

fn canon(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string()
}

fn project(dir: &Path, id: &str, roots: &[&Path]) {
    fs::create_dir_all(dir).unwrap();
    let roots: Vec<String> = roots
        .iter()
        .map(|root| root.to_string_lossy().to_string())
        .collect();
    fs::write(
        dir.join("project.json"),
        serde_json::to_vec(&json!({
            "schema": "hermes-film-project/v1",
            "project_id": id,
            "approved_roots": roots
        }))
        .unwrap(),
    )
    .unwrap();
}

fn loose(home: &Path, roots: &[&Path], plugin: &str) {
    let folder = home.join("hermes").join(plugin);
    fs::create_dir_all(&folder).unwrap();
    let roots: Vec<String> = roots
        .iter()
        .map(|root| root.to_string_lossy().to_string())
        .collect();
    fs::write(
        folder.join("loose-work-folders.json"),
        serde_json::to_vec(&json!({
            "schema": "studio.loose-folders/1",
            "revision": 1,
            "approved_roots": roots
        }))
        .unwrap(),
    )
    .unwrap();
}

fn grants(home: &Path, revoked: &[&Path], plugin: &str) {
    let folder = home.join("hermes").join(plugin);
    fs::create_dir_all(&folder).unwrap();
    let revoked: Vec<String> = revoked
        .iter()
        .map(|root| root.to_string_lossy().to_string())
        .collect();
    fs::write(
        folder.join("folder-grants.json"),
        serde_json::to_vec(&json!({
            "schema": "studio.folder-grants/1",
            "granted": [],
            "revoked": revoked
        }))
        .unwrap(),
    )
    .unwrap();
}

fn returned(result: Result<Vec<String>, RootsError>) -> Vec<String> {
    result
        .unwrap()
        .into_iter()
        .map(|root| {
            let path = PathBuf::from(&root);
            fs::canonicalize(&path)
                .unwrap_or(path)
                .to_string_lossy()
                .to_string()
        })
        .collect()
}

#[test]
fn project_roots_add_existing_output_and_media_and_keep_offline_roots() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let directory = parent.path().join("film");
    let clips = directory.join("clips");
    let outside = parent.path().join("outside");
    let offline = parent.path().join("offline");
    fs::create_dir_all(&clips).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(directory.join("output")).unwrap();
    fs::create_dir_all(directory.join("media")).unwrap();
    project(
        &directory,
        "prj_test",
        &[clips.as_path(), outside.as_path(), offline.as_path()],
    );

    let roots = returned(resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[],
        &[],
        true,
        Caller::Artist,
    ));
    assert_eq!(
        roots,
        vec![
            canon(&clips),
            canon(&outside),
            format!("{}/offline", canon(parent.path())),
            canon(&directory.join("output")),
            canon(&directory.join("media")),
        ]
    );

    let narrowed = returned(resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[clips.to_string_lossy().to_string()],
        &[],
        true,
        Caller::Artist,
    ));
    assert_eq!(
        narrowed,
        vec![
            canon(&clips),
            canon(&directory.join("output")),
            canon(&directory.join("media")),
        ]
    );
}

#[test]
fn loose_work_list_is_the_server_list_without_a_project() {
    let home = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    loose(home.path(), &[first.path(), second.path()], "film-suite");

    let whole = returned(resolve_roots(
        home.path(),
        None,
        &[],
        &[],
        true,
        Caller::Artist,
    ));
    assert_eq!(whole, vec![canon(first.path()), canon(second.path())]);

    let narrowed = returned(resolve_roots(
        home.path(),
        None,
        &[first.path().to_string_lossy().to_string()],
        &[],
        false,
        Caller::Artist,
    ));
    assert_eq!(narrowed, vec![canon(first.path())]);
}

#[test]
fn artist_drops_unapproved_roots_and_hermes_refuses_them() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let directory = parent.path().join("project");
    let approved = parent.path().join("approved");
    let other = parent.path().join("other");
    fs::create_dir_all(&approved).unwrap();
    fs::create_dir_all(&other).unwrap();
    project(&directory, "prj_test", &[approved.as_path()]);
    let requested = vec![
        approved.to_string_lossy().to_string(),
        other.to_string_lossy().to_string(),
    ];

    let kept = returned(resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &requested,
        &[],
        false,
        Caller::Artist,
    ));
    assert_eq!(kept, vec![canon(&approved)]);

    let error = resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &requested,
        &[],
        false,
        Caller::Hermes,
    )
    .unwrap_err();
    assert_eq!(error.code(), "folder_not_approved");
    assert_eq!(error.folder(), Some(other.to_string_lossy().as_ref()));
}

#[test]
fn a_path_outside_the_approved_roots_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let directory = parent.path().join("project");
    let approved = parent.path().join("approved");
    let outside = parent.path().join("outside");
    fs::create_dir_all(&approved).unwrap();
    fs::create_dir_all(&outside).unwrap();
    project(&directory, "prj_test", &[approved.as_path()]);
    let requested = vec![approved.to_string_lossy().to_string()];
    let inside = approved.join("clip.mp4");
    let refused = outside.join("clip.mp4");

    let ok = returned(resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &requested,
        &[inside.to_string_lossy().to_string()],
        true,
        Caller::Artist,
    ));
    assert_eq!(ok, vec![canon(&approved)]);

    let error = resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &requested,
        &[refused.to_string_lossy().to_string()],
        true,
        Caller::Artist,
    )
    .unwrap_err();
    assert_eq!(error.code(), "folder_not_approved");
    assert_eq!(error.folder(), Some(outside.to_string_lossy().as_ref()));
}

#[test]
fn a_sibling_with_the_same_prefix_is_not_inside_a_root() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let directory = parent.path().join("project");
    let approved = parent.path().join("a/b");
    let sibling = parent.path().join("a/bc");
    fs::create_dir_all(&approved).unwrap();
    fs::create_dir_all(&sibling).unwrap();
    project(&directory, "prj_test", &[approved.as_path()]);
    let request = vec![sibling.to_string_lossy().to_string()];

    let dropped = returned(resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &request,
        &[],
        false,
        Caller::Artist,
    ));
    assert!(dropped.is_empty());

    let error = resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &request,
        &[],
        false,
        Caller::Hermes,
    )
    .unwrap_err();
    assert_eq!(error.code(), "folder_not_approved");

    let file = sibling.join("clip.mp4");
    let error = resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[
            approved.to_string_lossy().to_string(),
            sibling.to_string_lossy().to_string(),
        ],
        &[file.to_string_lossy().to_string()],
        false,
        Caller::Artist,
    )
    .unwrap_err();
    assert_eq!(error.code(), "folder_not_approved");
}

#[test]
fn dotdot_traversal_and_its_request_root_are_refused() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let directory = parent.path().join("project");
    let allowed = parent.path().join("root/allowed");
    let secret = parent.path().join("root/secret");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&secret).unwrap();
    fs::write(secret.join("clip.mp4"), b"secret").unwrap();
    project(&directory, "prj_test", &[allowed.as_path()]);
    let traversal = allowed.join("../secret/clip.mp4");
    let requested = vec![allowed.to_string_lossy().to_string()];

    let error = resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &requested,
        &[traversal.to_string_lossy().to_string()],
        true,
        Caller::Artist,
    )
    .unwrap_err();
    assert_eq!(error.code(), "folder_not_approved");

    let error = resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[allowed.join("../secret").to_string_lossy().to_string()],
        &[],
        false,
        Caller::Hermes,
    )
    .unwrap_err();
    assert_eq!(error.code(), "folder_not_approved");
}

#[cfg(unix)]
#[test]
fn a_symlink_inside_a_root_cannot_escape_it() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let directory = parent.path().join("project");
    let approved = parent.path().join("approved");
    let outside = parent.path().join("outside");
    fs::create_dir_all(&approved).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("clip.mp4"), b"outside").unwrap();
    std::os::unix::fs::symlink(&outside, approved.join("link")).unwrap();
    project(&directory, "prj_test", &[approved.as_path()]);
    let requested = vec![approved.to_string_lossy().to_string()];

    let error = resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &requested,
        &[approved.join("link/clip.mp4").to_string_lossy().to_string()],
        true,
        Caller::Artist,
    )
    .unwrap_err();
    assert_eq!(error.code(), "folder_not_approved");

    let error = resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[approved.join("link").to_string_lossy().to_string()],
        &[],
        false,
        Caller::Hermes,
    )
    .unwrap_err();
    assert_eq!(error.code(), "folder_not_approved");
}

#[test]
fn revoked_folders_leave_every_list_and_their_paths_are_refused() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let directory = parent.path().join("project");
    let kept = parent.path().join("kept");
    let revoked = parent.path().join("revoked");
    fs::create_dir_all(&kept).unwrap();
    fs::create_dir_all(&revoked).unwrap();
    project(&directory, "prj_test", &[kept.as_path(), revoked.as_path()]);
    grants(home.path(), &[revoked.as_path()], "film-suite");

    let roots = returned(resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[],
        &[],
        true,
        Caller::Artist,
    ));
    assert_eq!(roots, vec![canon(&kept)]);

    let error = resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[],
        &[revoked.join("clip.mp4").to_string_lossy().to_string()],
        true,
        Caller::Artist,
    )
    .unwrap_err();
    assert_eq!(error.code(), "folder_not_approved");
    assert_eq!(error.folder(), Some(revoked.to_string_lossy().as_ref()));

    let error = resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[revoked.to_string_lossy().to_string()],
        &[],
        false,
        Caller::Hermes,
    )
    .unwrap_err();
    assert_eq!(error.code(), "folder_not_approved");
}

#[test]
fn an_offline_root_stays_in_the_server_list_but_is_dropped_from_a_request() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let directory = parent.path().join("project");
    let offline = parent.path().join("offline");
    project(&directory, "prj_test", &[offline.as_path()]);
    let expected = format!("{}/offline", canon(parent.path()));

    let server = returned(resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[],
        &[],
        true,
        Caller::Artist,
    ));
    assert_eq!(server, vec![expected.clone()]);

    let narrowed = returned(resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[offline.to_string_lossy().to_string()],
        &[],
        false,
        Caller::Artist,
    ));
    assert!(narrowed.is_empty());

    let hermes = returned(resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[offline.to_string_lossy().to_string()],
        &[],
        true,
        Caller::Hermes,
    ));
    assert_eq!(hermes, vec![expected]);
}

#[test]
fn server_list_returns_the_whole_list_for_an_empty_or_stale_request() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let directory = parent.path().join("project");
    let first = parent.path().join("first");
    let second = parent.path().join("second");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    project(&directory, "prj_test", &[first.as_path(), second.as_path()]);
    let expected = vec![canon(&first), canon(&second)];

    let empty = returned(resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[],
        &[],
        true,
        Caller::Artist,
    ));
    assert_eq!(empty, expected);

    let stale = returned(resolve_roots(
        home.path(),
        Some(("prj_test", Some(directory.to_str().unwrap()))),
        &[parent
            .path()
            .join("moved-away")
            .to_string_lossy()
            .to_string()],
        &[],
        true,
        Caller::Artist,
    ));
    assert_eq!(stale, expected);
}

#[test]
fn unc_and_device_request_roots_are_refused_before_the_filesystem() {
    let home = tempfile::tempdir().unwrap();
    let requested = vec![
        r"\\server\share".to_string(),
        "//server/share".to_string(),
        r"\\.\C:\film".to_string(),
    ];

    let artist = returned(resolve_roots(
        home.path(),
        None,
        &requested,
        &[],
        false,
        Caller::Artist,
    ));
    assert!(artist.is_empty());

    for root in &requested {
        let error = resolve_roots(
            home.path(),
            None,
            std::slice::from_ref(root),
            &[],
            false,
            Caller::Hermes,
        )
        .unwrap_err();
        assert_eq!(error.code(), "folder_not_approved");
        assert_eq!(error.folder(), Some(root.as_str()));
    }
}
