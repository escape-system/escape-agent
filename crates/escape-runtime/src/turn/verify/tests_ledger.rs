//! Pure repo-root, grouping and snapshot-hash tests (`docs/34` §4.3.2).

use std::fs;
use std::path::Path;

use super::repo::{RepoFileGroup, group_changed_files, resolve_repo_root, snapshot_hash};
use super::shell_override::verification_override;
use super::shell_scripts::is_known_verification_script;

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

#[test]
fn repo_root_never_falls_back_to_bare_root_home() {
    #[cfg(unix)]
    {
        assert_eq!(
            resolve_repo_root(Path::new("/root"), Path::new("/root"), &[], None),
            None
        );
    }
    let home = tempfile::tempdir().unwrap();
    let nested_repo = home.path().join("escape-agent");
    write(&nested_repo.join("Cargo.toml"), "[package]\nname = \"e\"\n");
    write(
        &nested_repo.join("crates/escape-runtime/src/lib.rs"),
        "pub fn ok() {}\n",
    );
    assert_eq!(
        resolve_repo_root(
            home.path(),
            home.path(),
            &["escape-agent/crates/escape-runtime/src/lib.rs".to_owned()],
            None,
        ),
        Some(nested_repo)
    );
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    write(&repo.join("Cargo.toml"), "[package]\nname = \"r\"\n");
    write(&repo.join("src/main.rs"), "fn main() {}\n");
    assert_eq!(
        resolve_repo_root(&repo, &repo, &["src/main.rs".to_owned()], None,),
        Some(repo.clone())
    );
}

#[test]
fn snapshot_hash_is_stable_when_unchanged_and_changes_on_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    write(&repo.join("Cargo.toml"), "[package]\nname = \"r\"\n");
    write(&repo.join("src/main.rs"), "fn main() {}\n");
    let files = vec!["src/main.rs".to_owned()];
    let first = snapshot_hash(&repo, &files, &[]);
    let second = snapshot_hash(&repo, &files, &[]);
    assert_eq!(first, second);
    assert_eq!(first.len(), 64);
    write(
        &repo.join("src/main.rs"),
        "fn main() { println!(\"x\"); }\n",
    );
    let changed = snapshot_hash(&repo, &files, &[]);
    assert_ne!(first, changed);
    let extra = snapshot_hash(&repo, &files, &["src/extra.rs".to_owned()]);
    assert_ne!(
        changed, extra,
        "added mutated files must change the snapshot"
    );
}

#[test]
fn groups_files_by_nearest_repository_root() {
    let dir = tempfile::tempdir().unwrap();
    for repo in ["repo_a", "repo_b"] {
        write(&dir.path().join(repo).join("Cargo.toml"), "[package]\n");
        write(
            &dir.path().join(repo).join("src/lib.rs"),
            &format!("pub fn x() {{ /* {repo} */ }}\n"),
        );
    }
    let groups = group_changed_files(
        dir.path(),
        &[
            "repo_a/src/lib.rs".to_owned(),
            "repo_b/src/lib.rs".to_owned(),
            "repo_a/src/lib.rs".to_owned(),
        ],
    );
    assert_eq!(groups.len(), 2);
    let a: &RepoFileGroup = groups
        .iter()
        .find(|group| group.repo_root.ends_with("repo_a"))
        .unwrap();
    let b: &RepoFileGroup = groups
        .iter()
        .find(|group| group.repo_root.ends_with("repo_b"))
        .unwrap();
    assert_eq!(a.files, vec!["src/lib.rs".to_owned()]);
    assert_eq!(b.files, vec!["src/lib.rs".to_owned()]);
    assert_ne!(
        snapshot_hash(&a.repo_root, &a.files, &[]),
        snapshot_hash(&b.repo_root, &b.files, &[])
    );
}

#[test]
fn known_scripts_and_metadata_overrides_are_conservative() {
    for path in [
        "scripts/verify.sh",
        "./verify.sh",
        "scripts/run-tests.sh",
        "scripts/check.py",
        "/repo/tools/verify.mjs",
    ] {
        assert!(is_known_verification_script(path), "{path}");
    }
    for path in ["scripts/helper.sh", "./dev.sh", "src/main.rs", "verify"] {
        assert!(!is_known_verification_script(path), "{path}");
    }
    let map = serde_json::json!({
        "verification": {
            "verification": true,
            "repoRoot": "repo_a",
            "snapshotHash": "snap",
            "scope": "root",
            "paths": ["src/"],
            "recipeID": "r1"
        }
    });
    let parsed = verification_override(map.as_object()).unwrap();
    assert_eq!(parsed.repo_root.as_deref(), Some("repo_a"));
    assert_eq!(parsed.snapshot_hash.as_deref(), Some("snap"));
    assert_eq!(parsed.paths, Some(vec!["src/".to_owned()]));
    assert_eq!(parsed.recipe_id.as_deref(), Some("r1"));
    assert!(verification_override(Some(&serde_json::Map::new())).is_none());
}
