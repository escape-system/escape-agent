//! Session & runtime flag policy (`flags.complex`, `flags.heavy`,
//! `flags.rootTools`, `flags.foreman`).
//!
//! Replaces the ad-hoc `/complex` / `/basic` boolean with structured, gradable
//! flags that govern multi-level subagent orchestration depth, tool access on
//! the root session (`full` / `readonly` / `orchestrator`), multi-instance
//! `foreman` conveyor availability, `heavy` subagent availability, and primary
//! Heavy mode (whole-file untruncated reading + extended step budget).

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

/// Highest supported grading level for `flags.complex.level`.
pub const MAX_COMPLEX_LEVEL: u8 = 4;
/// Minimum Complex grade required to open or continue an `organizer`.
pub const ORGANIZER_MIN_COMPLEX_LEVEL: u8 = 4;
/// Default level activated when `complex` is toggled on without an explicit grade.
pub const DEFAULT_COMPLEX_LEVEL: u8 = 2;
/// Hard ceiling accepted for an explicit `maxDepth` override.
pub const MAX_OVERRIDE_DEPTH: u32 = 10;

/// Multi-agent orchestration flag + level grading.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComplexFlag {
    pub enabled: bool,
    pub level: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u32>,
}

impl ComplexFlag {
    /// Normalize level/enabled consistency (`0` iff disabled, `1..=4` when enabled).
    #[must_use]
    pub fn normalized(mut self) -> Self {
        if self.enabled {
            self.level = if self.level == 0 {
                DEFAULT_COMPLEX_LEVEL
            } else {
                self.level.clamp(1, MAX_COMPLEX_LEVEL)
            };
        } else {
            self.level = 0;
        }
        if let Some(depth) = self.max_depth {
            self.max_depth = Some(depth.clamp(1, MAX_OVERRIDE_DEPTH));
        }
        self
    }

    /// Effective hierarchy depth limit for this flag state.
    #[must_use]
    pub fn effective_max_depth(self) -> u32 {
        if let Some(override_depth) = self.max_depth {
            return override_depth.clamp(1, MAX_OVERRIDE_DEPTH);
        }
        if !self.enabled {
            return 1;
        }
        match self.level.clamp(1, MAX_COMPLEX_LEVEL) {
            1 => 2,
            2 => 3,
            3 => 4,
            _ => 5,
        }
    }

    /// Recommended concurrent child limit per session for this complex grade.
    #[must_use]
    pub fn effective_max_children(self) -> Option<u32> {
        if !self.enabled {
            return None;
        }
        Some(match self.level.clamp(1, MAX_COMPLEX_LEVEL) {
            1 => 32,
            2 => 64,
            3 => 96,
            _ => 128,
        })
    }

    /// Recommended subagent turn timeout floor in seconds.
    #[must_use]
    pub fn effective_timeout_secs(self) -> Option<u64> {
        if !self.enabled {
            return None;
        }
        Some(match self.level.clamp(1, MAX_COMPLEX_LEVEL) {
            1 => 1800,
            2 => 3600,
            3 => 5400,
            _ => 7200,
        })
    }

    /// Whether root primary sessions should delegate direct file/shell tools in
    /// favor of `organizer` / worker subagents (level >= 2).
    #[must_use]
    pub fn restricts_root_tools(self) -> bool {
        self.enabled && self.level >= 2
    }

    /// Whether this flag state satisfies the organizer complexity gate
    /// (`flags.complex.enabled && flags.complex.level >= ORGANIZER_MIN_COMPLEX_LEVEL`).
    #[must_use]
    pub fn allows_organizer(self) -> bool {
        self.enabled && self.level >= ORGANIZER_MIN_COMPLEX_LEVEL
    }
}

/// Heavy whole-file reading & deep-execution mode flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeavyFlag {
    /// Whether `heavy` subagent workers are enabled for spawning/delegation.
    pub enabled: bool,
    /// Whether unrestricted primary sessions (`Basic` or `Complex Level 1`)
    /// operate in Heavy mode (whole-file reads and extended step budget), and
    /// hint `organizer` to prefer `heavy` workers under `Complex Level >= 2`.
    pub primary: bool,
}

impl Default for HeavyFlag {
    fn default() -> Self {
        Self {
            enabled: true,
            primary: false,
        }
    }
}

/// Direct execution tool access policy for root primary sessions (`depth = 0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RootToolsMode {
    /// All direct read, search, shell, and mutation tools stay available.
    #[default]
    Full,
    /// Read, search, verify, shell, job, and orchestration stay available;
    /// direct mutation tools (`write`, `edit`, `patch`, `symbol_edit`) are denied.
    Readonly,
    /// Pure orchestrator: direct file, search, `code_intel`, shell, lane, and
    /// mutation tools are disabled; only orchestration, context boxes, goals,
    /// skills, digest, key health, and read-only `job` (`status`/`list`/`wait`)
    /// stay available.
    Orchestrator,
}

impl RootToolsMode {
    /// Default root tool mode implied by a complexity flag state.
    #[must_use]
    pub fn for_complex(complex: ComplexFlag) -> Self {
        if !complex.enabled || complex.level <= 1 {
            Self::Full
        } else if complex.level < ORGANIZER_MIN_COMPLEX_LEVEL {
            Self::Readonly
        } else {
            Self::Orchestrator
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Readonly => "readonly",
            Self::Orchestrator => "orchestrator",
        }
    }

    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" | "all" | "direct" => Some(Self::Full),
            "readonly" | "read_only" | "read-only" | "read" => Some(Self::Readonly),
            "orchestrator" | "pure" | "coordinate" | "none" => Some(Self::Orchestrator),
            _ => None,
        }
    }

    #[must_use]
    pub fn restricts_mutations(self) -> bool {
        !matches!(self, Self::Full)
    }

    #[must_use]
    pub fn restricts_all_direct(self) -> bool {
        matches!(self, Self::Orchestrator)
    }
}

/// Optional override controlling whether multi-instance `foreman` conveyor
/// supervisors may be spawned or continued.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForemanFlag {
    /// Explicit override (`None` = auto: disabled at Basic/L0, enabled at L1–L4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl ForemanFlag {
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.enabled.is_none()
    }
}

/// Deserialize an optional nullable patch field so callers can distinguish
/// omitted (`None`), explicit `null` reset (`Some(None)`), and value (`Some(Some(v))`).
#[allow(clippy::option_option)]
fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Effective execution flags resolved from config defaults + session metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFlags {
    pub complex: ComplexFlag,
    pub heavy: HeavyFlag,
    /// Explicit root tool access mode (`None` = auto from `complex.level`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_tools: Option<RootToolsMode>,
    /// Optional `foreman` enablement override (`enabled: None` = auto from `complex.enabled`).
    #[serde(default, skip_serializing_if = "ForemanFlag::is_default")]
    pub foreman: ForemanFlag,
}

/// Partial update accepted by `PUT /api/session/{id}/flags`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionFlagsPatch {
    #[serde(default)]
    pub complex: Option<ComplexFlagPatch>,
    #[serde(default)]
    pub heavy: Option<HeavyFlagPatch>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub root_tools: Option<Option<RootToolsMode>>,
    #[serde(default)]
    pub foreman: Option<ForemanFlagPatch>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ComplexFlagPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub level: Option<u8>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub max_depth: Option<Option<u32>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HeavyFlagPatch {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub primary: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ForemanFlagPatch {
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub enabled: Option<Option<bool>>,
}

impl SessionFlags {
    /// Resolve flags by layering `config.merged()` defaults with session/root
    /// `metadata` (`flags` + legacy `subagentMode` / `maxDepth`).
    #[must_use]
    pub fn resolve(metadata: Option<&Value>, merged_config: &Value) -> Self {
        let mut flags = Self::from_config(merged_config);
        if let Some(meta) = metadata {
            flags.apply_metadata(meta);
        }
        flags.normalized()
    }

    /// Resolve global defaults from a merged config document.
    #[must_use]
    pub fn from_config(merged: &Value) -> Self {
        let mut flags = Self::default();
        if let Some(mode) = merged
            .pointer("/subagents/mode")
            .and_then(Value::as_str)
            .map(str::trim)
        {
            if mode.eq_ignore_ascii_case("complex") {
                flags.complex.enabled = true;
                flags.complex.level = DEFAULT_COMPLEX_LEVEL;
            } else if mode.eq_ignore_ascii_case("basic") {
                flags.complex.enabled = false;
                flags.complex.level = 0;
            }
        }
        if let Some(heavy_default) = merged.pointer("/subagents/heavy").and_then(Value::as_bool) {
            flags.heavy.enabled = heavy_default;
        }
        if let Some(foreman_default) = merged
            .pointer("/subagents/foreman")
            .and_then(Value::as_bool)
        {
            flags.foreman.enabled = Some(foreman_default);
        }
        if let Some(config_flags) = merged.get("flags") {
            flags.apply_flags_object(config_flags);
        }
        flags.normalized()
    }

    /// Resolve flags by layering `config.merged()` defaults with an optional
    /// metadata map (avoids cloning a `Map` into `Value::Object`).
    #[must_use]
    pub fn resolve_map(metadata: Option<&Map<String, Value>>, merged_config: &Value) -> Self {
        let mut flags = Self::from_config(merged_config);
        if let Some(meta) = metadata {
            flags.apply_metadata_map(meta);
        }
        flags.normalized()
    }

    /// Overlay one session metadata object (handles both structured `flags` and
    /// legacy `subagentMode` / `maxDepth` keys).
    pub fn apply_metadata(&mut self, metadata: &Value) {
        if let Some(map) = metadata.as_object() {
            self.apply_metadata_map(map);
        }
    }

    pub fn apply_metadata_map(&mut self, metadata: &Map<String, Value>) {
        let has_structured_complex = metadata
            .get("flags")
            .and_then(|v| v.get("complex"))
            .is_some_and(Value::is_object);
        if !has_structured_complex {
            if let Some(mode) = metadata
                .get("subagentMode")
                .or_else(|| metadata.get("mode"))
                .and_then(Value::as_str)
                .map(str::trim)
            {
                if mode.eq_ignore_ascii_case("complex") {
                    self.complex.enabled = true;
                    if self.complex.level == 0 {
                        self.complex.level = DEFAULT_COMPLEX_LEVEL;
                    }
                } else if mode.eq_ignore_ascii_case("basic") {
                    self.complex.enabled = false;
                    self.complex.level = 0;
                    self.complex.max_depth = None;
                }
            }
            if let Some(depth) = metadata
                .get("maxDepth")
                .or_else(|| metadata.get("max_depth"))
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
            {
                self.complex.max_depth = Some(depth.clamp(1, MAX_OVERRIDE_DEPTH));
            }
        }
        if let Some(flags_obj) = metadata.get("flags") {
            self.apply_flags_object(flags_obj);
        }
        *self = self.normalized();
    }

    fn apply_flags_object(&mut self, flags_obj: &Value) {
        if let Some(complex) = flags_obj.get("complex").and_then(Value::as_object) {
            if let Some(enabled) = complex.get("enabled").and_then(Value::as_bool) {
                let changed = self.complex.enabled != enabled;
                self.complex.enabled = enabled;
                if enabled && self.complex.level == 0 {
                    self.complex.level = DEFAULT_COMPLEX_LEVEL;
                }
                if !enabled || changed {
                    self.complex.max_depth = None;
                }
            }
            if let Some(level) = complex
                .get("level")
                .and_then(Value::as_u64)
                .and_then(|v| u8::try_from(v).ok())
            {
                self.complex.max_depth = None;
                if level == 0 {
                    self.complex.enabled = false;
                    self.complex.level = 0;
                } else {
                    self.complex.enabled = true;
                    self.complex.level = level.clamp(1, MAX_COMPLEX_LEVEL);
                }
            }
            if let Some(raw_depth) = complex.get("maxDepth").or_else(|| complex.get("max_depth")) {
                if raw_depth.is_null() {
                    self.complex.max_depth = None;
                } else if let Some(depth) = raw_depth.as_u64().and_then(|v| u32::try_from(v).ok()) {
                    self.complex.max_depth = Some(depth.clamp(1, MAX_OVERRIDE_DEPTH));
                }
            }
        }
        if let Some(heavy) = flags_obj.get("heavy").and_then(Value::as_object) {
            if let Some(enabled) = heavy.get("enabled").and_then(Value::as_bool) {
                self.heavy.enabled = enabled;
            }
            if let Some(primary) = heavy.get("primary").and_then(Value::as_bool) {
                self.heavy.primary = primary;
            }
        }
        if let Some(raw_root_tools) = flags_obj
            .get("rootTools")
            .or_else(|| flags_obj.get("root_tools"))
        {
            if raw_root_tools.is_null() {
                self.root_tools = None;
            } else if let Some(raw) = raw_root_tools.as_str() {
                let trimmed = raw.trim().to_ascii_lowercase();
                if trimmed == "auto" {
                    self.root_tools = None;
                } else if let Some(mode) = RootToolsMode::parse_str(&trimmed) {
                    self.root_tools = Some(mode);
                }
            }
        }
        if let Some(foreman) = flags_obj.get("foreman").and_then(Value::as_object)
            && let Some(raw_enabled) = foreman.get("enabled")
        {
            if raw_enabled.is_null()
                || raw_enabled
                    .as_str()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("auto"))
            {
                self.foreman.enabled = None;
            } else if let Some(enabled) = raw_enabled.as_bool() {
                self.foreman.enabled = Some(enabled);
            }
        }
    }

    /// Apply an explicit HTTP/UI patch onto this flag state.
    pub fn apply_patch(&mut self, patch: &SessionFlagsPatch) {
        if let Some(complex) = &patch.complex {
            if let Some(enabled) = complex.enabled {
                let changed = self.complex.enabled != enabled;
                self.complex.enabled = enabled;
                if enabled && complex.level.is_none() && self.complex.level == 0 {
                    self.complex.level = DEFAULT_COMPLEX_LEVEL;
                }
                if !enabled || changed {
                    self.complex.max_depth = None;
                }
            }
            if let Some(level) = complex.level {
                if level == 0 {
                    self.complex.enabled = false;
                    self.complex.level = 0;
                    self.complex.max_depth = None;
                } else {
                    self.complex.enabled = true;
                    self.complex.level = level.clamp(1, MAX_COMPLEX_LEVEL);
                    self.complex.max_depth = None;
                }
            }
            if let Some(max_depth) = complex.max_depth {
                self.complex.max_depth = max_depth.map(|d| d.clamp(1, MAX_OVERRIDE_DEPTH));
            }
        }
        if let Some(heavy) = &patch.heavy {
            if let Some(enabled) = heavy.enabled {
                self.heavy.enabled = enabled;
            }
            if let Some(primary) = heavy.primary {
                self.heavy.primary = primary;
            }
        }
        if let Some(root_tools) = patch.root_tools {
            self.root_tools = root_tools;
        }
        if let Some(foreman) = &patch.foreman
            && let Some(enabled) = foreman.enabled
        {
            self.foreman.enabled = enabled;
        }
        *self = self.normalized();
    }

    /// Effective root tool policy (`manual` override if set, else derived from `complex`).
    #[must_use]
    pub fn effective_root_tools(self) -> RootToolsMode {
        self.root_tools
            .unwrap_or_else(|| RootToolsMode::for_complex(self.complex))
    }

    /// Effective `foreman` availability (`manual` override if set, else `complex.enabled`).
    #[must_use]
    pub fn effective_foreman_enabled(self) -> bool {
        self.foreman.enabled.unwrap_or(self.complex.enabled)
    }

    /// Whether the effective root policy restricts any direct root tool (`readonly` or `orchestrator`).
    #[must_use]
    pub fn restricts_root_tools(self) -> bool {
        self.effective_root_tools().restricts_mutations()
    }

    /// Whether primary Heavy whole-file reading is active on root (true in `full` and `readonly`,
    /// false in `orchestrator` where root does not read files directly).
    #[must_use]
    pub fn primary_heavy_active(self) -> bool {
        self.heavy.primary && !self.effective_root_tools().restricts_all_direct()
    }

    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            complex: self.complex.normalized(),
            heavy: self.heavy,
            root_tools: self.root_tools,
            foreman: self.foreman,
        }
    }

    /// Project canonical `flags`, legacy `subagentMode`, and `maxDepth` onto a
    /// session metadata map so all subsystems stay synchronized.
    pub fn write_metadata(&self, metadata: &mut Map<String, Value>) {
        let norm = self.normalized();
        metadata.insert("flags".to_owned(), json!(norm));
        metadata.insert(
            "subagentMode".to_owned(),
            Value::String(if norm.complex.enabled {
                "complex".to_owned()
            } else {
                "basic".to_owned()
            }),
        );
        metadata.insert(
            "maxDepth".to_owned(),
            json!(norm.complex.effective_max_depth()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_config_legacy_and_structured_flags() {
        let config = json!({
            "subagents": { "mode": "complex", "heavy": false },
            "flags": { "heavy": { "primary": true } }
        });
        let base = SessionFlags::resolve(None, &config);
        assert!(base.complex.enabled);
        assert_eq!(base.complex.level, 2);
        assert!(!base.heavy.enabled);
        assert!(base.heavy.primary);

        let override_meta = json!({
            "flags": {
                "complex": { "enabled": true, "level": 4 },
                "heavy": { "enabled": true, "primary": false }
            }
        });
        let resolved = SessionFlags::resolve(Some(&override_meta), &config);
        assert_eq!(resolved.complex.level, 4);
        assert_eq!(resolved.complex.effective_max_depth(), 5);
        assert!(resolved.heavy.enabled);
        assert!(!resolved.heavy.primary);
    }

    #[test]
    fn patch_syncs_legacy_metadata_and_clears_stale_max_depth() {
        let mut flags = SessionFlags::default();
        flags.complex.max_depth = Some(7);
        flags.apply_patch(&SessionFlagsPatch {
            complex: Some(ComplexFlagPatch {
                enabled: Some(true),
                level: Some(3),
                max_depth: None,
            }),
            heavy: Some(HeavyFlagPatch {
                enabled: Some(true),
                primary: Some(true),
            }),
            ..SessionFlagsPatch::default()
        });
        assert_eq!(flags.complex.effective_max_depth(), 4);
        let mut meta = Map::new();
        flags.write_metadata(&mut meta);
        assert_eq!(meta["subagentMode"], "complex");
        assert_eq!(meta["maxDepth"], 4);
        assert_eq!(meta["flags"]["complex"]["level"], 3);
        assert_eq!(meta["flags"]["heavy"]["primary"], true);
        assert!(meta["flags"].get("rootTools").is_none());
        assert!(meta["flags"].get("foreman").is_none());
    }

    #[test]
    fn basic_metadata_does_not_poison_complex_transition_or_child_level() {
        // Simulates root session persisted with `/basic` (which writes legacy `maxDepth: 1`
        // alongside `flags.complex.enabled = false`).
        let mut basic_flags = SessionFlags::default();
        basic_flags.apply_patch(&SessionFlagsPatch {
            complex: Some(ComplexFlagPatch {
                enabled: Some(false),
                level: Some(0),
                max_depth: None,
            }),
            ..SessionFlagsPatch::default()
        });
        let mut root_meta = Map::new();
        basic_flags.write_metadata(&mut root_meta);
        assert_eq!(root_meta["maxDepth"], 1);

        // 1. Stale legacy `maxDepth: 1` on the same metadata map must not override
        //    a structured `flags.complex` upgrade.
        let mut upgraded_meta = root_meta.clone();
        upgraded_meta.insert(
            "flags".to_owned(),
            json!({ "complex": { "enabled": true, "level": 3 } }),
        );
        let upgraded = SessionFlags::resolve_map(Some(&upgraded_meta), &json!({}));
        assert!(upgraded.complex.enabled);
        assert_eq!(upgraded.complex.level, 3);
        assert_eq!(upgraded.complex.effective_max_depth(), 4);

        // 2. Layering a child `flags.complex` override over root's `/basic` metadata
        //    must likewise yield Level 3 depth (4), never 1.
        let mut layered = SessionFlags::from_config(&json!({}));
        layered.apply_metadata_map(&root_meta);
        layered.apply_metadata(&json!({
            "flags": { "complex": { "enabled": true, "level": 3 } }
        }));
        assert_eq!(layered.complex.effective_max_depth(), 4);
    }

    #[test]
    fn organizer_gate_requires_enabled_complex_level_four() {
        let mut flags = ComplexFlag::default();
        assert!(!flags.allows_organizer());
        flags.enabled = true;
        flags.level = 3;
        assert!(!flags.allows_organizer());
        flags.level = ORGANIZER_MIN_COMPLEX_LEVEL;
        assert!(flags.allows_organizer());
        flags.enabled = false;
        assert!(!flags.allows_organizer());
    }

    #[test]
    fn root_tools_and_foreman_auto_defaults_sticky_overrides_and_null_reset() {
        let mut flags = SessionFlags::default();
        assert_eq!(flags.effective_root_tools(), RootToolsMode::Full);
        assert!(!flags.effective_foreman_enabled());
        assert!(!flags.restricts_root_tools());

        // L1: full tools, foreman auto-enabled for complex workflow.
        flags.apply_patch(&serde_json::from_value(json!({ "complex": { "level": 1 } })).unwrap());
        assert_eq!(flags.effective_root_tools(), RootToolsMode::Full);
        assert!(flags.effective_foreman_enabled());

        // L2-L3: readonly, foreman enabled.
        flags.apply_patch(&serde_json::from_value(json!({ "complex": { "level": 3 } })).unwrap());
        assert_eq!(flags.effective_root_tools(), RootToolsMode::Readonly);
        assert!(flags.restricts_root_tools());
        assert!(flags.effective_foreman_enabled());

        // L4: pure orchestrator, foreman enabled, primary heavy inactive on root.
        flags.apply_patch(
            &serde_json::from_value(json!({
                "complex": { "level": 4 },
                "heavy": { "primary": true }
            }))
            .unwrap(),
        );
        assert_eq!(flags.effective_root_tools(), RootToolsMode::Orchestrator);
        assert!(flags.effective_foreman_enabled());
        assert!(!flags.primary_heavy_active());

        // Explicit manual overrides stick across level changes.
        flags.apply_patch(
            &serde_json::from_value(json!({
                "rootTools": "readonly",
                "foreman": { "enabled": false }
            }))
            .unwrap(),
        );
        assert_eq!(flags.root_tools, Some(RootToolsMode::Readonly));
        assert_eq!(flags.foreman.enabled, Some(false));
        assert!(flags.primary_heavy_active());
        flags.apply_patch(&serde_json::from_value(json!({ "complex": { "level": 1 } })).unwrap());
        assert_eq!(flags.effective_root_tools(), RootToolsMode::Readonly);
        assert!(!flags.effective_foreman_enabled());

        // Omitted patch fields preserve overrides; explicit JSON `null` resets to auto.
        flags.apply_patch(
            &serde_json::from_value(json!({ "heavy": { "primary": false } })).unwrap(),
        );
        assert_eq!(flags.root_tools, Some(RootToolsMode::Readonly));
        assert_eq!(flags.foreman.enabled, Some(false));
        flags.apply_patch(
            &serde_json::from_value(json!({
                "rootTools": null,
                "foreman": { "enabled": null }
            }))
            .unwrap(),
        );
        assert_eq!(flags.root_tools, None);
        assert_eq!(flags.foreman.enabled, None);
        assert_eq!(flags.effective_root_tools(), RootToolsMode::Full);
        assert!(flags.effective_foreman_enabled());
        let serialized = serde_json::to_value(flags).unwrap();
        assert!(serialized.get("rootTools").is_none());
        assert!(serialized.get("foreman").is_none());
        assert!(!serialized.to_string().contains("null"));

        // Config defaults layer cleanly.
        let cfg = json!({
            "subagents": { "foreman": false },
            "flags": { "rootTools": "orchestrator" }
        });
        let from_cfg = SessionFlags::from_config(&cfg);
        assert_eq!(from_cfg.effective_root_tools(), RootToolsMode::Orchestrator);
        assert!(!from_cfg.effective_foreman_enabled());
    }
}
