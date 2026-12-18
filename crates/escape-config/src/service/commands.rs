//! Global config location, slash commands, instruction files and the
//! per-directory instruction cache.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::ConfigService;
use crate::commands::{self, CommandInfo};
use crate::discovery;
use crate::instructions::{self, InstructionFile};

use super::MAX_INSTRUCTION_CACHE;

impl ConfigService {
    /// The global configuration directory (`$ESCAPE_CONFIG_DIR`,
    /// `$XDG_CONFIG_HOME/escape-agent`, or `~/.config/escape-agent`) discovered at load time.
    #[must_use]
    pub fn global_config_dir(&self) -> Option<PathBuf> {
        let snap = self.snapshot();
        (!snap.discovery.global.as_os_str().is_empty()).then(|| snap.discovery.global.clone())
    }

    /// Highest-precedence global config write target (`escape.jsonc` preferred).
    #[must_use]
    pub fn target_write_path(&self) -> PathBuf {
        let dir = self
            .global_config_dir()
            .unwrap_or_else(|| PathBuf::from(".escape-agent"));
        if dir.join("escape.jsonc").is_file() {
            return dir.join("escape.jsonc");
        }
        if dir.join("escape.json").is_file() {
            return dir.join("escape.json");
        }
        dir.join("escape.jsonc")
    }

    /// Markdown slash commands, sorted by name.
    #[must_use]
    pub fn commands(&self) -> Vec<CommandInfo> {
        self.snapshot().commands.clone()
    }

    #[must_use]
    pub fn command(&self, name: &str) -> Option<CommandInfo> {
        self.snapshot()
            .commands
            .iter()
            .find(|command| command.name == name)
            .cloned()
    }

    /// Slash commands visible from `directory`, using the same global/project
    /// scoping as [`ConfigService::skills_for`].
    #[must_use]
    pub fn commands_for(&self, directory: &Path) -> Arc<Vec<CommandInfo>> {
        let snap = self.snapshot();
        if directory.as_os_str().is_empty() {
            return Arc::new(snap.commands.clone());
        }
        let resolved = if directory.is_absolute() {
            directory.to_path_buf()
        } else {
            snap.discovery.location.join(directory)
        };
        let resolved = std::path::absolute(&resolved).unwrap_or(resolved);
        let key = discovery::path_key(&resolved);
        if key == discovery::path_key(&snap.discovery.location) {
            return Arc::new(snap.commands.clone());
        }
        if let Some(cached) = self.cached_commands(&key) {
            return cached;
        }

        let mut diagnostics = Vec::new();
        let (config_roots, _) = self.skill_roots();
        let found = Arc::new(commands::discover_for(
            &config_roots,
            &snap.discovery,
            &resolved,
            &mut diagnostics,
        ));
        drop(diagnostics);
        self.cache_commands(key, Arc::clone(&found));
        found
    }

    /// Drop every cached per-directory command set.
    pub fn invalidate_commands(&self) {
        let mut cache = self
            .command_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.clear();
    }

    fn cached_commands(&self, key: &str) -> Option<Arc<Vec<CommandInfo>>> {
        let cache = self
            .command_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.get(key).cloned()
    }

    fn cache_commands(&self, key: String, commands: Arc<Vec<CommandInfo>>) {
        let mut cache = self
            .command_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.len() >= MAX_INSTRUCTION_CACHE && !cache.contains_key(&key) {
            cache.clear();
        }
        cache.insert(key, commands);
    }

    /// `AGENTS.md`/`CLAUDE.md`/`.escape-agent/AGENTS.md` from the location upward,
    /// outermost first.
    #[must_use]
    pub fn instructions(&self) -> Vec<InstructionFile> {
        (*self.snapshot().instructions).clone()
    }

    /// Instruction files for `directory`.
    #[must_use]
    pub fn instructions_for(&self, directory: &Path) -> Arc<Vec<InstructionFile>> {
        let snap = self.snapshot();
        if directory.as_os_str().is_empty() {
            return Arc::clone(&snap.instructions);
        }
        let resolved = if directory.is_absolute() {
            directory.to_path_buf()
        } else {
            snap.discovery.location.join(directory)
        };
        let resolved = std::path::absolute(&resolved).unwrap_or(resolved);
        let key = discovery::path_key(&resolved);
        if key == discovery::path_key(&snap.discovery.location) {
            return Arc::clone(&snap.instructions);
        }
        if let Some(cached) = self.cached_instructions(&key) {
            return cached;
        }

        let mut diagnostics = Vec::new();
        let files = Arc::new(instructions::discover(&resolved, &mut diagnostics));
        drop(diagnostics);
        self.cache_instructions(key, Arc::clone(&files));
        files
    }

    /// Drop every cached per-directory instruction set.
    pub fn invalidate_instructions(&self) {
        let mut cache = self
            .instruction_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.clear();
    }

    fn cached_instructions(&self, key: &str) -> Option<Arc<Vec<InstructionFile>>> {
        let cache = self
            .instruction_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.get(key).cloned()
    }

    fn cache_instructions(&self, key: String, files: Arc<Vec<InstructionFile>>) {
        let mut cache = self
            .instruction_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.len() >= MAX_INSTRUCTION_CACHE && !cache.contains_key(&key) {
            cache.clear();
        }
        cache.insert(key, files);
    }
}
