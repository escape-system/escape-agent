//! Full workspace manifest parsing and summary serialization
//! (`docs/34-mission-runtime.md` §6.1).

#![allow(clippy::too_many_lines)]

use std::path::Path;

use escape_config::{ServiceHooks, load_workspace_manifest, load_workspace_recipes};
use serde_json::json;

fn write_manifest(root: &Path, contents: &str) {
    let dir = root.join(".escape-agent");
    std::fs::create_dir_all(&dir).expect("manifest dir");
    std::fs::write(dir.join("workspace.json"), contents).expect("manifest write");
}

const FULL_MANIFEST: &str = r#"{
  // workspace manifest comment
  "version": 1,
  "repos": [
    {
      "id": "escape",
      "root": ".",
      "languages": ["rust"],
      "verification": [
        { "id": "verify-unit", "command": "cargo test --workspace", "scope": "root" },
      ],
      "protectedPaths": ["docs/secrets/**"],
      "services": ["api"],
    },
    {
      "id": "web",
      "root": "web",
      "languages": ["typescript"],
      "verification": [],
    },
  ],
  "protectedPaths": ["**/*.pem"],
  "livePaths": [
    "var/lib/escape/escape.sqlite",
    "var/lib/escape/escape.sqlite-wal",
    "var/lib/escape/escape.sqlite-shm",
    "web/dist/**",
  ],
  "services": [
    {
      "id": "api",
      "repoID": "escape",
      "livePath": "var/lib/escape",
      "artifactPath": "target/release/escape",
      "health": {
        "command": "curl -fsS http://127.0.0.1:4096/api/info",
        "timeoutMs": 2500,
        "retries": 7,
      },
      "restart": { "stop": "systemctl stop escape", "start": "systemctl start escape" },
    },
  ],
  "budgets": {
    "diskMinFreeGb": 5,
    "ramMinFreeMb": 512,
    "maxParallelHeavyJobs": 2,
    "maxParallelCargoTargets": 1,
    "targetDir": "target",
  },
}"#;

#[test]
fn full_manifest_parses_jsonc_and_resolves_paths() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path().join("project");
    std::fs::create_dir_all(root.join("web")).expect("web dir");
    std::fs::create_dir_all(root.join("var/lib/escape")).expect("live dir");
    write_manifest(&root, FULL_MANIFEST);

    let manifest = load_workspace_manifest(&root).expect("full manifest");
    assert!(manifest.present());
    assert_eq!(manifest.version, 1);
    assert_eq!(manifest.root, root);
    assert_eq!(manifest.manifest_root(), root.as_path());
    assert_eq!(
        manifest.manifest_path,
        Some(root.join(".escape-agent").join("workspace.json"))
    );

    assert_eq!(manifest.repos.len(), 2);
    let escape = manifest.repo("escape").expect("escape repo");
    assert_eq!(escape.root, root);
    assert_eq!(escape.languages, vec!["rust"]);
    assert_eq!(escape.verification.len(), 1);
    assert_eq!(escape.verification[0].id, "verify-unit");
    assert_eq!(escape.verification[0].command, "cargo test --workspace");
    assert_eq!(escape.protected_paths, vec!["docs/secrets/**"]);
    assert_eq!(escape.services, vec!["api"]);
    let web = manifest.repo("web").expect("web repo");
    assert_eq!(web.root, root.join("web"));
    assert!(web.verification.is_empty());
    assert_eq!(
        manifest.resolve_repo_root("escape"),
        Some(root.clone()),
        "resolve_repo_root by id"
    );
    assert_eq!(manifest.resolve_repo_root("missing"), None);
    assert_eq!(
        manifest.repo_for_path(&root.join("crates/escape-types/src/lib.rs")),
        Some(escape),
        "longest root prefix wins"
    );
    assert_eq!(
        manifest.repo_for_path(&root.join("web/src/index.ts")),
        Some(web)
    );
    assert_eq!(manifest.repo_for_path(&temp.path().join("outside")), None);
    assert_eq!(
        manifest.resolve_workspace_path("var/lib/escape"),
        root.join("var/lib/escape")
    );
    let absolute_inside = if cfg!(windows) {
        r"C:\abs\inside"
    } else {
        "/abs/inside"
    };
    assert_eq!(
        manifest.resolve_workspace_path(absolute_inside),
        Path::new(absolute_inside)
    );

    assert_eq!(manifest.protected_paths, vec!["**/*.pem"]);
    assert_eq!(
        manifest.live_paths,
        vec![
            "var/lib/escape/escape.sqlite",
            "var/lib/escape/escape.sqlite-wal",
            "var/lib/escape/escape.sqlite-shm",
            "web/dist/**",
        ]
    );

    let service = manifest.service("api").expect("api service");
    assert_eq!(service.id, "api");
    assert_eq!(service.repo_id, "escape");
    assert_eq!(service.live_path, "var/lib/escape");
    assert_eq!(
        service.artifact_path.as_deref(),
        Some("target/release/escape")
    );
    let health = service.health.as_ref().expect("health");
    assert_eq!(
        health.command.as_deref(),
        Some("curl -fsS http://127.0.0.1:4096/api/info")
    );
    assert!(health.url.is_none());
    assert_eq!(health.timeout_ms_or_default(), 2_500);
    assert_eq!(health.retries_or_default(), 7);
    assert_eq!(
        manifest.resolve_service_live_path(service),
        root.join("var/lib/escape")
    );
    assert_eq!(
        manifest.effective_service_hooks("api"),
        Some(ServiceHooks {
            stop: Some("systemctl stop escape".to_owned()),
            start: Some("systemctl start escape".to_owned()),
        })
    );
    assert_eq!(manifest.effective_service_hooks("missing"), None);
    assert_eq!(
        service.effective_hooks(),
        ServiceHooks {
            stop: Some("systemctl stop escape".to_owned()),
            start: Some("systemctl start escape".to_owned()),
        }
    );

    assert_eq!(
        manifest.effective_recipes_for_repo("escape"),
        escape.verification.as_slice()
    );
    assert!(
        manifest.effective_recipes_for_repo("web").is_empty(),
        "empty repo verification falls back to top-level (empty here)"
    );

    let budgets = &manifest.budgets;
    assert_eq!(budgets.disk_min_free_gb, Some(5));
    assert_eq!(budgets.ram_min_free_mb, Some(512));
    assert_eq!(budgets.max_parallel_heavy_jobs, Some(2));
    assert_eq!(budgets.max_parallel_cargo_targets, Some(1));
    assert_eq!(budgets.target_dir.as_deref(), Some("target"));
}

#[test]
fn manifest_serializes_as_summary_envelope_with_optional_omission() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path().join("project");
    std::fs::create_dir_all(&root).expect("root");
    write_manifest(&root, FULL_MANIFEST);
    let manifest = load_workspace_manifest(&root).expect("manifest");
    let json = serde_json::to_value(&manifest).expect("serialize summary");
    assert_eq!(json["present"], true);
    assert_eq!(
        json["manifestPath"],
        root.join(".escape-agent")
            .join("workspace.json")
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(json["root"], root.to_string_lossy().as_ref());
    assert_eq!(json["version"], 1);
    assert_eq!(json["repos"][0]["id"], "escape");
    assert_eq!(json["repos"][0]["root"], root.to_string_lossy().as_ref());
    assert_eq!(json["repos"][0]["languages"], json!(["rust"]));
    assert_eq!(
        json["repos"][0]["protectedPaths"],
        json!(["docs/secrets/**"])
    );
    assert_eq!(json["repos"][0]["services"], json!(["api"]));
    assert_eq!(json["repos"][0]["verification"][0]["id"], "verify-unit");
    assert!(json["repos"][1].get("protectedPaths").is_none());
    assert!(json["repos"][1].get("services").is_none());
    assert_eq!(json["protectedPaths"], json!(["**/*.pem"]));
    assert_eq!(json["livePaths"][3], "web/dist/**");
    let service = &json["services"][0];
    assert_eq!(service["id"], "api");
    assert_eq!(service["repoID"], "escape");
    assert_eq!(service["livePath"], "var/lib/escape");
    assert_eq!(service["artifactPath"], "target/release/escape");
    assert_eq!(service["health"]["timeoutMs"], 2_500);
    assert_eq!(service["health"]["retries"], 7);
    assert!(service["health"].get("url").is_none());
    assert_eq!(service["restart"]["stop"], "systemctl stop escape");
    assert!(service.get("README").is_none());
    assert!(service.get("stop").is_none());
    assert!(service.get("start").is_none());
    assert_eq!(json["budgets"]["diskMinFreeGb"], 5);
    assert_eq!(json["budgets"]["ramMinFreeMb"], 512);
    assert_eq!(json["budgets"]["maxParallelHeavyJobs"], 2);
    assert_eq!(json["budgets"]["maxParallelCargoTargets"], 1);
    assert_eq!(json["budgets"]["targetDir"], "target");
    assert!(
        json.get("verification").is_none(),
        "empty top-level verification is omitted"
    );
    assert!(!json.to_string().contains("null"));
}

#[test]
fn absent_manifest_returns_defaults_and_empty_summary_envelope() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path().join("empty");
    std::fs::create_dir_all(&root).expect("root");

    let manifest = load_workspace_manifest(&root).expect("absent manifest");
    assert!(!manifest.present());
    assert_eq!(manifest.manifest_path, None);
    assert_eq!(manifest.root, root);
    assert_eq!(manifest.version, 1);
    assert!(manifest.repos.is_empty());
    assert!(manifest.verification.is_empty());
    assert!(manifest.protected_paths.is_empty());
    assert!(manifest.live_paths.is_empty());
    assert!(manifest.services.is_empty());
    assert_eq!(manifest.budgets, escape_config::WorkspaceBudgets::default());
    assert_eq!(manifest.resolve_repo_root("missing"), None);
    assert_eq!(manifest.effective_service_hooks("missing"), None);
    assert!(manifest.effective_recipes_for_repo("missing").is_empty());
    assert_eq!(manifest.resolve_workspace_path("a/b"), root.join("a/b"));

    let json = serde_json::to_value(&manifest).expect("serialize absent");
    assert_eq!(
        json,
        json!({
            "present": false,
            "root": root.to_string_lossy().as_ref(),
            "version": 1,
            "repos": [],
            "protectedPaths": [],
            "livePaths": [],
            "services": [],
            "budgets": {}
        })
    );
    assert!(json.get("manifestPath").is_none());
    assert!(json.get("verification").is_none());
    assert!(!json.to_string().contains("null"));
}

#[test]
fn manifest_is_discovered_from_nested_ancestor_and_accepts_p1_recipe_only_shape() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path().join("project");
    let nested = root.join("crates").join("escape-runtime");
    std::fs::create_dir_all(&nested).expect("nested");
    write_manifest(
        &root,
        r#"{
          "repos": [
            {
              "id": "escape",
              "root": ".",
              "verification": [{ "id": "repo-verify", "command": "cargo test -p escape-runtime" }],
            }
          ],
          // P1 recipe-only manifest: no version, services, protected paths or budgets.
          "verification": [{ "id": "top-verify", "command": "cargo test --workspace" }],
          "unknownForwardCompatibleField": { "ignored": true },
        }"#,
    );

    let manifest = load_workspace_manifest(&nested).expect("nested discovery");
    assert!(manifest.present());
    assert_eq!(manifest.root, root);
    assert_eq!(manifest.version, 1);
    assert_eq!(manifest.repos.len(), 1);
    assert_eq!(manifest.repos[0].root, root);
    assert!(manifest.services.is_empty());
    assert!(manifest.protected_paths.is_empty());
    assert!(manifest.live_paths.is_empty());
    assert_eq!(manifest.budgets, escape_config::WorkspaceBudgets::default());
    assert_eq!(
        manifest.effective_recipes_for_repo("escape")[0].id,
        "repo-verify"
    );
    assert_eq!(
        manifest.effective_recipes_for_repo("unknown")[0].id,
        "top-verify",
        "unknown/empty repo falls back to top-level verification"
    );
    let json = serde_json::to_value(&manifest).expect("summary");
    assert_eq!(json["verification"][0]["id"], "top-verify");
    assert_eq!(json["services"], json!([]));

    // The P1 recipe view agrees with the manifest view.
    let recipes = load_workspace_recipes(&nested).expect("P1 recipes");
    assert_eq!(recipes.root, Some(root));
    assert_eq!(recipes.repos[0].id, "escape");
    assert_eq!(
        recipes.recipes_for_repo_root(&manifest.root)[0].id,
        "repo-verify"
    );
    assert_eq!(
        recipes.recipes_for_repo_id("escape").unwrap()[0].id,
        "repo-verify"
    );
}
