//! Skill discovery, the per-directory skill cache and its invalidation.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::ConfigService;
use crate::discovery;
use crate::free::collect_skill_roots;
use crate::skills::{self, SkillInfo};

use super::MAX_INSTRUCTION_CACHE;

impl ConfigService {
    /// Configuration roots that contribute `skill/` and `skills/`, in load order.
    #[must_use]
    pub fn skills_roots(&self) -> Vec<PathBuf> {
        self.snapshot().skills_roots.clone()
    }

    /// Discovered skills, sorted by id.
    #[must_use]
    pub fn skills(&self) -> Vec<SkillInfo> {
        self.snapshot().skills.clone()
    }

    #[must_use]
    pub fn skill(&self, id: &str) -> Option<SkillInfo> {
        self.snapshot()
            .skills
            .iter()
            .find(|skill| skill.id == id)
            .cloned()
    }

    /// Re-run skill discovery over the same roots and return the sorted result.
    #[must_use]
    pub fn rescan_skills(&self) -> Vec<SkillInfo> {
        let snap = self.snapshot();
        let mut diagnostics = Vec::new();
        let (config_roots, extra_roots) = self.skill_roots();
        skills::discover(
            &config_roots,
            &extra_roots,
            &snap.discovery,
            &mut diagnostics,
        )
    }

    /// Skills visible from `directory`.
    #[must_use]
    pub fn skills_for(&self, directory: &Path) -> Arc<Vec<SkillInfo>> {
        let snap = self.snapshot();
        if directory.as_os_str().is_empty() {
            return Arc::new(snap.skills.clone());
        }
        let resolved = if directory.is_absolute() {
            directory.to_path_buf()
        } else {
            snap.discovery.location.join(directory)
        };
        let resolved = std::path::absolute(&resolved).unwrap_or(resolved);
        let key = discovery::path_key(&resolved);
        if key == discovery::path_key(&snap.discovery.location) {
            return Arc::new(snap.skills.clone());
        }
        if let Some(cached) = self.cached_skills(&key) {
            return cached;
        }

        let mut diagnostics = Vec::new();
        let (config_roots, extra_roots) = self.skill_roots();
        let found = Arc::new(skills::discover_for(
            &config_roots,
            &extra_roots,
            &snap.discovery,
            &resolved,
            &mut diagnostics,
        ));
        drop(diagnostics);
        self.cache_skills(key, Arc::clone(&found));
        found
    }

    /// Drop every cached per-directory skill set.
    pub fn invalidate_skills(&self) {
        let mut cache = self
            .skill_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.clear();
    }

    pub(super) fn skill_roots(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let snap = self.snapshot();
        let mut diagnostics = Vec::new();
        collect_skill_roots(
            &snap.entries,
            &snap.documents,
            &snap.discovery,
            &mut diagnostics,
        )
    }

    fn cached_skills(&self, key: &str) -> Option<Arc<Vec<SkillInfo>>> {
        let cache = self
            .skill_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.get(key).cloned()
    }

    fn cache_skills(&self, key: String, skills: Arc<Vec<SkillInfo>>) {
        let mut cache = self
            .skill_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.len() >= MAX_INSTRUCTION_CACHE && !cache.contains_key(&key) {
            cache.clear();
        }
        cache.insert(key, skills);
    }
}
