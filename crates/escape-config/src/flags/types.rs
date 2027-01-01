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
