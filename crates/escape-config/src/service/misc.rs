//! Scalar accessors, live-state projection, legacy import, and models cell.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::ConfigService;
use crate::diagnostic::Diagnostic;
use crate::discovery;
use crate::legacy::{self, LegacyStatus, MigrationReport};
use crate::schema;
use crate::tools_config::ToolsConfig;

impl ConfigService {
    /// Merged `mcp.servers` object (empty when unconfigured).
    #[must_use]
    pub fn mcp_servers(&self) -> Value {
        self.snapshot().mcp_servers.clone()
    }

    /// Configured shell, or the platform default.
    #[must_use]
    pub fn shell(&self) -> String {
        self.snapshot().shell.clone()
    }

    /// Default model reference as `provider/model[#variant]`.
    #[must_use]
    pub fn model(&self) -> Option<String> {
        self.snapshot().model.clone()
    }

    /// Extracted live `tools` configuration (search defaults, output limits, sandbox).
    #[must_use]
    pub fn tools_config(&self) -> ToolsConfig {
        self.snapshot().tools.clone()
    }

    /// Merged `models` control-plane section.
    #[must_use]
    pub fn models_section(&self) -> Value {
        self.models
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .value
            .clone()
    }

    /// Replace the `models` section, bump its revision, and broadcast a live reload event.
    pub fn set_models(&self, models: Value) {
        let value = if models.is_object() {
            models
        } else {
            Value::Object(serde_json::Map::new())
        };
        // Acquire `snapshot` -> `models` in the same lock order as `reload_from_disk`
        // so both cells always publish the same `models` block atomically.
        {
            let mut snap_guard = self
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut cell = self
                .models
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut next = (**snap_guard).clone();
            let merged = Arc::make_mut(&mut next.merged);
            if let Some(obj) = merged.as_object_mut() {
                obj.insert("models".to_owned(), value.clone());
            }
            *snap_guard = Arc::new(next);
            cell.value = value;
            cell.revision = cell.revision.wrapping_add(1);
        }
        self.emit_reload("models", vec!["models".to_owned()]);
    }

    /// Monotonic revision of the `models` cell.
    #[must_use]
    pub fn models_revision(&self) -> u64 {
        self.models
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .revision
    }

    /// Re-read the `models` section from the on-disk global config file.
    pub fn refresh_models_from_disk(&self) -> Result<(), String> {
        let dir = self.models_dir();
        let jsonc = dir.join("escape.jsonc");
        let path = if jsonc.is_file() {
            jsonc
        } else {
            let json = dir.join("escape.json");
            if !json.is_file() {
                return Err(format!(
                    "no config file found in {} (looked for escape.jsonc and escape.json)",
                    dir.display()
                ));
            }
            json
        };
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let document = crate::jsonc::parse_jsonc(&text)
            .map_err(|error| format!("cannot parse {}: {error}", path.display()))?;
        let models = match document.get("models") {
            None => Value::Object(serde_json::Map::new()),
            Some(value) if value.is_object() => value.clone(),
            Some(_) => {
                return Err(format!("{}: `models` must be an object", path.display()));
            }
        };
        self.set_models(models);
        Ok(())
    }

    fn models_dir(&self) -> PathBuf {
        if let Some(dir) = self.global_config_dir() {
            return dir;
        }
        discovery::config_dir_with(
            |key| std::env::var(key).ok().filter(|value| !value.is_empty()),
            cfg!(windows),
        )
    }

    /// Selected default primary agent.
    #[must_use]
    pub fn default_agent(&self) -> String {
        self.snapshot().default_agent.clone()
    }

    /// Warnings collected while loading: dropped legacy keys, malformed
    /// documents, missing `{file:...}` references.
    #[must_use]
    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        self.snapshot().diagnostics.clone()
    }

    /// Normalized documents in load order.
    #[must_use]
    pub fn documents(&self) -> Vec<Value> {
        self.snapshot().documents.clone()
    }

    /// Inspect whether legacy `~/.config/opencode/` artifacts can be imported.
    #[must_use]
    pub fn legacy_status(&self) -> LegacyStatus {
        if let Some(cached) = self
            .legacy_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return cached;
        }
        let status = {
            let options = self
                .options
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            legacy::inspect_legacy(&options.env)
        };
        *self
            .legacy_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(status.clone());
        status
    }

    /// Copy legacy `~/.config/opencode/` files non-destructively into the active
    /// global config directory and hot-reload.
    pub fn migrate_legacy(&self, overwrite_config: bool) -> Result<MigrationReport, String> {
        let target = self
            .global_config_dir()
            .unwrap_or_else(|| self.models_dir());
        let report = legacy::migrate_legacy(&self.load_env(), &target, overwrite_config)?;
        let _ = self.reload_from_disk("migrate");
        Ok(report)
    }

    /// Full live configuration state payload for `GET /api/config/state`.
    #[must_use]
    pub fn state_json(&self) -> Value {
        let snap = self.snapshot();
        let effective = schema::effective_with_defaults(&snap.merged);
        let sources = schema::compute_sources(
            &snap.entries,
            &snap.discovery.global,
            &snap.discovery.system,
        );
        let legacy = self.legacy_status();
        let global_path = self.target_write_path();
        let diagnostics: Vec<Value> = snap
            .diagnostics
            .iter()
            .map(|d| {
                json!({
                    "source": d.source,
                    "kind": format!("{:?}", d.kind).to_lowercase(),
                    "path": d.path,
                    "message": d.message,
                })
            })
            .collect();
        json!({
            "revision": self.revision(),
            "schemaVersion": schema::SCHEMA_VERSION,
            "schemaUrl": schema::SCHEMA_URL,
            "reloadMode": "hot",
            "restartRequired": false,
            "lastReloadAt": self.last_reload_at(),
            "lastReloadSource": self.last_reload_source(),
            "globalDir": snap.discovery.global.to_string_lossy(),
            "globalPath": global_path.to_string_lossy(),
            "effective": effective,
            "rawMerged": snap.merged.as_ref(),
            "sources": sources,
            "diagnostics": diagnostics,
            "legacy": legacy,
            "permissionsDefault": snap.default_permission_effect.as_str(),
            "shellSearchPolicy": snap.tools.shell_search_policy.as_str(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use crate::{ConfigService, Effect, LoadOptions, ShellSearchPolicy};

    fn load(document: &str) -> ConfigService {
        let root = tempfile::tempdir().expect("temp dir");
        let service = load_in(root.path(), document);
        drop(root);
        service
    }

    fn load_in(root: &std::path::Path, document: &str) -> ConfigService {
        let home = root.join("home");
        let xdg = root.join("xdg");
        let project = root.join("project");
        for directory in [&home, &xdg, &project] {
            std::fs::create_dir_all(directory).expect("mkdir");
        }
        let global = xdg.join("escape-agent");
        std::fs::create_dir_all(&global).expect("mkdir");
        if !document.is_empty() {
            std::fs::write(global.join("escape.json"), document).expect("write config");
        }
        let mut env = HashMap::new();
        for (key, value) in [
            ("HOME", &home),
            ("XDG_CONFIG_HOME", &xdg),
            ("ProgramData", &root.join("programdata")),
        ] {
            env.insert(key.to_owned(), value.to_string_lossy().into_owned());
        }
        env.insert(
            "ESCAPE_CONFIG".to_owned(),
            root.join("missing.json").to_string_lossy().into_owned(),
        );
        env.insert("ESCAPE_CONFIG_CONTENT".to_owned(), " ".to_owned());
        ConfigService::load(LoadOptions {
            directory: project,
            env,
        })
        .expect("load")
    }

    #[test]
    fn defaults_are_open_and_include_gitignored() {
        let service = load("");
        assert_eq!(service.default_permission_effect(), Effect::Allow);
        assert_eq!(service.shell_search_policy(), ShellSearchPolicy::Allow);
        assert!(service.tools_config().search.include_gitignored);
        assert!(service.tools_config().search.include_hidden);
        assert!(!service.tools_config().search.code_intel_include_gitignored);
        assert_eq!(
            service.evaluate(Some("explore"), "shell", "ls -la /tmp && find /tmp"),
            Effect::Allow
        );
        assert_eq!(
            service.evaluate(Some("heavy"), "shell", "rg foo src"),
            Effect::Allow
        );
        assert_eq!(
            service.evaluate(Some("engineer"), "read", "secret.env"),
            Effect::Allow
        );
        assert_eq!(
            service.evaluate(None, "external_directory", "/etc"),
            Effect::Allow
        );
    }

    #[test]
    fn models_key_survives_load_and_stays_out_of_agents() {
        let service = load(
            r#"{
                "model": "google/gemini-3-pro",
                "agents": {"build": {"model": "opencode-go/glm-5.3-flash"}},
                "models": {
                    "chain": ["google/gemini-3-pro", "opencode-go/glm-5.3-flash"],
                    "notes": {"google/gemini-3-pro": "flat-rate tier"},
                    "pricing": {"google/gemini-3-pro": {"input": 1.25, "cacheRead": 0.3}},
                    "quota": {"reserve_percent": 10}
                }
            }"#,
        );
        let models = service.models_section();
        assert_eq!(
            models["chain"],
            json!(["google/gemini-3-pro", "opencode-go/glm-5.3-flash"]),
        );
        assert_eq!(models["notes"]["google/gemini-3-pro"], "flat-rate tier");
        assert_eq!(models["pricing"]["google/gemini-3-pro"]["cacheRead"], 0.3);
        assert_eq!(models["quota"]["reserve_percent"], 10);
        assert!(models.get("agents").is_none());
        assert_eq!(service.model(), Some("google/gemini-3-pro".to_owned()));
        assert_eq!(
            service.merged()["agents"]["engineer"]["model"],
            json!({"providerID": "opencode-go", "model": "glm-5.3-flash"}),
        );
        assert!(service.merged()["agents"].get("build").is_none());
    }

    #[test]
    fn reload_from_disk_updates_snapshot_and_tools_live() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = load_in(
            root.path(),
            r#"{"tools": {"search": {"include_gitignored": true}}}"#,
        );
        assert!(service.tools_config().search.include_gitignored);
        assert_eq!(service.revision(), 0);

        std::fs::write(
            root.path().join("xdg/escape-agent/escape.jsonc"),
            r#"{"tools": {"search": {"include_gitignored": false}}, "permissions": {"default_effect": "ask", "shell_search_policy": "deny_readonly"}}"#,
        )
        .expect("rewrite");
        let ev = service.reload_from_disk("test").expect("reload");
        assert_eq!(ev.revision, 1);
        assert!(!service.tools_config().search.include_gitignored);
        assert_eq!(service.default_permission_effect(), Effect::Ask);
        assert_eq!(
            service.shell_search_policy(),
            ShellSearchPolicy::DenyReadonly
        );
    }

    #[test]
    fn refresh_models_from_disk_updates_the_cell_and_revision() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = load_in(root.path(), r#"{"models": {"chain": ["openai/gpt-5"]}}"#);
        let before = service.models_revision();

        std::fs::write(
            root.path().join("xdg/escape-agent/escape.json"),
            r#"{"models": {"chain": ["google/gemini-3-pro"], "notes": {"a": "b"}}}"#,
        )
        .expect("rewrite config");
        service.refresh_models_from_disk().expect("refresh");

        assert_eq!(
            service.models_section()["chain"],
            json!(["google/gemini-3-pro"])
        );
        assert_eq!(service.models_section()["notes"]["a"], "b");
        assert!(service.models_revision() > before);
    }

    #[test]
    fn refresh_reports_a_bad_file_and_leaves_the_cell_alone() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = load_in(root.path(), r#"{"models": {"chain": ["openai/gpt-5"]}}"#);
        let before = (service.models_section(), service.models_revision());

        std::fs::remove_file(root.path().join("xdg/escape-agent/escape.json")).expect("remove");
        let error = service
            .refresh_models_from_disk()
            .expect_err("missing file");
        assert!(error.contains("no config file found"), "{error}");
        assert_eq!(
            (service.models_section(), service.models_revision()),
            before,
        );
    }

    #[test]
    fn refresh_prefers_jsonc_when_both_files_exist() {
        let root = tempfile::tempdir().expect("temp dir");
        let service = load_in(root.path(), r#"{"models": {"chain": ["openai/gpt-5"]}}"#);
        let global = root.path().join("xdg/escape-agent");

        std::fs::write(
            global.join("escape.json"),
            r#"{"models": {"chain": ["from-json/model"]}}"#,
        )
        .expect("write json");
        std::fs::write(
            global.join("escape.jsonc"),
            "{\n  // the write target wins\n  \"models\": {\"chain\": [\"from-jsonc/model\"]},\n}\n",
        )
        .expect("write jsonc");

        service.refresh_models_from_disk().expect("refresh");
        assert_eq!(
            service.models_section()["chain"],
            json!(["from-jsonc/model"]),
        );
    }

    #[test]
    fn models_dir_prefers_escape_config_dir_from_load_env() {
        let root = tempfile::tempdir().expect("temp dir");
        let home = root.path().join("home");
        let xdg = root.path().join("xdg");
        let custom = root.path().join("custom-config");
        let project = root.path().join("project");
        for directory in [&home, &xdg, &custom, &project] {
            std::fs::create_dir_all(directory).expect("mkdir");
        }
        std::fs::write(
            custom.join("escape.json"),
            r#"{"models": {"chain": ["custom/model"]}}"#,
        )
        .expect("write custom config");
        let mut env = HashMap::new();
        for (key, value) in [
            ("HOME", &home),
            ("XDG_CONFIG_HOME", &xdg),
            ("ESCAPE_CONFIG_DIR", &custom),
        ] {
            env.insert(key.to_owned(), value.to_string_lossy().into_owned());
        }
        env.insert(
            "ProgramData".to_owned(),
            root.path()
                .join("programdata")
                .to_string_lossy()
                .into_owned(),
        );
        env.insert(
            "ESCAPE_CONFIG".to_owned(),
            root.path()
                .join("missing.json")
                .to_string_lossy()
                .into_owned(),
        );
        env.insert("ESCAPE_CONFIG_CONTENT".to_owned(), " ".to_owned());
        let service = ConfigService::load(LoadOptions {
            directory: project,
            env,
        })
        .expect("load");
        assert_eq!(service.global_config_dir(), Some(custom));
        service
            .refresh_models_from_disk()
            .expect("refresh from ESCAPE_CONFIG_DIR");
        assert_eq!(service.models_section()["chain"], json!(["custom/model"]));
    }
}
