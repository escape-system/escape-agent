use super::*;
use serde_json::json;

#[test]
fn disabled_entries_are_removed_from_active_servers() {
    let config = LspConfig::from_config(&json!({
        "lsp": {"servers": {"rust": {"disabled": true}}}
    }));
    assert!(config.get("rust").unwrap().disabled);
    assert!(
        config
            .active_servers()
            .iter()
            .all(|server| server.id != "rust")
    );
}

#[test]
fn command_and_extensions_override_builtins() {
    let config = LspConfig::from_config(&json!({
        "lsp": {
            "servers": {
                "rust": {
                    "command": ["/opt/ra", "--log-file", "/tmp/ra.log"],
                    "extensions": [".rs", ".rs.in"],
                    "env": {"RUST_LOG": "info"},
                    "initialization": {"checkOnSave": true}
                }
            }
        }
    }));
    let rust = config.get("rust").unwrap();
    assert_eq!(rust.command, ["/opt/ra", "--log-file", "/tmp/ra.log"]);
    assert_eq!(rust.extensions, vec![".rs", ".rs.in"]);
    assert_eq!(rust.env.get("RUST_LOG").map(String::as_str), Some("info"));
    assert_eq!(rust.initialization, Some(json!({"checkOnSave": true})));
}

#[test]
fn custom_server_requires_command_to_be_active() {
    let config = LspConfig::from_config(&json!({
        "lsp": {"servers": {
            "mine": {"command": ["my-ls"], "extensions": [".foo"]},
            "empty": {"extensions": [".bar"]}
        }}
    }));
    assert!(config.get("mine").is_some());
    assert!(config.get("empty").is_some());
    assert_eq!(config.active_servers().len(), 1 + 38);
    assert!(config.get("mine").unwrap().matches_file(Path::new("x.foo")));
}

#[test]
fn lsp_false_disables_everything_but_keeps_registry() {
    let config = LspConfig::from_config(&json!({"lsp": false, "lsp_install": true}));
    assert!(!config.enabled);
    assert!(
        config.get("rust").is_some(),
        "the built-in registry survives lsp: false"
    );
}

#[test]
fn literal_dotted_servers_key_is_accepted() {
    let config = LspConfig::from_config(&json!({
        "lsp": true,
        "lsp.servers": {
            "custom": {"command": ["custom-ls"], "extensions": [".custom"]}
        }
    }));
    assert!(config.get("custom").is_some());
    assert!(
        config
            .get("custom")
            .unwrap()
            .matches_file(Path::new("a.custom"))
    );
}

#[test]
fn empty_extensions_match_every_file() {
    let server = LspServerConfig {
        id: "x".into(),
        name: "x".into(),
        command: vec!["x".into()],
        extensions: vec![],
        disabled: false,
        env: BTreeMap::new(),
        initialization: None,
    };
    assert!(server.matches_file(Path::new("anything.zzz")));
    assert!(server.matches_file(Path::new("Makefile")));
}

#[test]
fn exact_filenames_match_extensionless_files() {
    let config = LspConfig::default();
    let docker = config.get("dockerfile").unwrap();
    assert!(docker.matches_file(Path::new("Dockerfile")));
    assert!(docker.matches_file(Path::new("nested/Dockerfile")));
    assert!(!docker.matches_file(Path::new("Dockerfile.dev")));
}

#[test]
fn root_resolution_walks_to_the_nearest_marker() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir_all(root.join("member/src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"member\"]",
    )
    .unwrap();
    std::fs::write(
        root.join("member/Cargo.toml"),
        "[package]\nname = \"member\"",
    )
    .unwrap();
    let file = root.join("member/src/lib.rs");
    std::fs::write(&file, "fn main() {}").unwrap();
    let resolved = resolve_root("rust", &file, root);
    // A member manifest does not root rust-analyzer; the workspace does.
    assert_eq!(resolved, std::fs::canonicalize(root).unwrap());
}

#[test]
fn standalone_crate_with_a_workspace_manifest_roots_itself() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\".\"]").unwrap();
    let file = root.join("src/main.rs");
    std::fs::write(&file, "fn main() {}").unwrap();
    assert_eq!(
        resolve_root("rust", &file, root),
        std::fs::canonicalize(root).unwrap()
    );
}

#[test]
fn root_falls_back_to_workspace_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let file = root.join("odd.zzz");
    std::fs::write(&file, "").unwrap();
    assert_eq!(resolve_root("unknown", &file, &root), root);
}
