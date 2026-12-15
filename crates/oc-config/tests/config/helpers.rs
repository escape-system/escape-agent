use std::collections::HashMap;
use std::path::{Path, PathBuf};

use oc_config::{ConfigService, LoadOptions};
use serde_json::Value;

pub(super) struct Fixture {
    root: tempfile::TempDir,
}

/// The contract order of the builtin agents (`contract-agents`).
pub(super) const CONTRACT_ORDER: [&str; 13] = [
    "engineer",
    "architect",
    "review",
    "general",
    "explore",
    "ui",
    "docs",
    "organizer",
    "foreman",
    "heavy",
    "compaction",
    "title",
    "summary",
];

impl Fixture {
    pub(super) fn new() -> Self {
        Self {
            root: tempfile::tempdir().expect("temp dir"),
        }
    }

    pub(super) fn path(&self, relative: &str) -> PathBuf {
        self.root.path().join(relative)
    }

    pub(super) fn write(&self, relative: &str, content: &str) -> PathBuf {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, content).expect("write");
        path
    }

    pub(super) fn project(&self) -> PathBuf {
        let path = self.path("project");
        std::fs::create_dir_all(&path).expect("mkdir");
        path
    }

    pub(super) fn options(&self, directory: &Path) -> LoadOptions {
        let mut env = HashMap::new();
        env.insert(
            "HOME".to_owned(),
            self.path("home").to_string_lossy().into_owned(),
        );
        env.insert(
            "XDG_CONFIG_HOME".to_owned(),
            self.path("xdg").to_string_lossy().into_owned(),
        );
        env.insert(
            "ProgramData".to_owned(),
            self.path("programdata").to_string_lossy().into_owned(),
        );
        env.insert(
            "OPENCODE_CONFIG".to_owned(),
            self.path("missing-explicit.json")
                .to_string_lossy()
                .into_owned(),
        );
        // `LoadOptions` layers over the process environment, so a runner that
        // exports these (an agent session does) would otherwise inject a real
        // document into every fixture. Whitespace is non-empty here (empty
        // values fall through to the process env) and is skipped by loading.
        env.insert("OPENCODE_CONFIG_CONTENT".to_owned(), " ".to_owned());
        LoadOptions {
            directory: directory.to_path_buf(),
            env,
        }
    }

    pub(super) fn load(&self, directory: &Path) -> ConfigService {
        ConfigService::load(self.options(directory)).expect("load")
    }
}

pub(super) fn get<'a>(value: &'a Value, path: &[&str]) -> &'a Value {
    let mut current = value;
    for key in path {
        current = current.get(*key).unwrap_or_else(|| panic!("missing {key}"));
    }
    current
}
