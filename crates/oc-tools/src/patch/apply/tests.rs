use super::*;
use tempfile::TempDir;

fn ctx(dir: &Path) -> ToolContext {
    ToolContext {
        session_id: "ses_patch".to_string(),
        directory: dir.to_path_buf(),
        cwd: dir.to_path_buf(),
        cancel: None,
        whole_read: false,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn update_moving_to_symlink_alias_of_same_file_does_not_delete_it() {
    let dir = TempDir::new().unwrap();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("note.txt"), "hello\n").unwrap();
    std::os::unix::fs::symlink(&real, dir.path().join("alias")).unwrap();

    let patch = "\
*** Begin Patch
*** Update File: real/note.txt
*** Move to: alias/note.txt
@@
-hello
+world
*** End Patch";
    execute(&ctx(dir.path()), json!({ "patchText": patch }))
        .await
        .expect("move to symlink alias should preserve the file");

    assert_eq!(
        fs::read_to_string(real.join("note.txt")).unwrap(),
        "world\n"
    );
}

#[tokio::test]
async fn multi_file_patch_rolls_back_earlier_changes_on_failure() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("keep.txt"), "before keep\n").unwrap();
    fs::write(dir.path().join("restore_me.txt"), "before delete\n").unwrap();
    fs::create_dir(dir.path().join("blocker")).unwrap();
    fs::write(dir.path().join("blocker/inside.txt"), "occupied\n").unwrap();

    let patch = "\
*** Begin Patch
*** Add File: created.txt
+transient
*** Update File: keep.txt
@@
-before keep
+after keep
*** Delete File: restore_me.txt
*** Add File: blocker
+cannot overwrite directory
*** End Patch";

    let err = execute(&ctx(dir.path()), json!({ "patchText": patch }))
        .await
        .expect_err("overwriting directory must fail apply and roll back");
    assert!(
        err.message.contains("Rolled back 3 earlier change(s)"),
        "{}",
        err.message
    );
    assert!(!dir.path().join("created.txt").exists());
    assert_eq!(
        fs::read_to_string(dir.path().join("keep.txt")).unwrap(),
        "before keep\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("restore_me.txt")).unwrap(),
        "before delete\n"
    );
}
