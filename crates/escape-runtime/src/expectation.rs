//! The mandatory tool-call expectation contract.
//!
//! Every tool schema gets an `expectation` property before the provider
//! request; the dispatcher strips it before executing the tool. The observer
//! receives only these fields (never arguments or output).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// Maximum `why` length in characters.
pub const MAX_WHY: usize = 160;
/// Upper bound for both clocks.
pub const MAX_SECONDS: u32 = 3600;
/// The observer must not intervene before the agent's own expectation plus a
/// two-second grace.
pub const GRACE_SECONDS: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expectation {
    /// One sentence: action + expected outcome. Never contains secrets.
    pub why: String,
    /// Agent's own estimate of how long the call should take.
    pub expect_seconds: u32,
    /// Observer deadline; must be `expect_seconds + 2` or later.
    pub intervene_after_seconds: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExpectationError {
    #[error("expectation.why is empty or longer than {MAX_WHY} characters")]
    Why,
    #[error("expectation.expect_seconds must be between 1 and {MAX_SECONDS}")]
    Expect,
    #[error("expectation must be an object with why/expect_seconds/intervene_after_seconds")]
    Shape,
}

impl Expectation {
    /// Validate and normalize. Correctable problems (too-short intervene
    /// window, out-of-range clocks) are fixed rather than rejected; only a
    /// missing/empty/oversized `why` and a non-object shape are errors.
    pub fn normalize(mut self) -> Result<Self, ExpectationError> {
        if self.why.trim().is_empty() || self.why.chars().count() > MAX_WHY {
            return Err(ExpectationError::Why);
        }
        if self.expect_seconds == 0 {
            return Err(ExpectationError::Expect);
        }
        self.expect_seconds = self.expect_seconds.min(MAX_SECONDS);
        self.intervene_after_seconds = self
            .intervene_after_seconds
            .max(self.expect_seconds.saturating_add(GRACE_SECONDS))
            .min(MAX_SECONDS);
        Ok(self)
    }

    /// Defaults by tool class when a provider omits the field entirely.
    #[must_use]
    pub fn derived(tool: &str) -> Self {
        // Invariant: `intervene_after_seconds` must be at least the tool's own
        // maximum blocking duration (including post-edit LSP/radar and 60s
        // workspace search timeouts) plus grace, so legitimate work never looks
        // overdue.
        let (expect, grace, why) = match tool {
            "read" | "lsp" | "lsp_diagnostics" | "digest" | "box_list" | "box_read"
            | "box_search" => (15, 10, "inspect the workspace and return a compact result"),
            "glob" | "grep" => (
                60,
                15,
                "search the workspace (up to SEARCH_TIMEOUT=60s) and return matches",
            ),
            "code_intel" | "code_map" => (
                45,
                15,
                "inspect code structure via code_intel and return a compact result",
            ),
            // Blocking wait-class tools: `roster`'s `wait_seconds` is capped at
            // MAX_ROSTER_WAIT_SECONDS = 900, so the derived window must cover it.
            "roster" => (
                900,
                GRACE_SECONDS,
                "wait for a running child to settle or a peer message before returning",
            ),
            "skill" | "skill_lint" => (15, 10, "inspect a skill and return its content"),
            "write" | "edit" | "patch" | "symbol_edit" => (
                45,
                15,
                "apply a file edit and attach post-edit LSP/radar intelligence",
            ),
            "box_write" | "box_edit" | "box_meta" | "box_delete" => {
                (20, 10, "apply a deterministic context box change")
            }
            "skill_write" => (30, 10, "persist a skill change on disk"),
            "goal_set" | "goal_update" | "goal_complete" | "goal_status" => {
                (30, 10, "read or update the session goal state")
            }
            "job" | "lane" => (
                600,
                30,
                "queue, schedule, supervise, or inspect conveyor jobs",
            ),
            "shell" => (300, 30, "run a command and return its result"),
            "subagent" | "subagent_model" | "talk" | "session_write" => {
                (600, 30, "delegate work and wait for a result")
            }
            "webfetch" => (120, 15, "fetch external web content"),
            "websearch" | "google_search" => (60, 15, "search external information"),
            _ => (60, 15, "run the tool and return a result"),
        };
        Self {
            why: why.to_owned(),
            expect_seconds: expect,
            intervene_after_seconds: expect.saturating_add(grace).min(MAX_SECONDS),
        }
    }
}

/// Add the `expectation` property and mark it required.
///
/// The input schema is expected to be an object schema (as all function
/// schemas are). Existing `properties` are preserved; `additionalProperties`
/// is left untouched (many MCP schemas set it to false and still accept the
/// extra key because we strip it before dispatch).
pub fn inject(schema: &mut Value) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    let properties = object
        .entry("properties")
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(properties) = properties.as_object_mut() {
        properties.insert(
            "expectation".to_owned(),
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["why", "expect_seconds", "intervene_after_seconds"],
                "properties": {
                    "why": {
                        "type": "string",
                        "maxLength": MAX_WHY,
                        "description": "One sentence: the action and the expected outcome."
                    },
                    "expect_seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_SECONDS,
                        "description": "How long you expect this call to take."
                    },
                    "intervene_after_seconds": {
                        "type": "integer",
                        "minimum": 3,
                        "maximum": MAX_SECONDS,
                        "description": "When the observer may intervene; must exceed expect_seconds."
                    }
                }
            }),
        );
    }
    let required = object
        .entry("required")
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(required) = required.as_array_mut()
        && !required.iter().any(|value| value == "expectation")
    {
        required.push(Value::String("expectation".to_owned()));
    }
}

fn parse_u32(value: &Value) -> Option<u32> {
    if let Some(n) = value.as_u64() {
        return u32::try_from(n).ok();
    }
    if let Some(s) = value.as_str() {
        return s.trim().parse::<u32>().ok();
    }
    None
}

/// Remove and validate the expectation from a tool input.
///
/// Returns the derived expectation when the model omitted the field, or parses
/// leniently if the model sent string numbers or root-level expectation clocks.
pub fn extract(input: &mut Value, tool: &str) -> Result<Expectation, ExpectationError> {
    let Some(object) = input.as_object_mut() else {
        return Ok(Expectation::derived(tool));
    };

    // Clean up any stray top-level clocks models sometimes place at root.
    let top_expect = object.remove("expect_seconds").and_then(|v| parse_u32(&v));
    let top_intervene = object
        .remove("intervene_after_seconds")
        .and_then(|v| parse_u32(&v));

    let derived = derived_for_input(tool, object);

    let Some(raw) = object.remove("expectation") else {
        if top_expect.is_some() || top_intervene.is_some() {
            let mut exp = derived;
            if let Some(e) = top_expect {
                exp.expect_seconds = e;
            }
            if let Some(i) = top_intervene {
                exp.intervene_after_seconds = i;
            }
            return Ok(apply_input_timeout_floor(exp.normalize()?, tool, object));
        }
        return Ok(derived);
    };

    if let Some(why_str) = raw.as_str() {
        let mut exp = derived;
        let trimmed = why_str.trim();
        if !trimmed.is_empty() {
            exp.why = trimmed.chars().take(MAX_WHY).collect();
        }
        if let Some(e) = top_expect {
            exp.expect_seconds = e;
        }
        if let Some(i) = top_intervene {
            exp.intervene_after_seconds = i;
        }
        return Ok(apply_input_timeout_floor(exp.normalize()?, tool, object));
    }

    if raw.is_null() || raw.is_boolean() {
        let mut exp = derived;
        if let Some(e) = top_expect {
            exp.expect_seconds = e;
        }
        if let Some(i) = top_intervene {
            exp.intervene_after_seconds = i;
        }
        return Ok(apply_input_timeout_floor(exp.normalize()?, tool, object));
    }

    if let Some(map) = raw.as_object() {
        let mut exp = derived;
        if let Some(why_val) = map.get("why").and_then(Value::as_str) {
            if why_val.trim().is_empty() {
                return Err(ExpectationError::Why);
            }
            exp.why = why_val.trim().chars().take(MAX_WHY).collect();
        }
        if let Some(e) = map.get("expect_seconds").and_then(parse_u32).or(top_expect) {
            exp.expect_seconds = e;
        }
        if let Some(i) = map
            .get("intervene_after_seconds")
            .and_then(parse_u32)
            .or(top_intervene)
        {
            exp.intervene_after_seconds = i;
        }
        return Ok(apply_input_timeout_floor(exp.normalize()?, tool, object));
    }

    match serde_json::from_value::<Expectation>(raw) {
        Ok(exp) => Ok(apply_input_timeout_floor(exp.normalize()?, tool, object)),
        Err(_) => Ok(derived),
    }
}

/// Derive a default expectation informed by explicit tool timeout arguments
/// (e.g. `shell(timeout=1800000)` -> 1800s instead of 300s).
fn derived_for_input(tool: &str, input: &Map<String, Value>) -> Expectation {
    let base = Expectation::derived(tool);
    apply_input_timeout_floor(base, tool, input)
}

/// Floor the expectation clocks when the caller explicitly passed a longer
/// blocking duration (`shell.timeout` in ms, `job.timeout_ms` in ms, or
/// `roster.wait_seconds` in s), so a legitimate 30-minute build does not look
/// overdue at 5 minutes.
fn apply_input_timeout_floor(
    mut exp: Expectation,
    tool: &str,
    input: &Map<String, Value>,
) -> Expectation {
    let explicit_secs = match tool {
        "shell" | "bash" => input
            .get("timeout")
            .and_then(Value::as_u64)
            .filter(|ms| *ms >= 1_000)
            .map(|ms| u32::try_from(ms.div_ceil(1_000)).unwrap_or(MAX_SECONDS)),
        "job" | "lane" => input
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .filter(|ms| *ms >= 1_000)
            .map(|ms| u32::try_from(ms.div_ceil(1_000)).unwrap_or(MAX_SECONDS)),
        "roster" => input
            .get("wait_seconds")
            .and_then(Value::as_u64)
            .filter(|secs| *secs > 0)
            .map(|secs| u32::try_from(secs).unwrap_or(MAX_SECONDS)),
        _ => None,
    };
    if let Some(secs) = explicit_secs {
        let clamped = secs.min(MAX_SECONDS);
        if clamped > exp.expect_seconds {
            exp.expect_seconds = clamped;
        }
        let min_intervene = clamped.saturating_add(15).min(MAX_SECONDS);
        if min_intervene > exp.intervene_after_seconds {
            exp.intervene_after_seconds = min_intervene;
        }
    }
    exp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injects_required_property_and_preserves_existing() {
        let mut schema = json!({
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"],
            "additionalProperties": false
        });
        inject(&mut schema);
        assert_eq!(schema["required"], json!(["path", "expectation"]));
        assert!(schema["properties"]["path"].is_object());
        assert_eq!(
            schema["properties"]["expectation"]["required"],
            json!(["why", "expect_seconds", "intervene_after_seconds"])
        );
        assert_eq!(schema["additionalProperties"], false);
    }

    #[test]
    fn injection_is_idempotent() {
        let mut schema = json!({"type": "object"});
        inject(&mut schema);
        inject(&mut schema);
        assert_eq!(
            schema["required"].as_array().unwrap().len(),
            1,
            "expectation must appear once"
        );
    }

    #[test]
    fn extract_strips_and_normalizes() {
        let mut input = json!({
            "path": "a.rs",
            "expectation": {"why": "read a file", "expect_seconds": 5, "intervene_after_seconds": 6}
        });
        let expectation = extract(&mut input, "read").unwrap();
        assert_eq!(expectation.expect_seconds, 5);
        assert_eq!(expectation.intervene_after_seconds, 7, "grace is enforced");
        assert!(input.get("expectation").is_none());
        assert_eq!(input["path"], "a.rs");
    }

    #[test]
    fn missing_expectation_uses_tool_class_default() {
        let mut input = json!({"command": "cargo test"});
        let expectation = extract(&mut input, "shell").unwrap();
        assert_eq!(expectation.expect_seconds, 300);
        assert!(expectation.intervene_after_seconds > 300);
    }

    #[test]
    fn invalid_why_is_rejected() {
        let mut input = json!({
            "expectation": {"why": "  ", "expect_seconds": 1, "intervene_after_seconds": 3}
        });
        assert_eq!(extract(&mut input, "read"), Err(ExpectationError::Why));
    }

    #[test]
    fn clocks_are_clamped() {
        let mut input = json!({
            "expectation": {"why": "wait", "expect_seconds": 99_999, "intervene_after_seconds": 99_999}
        });
        let expectation = extract(&mut input, "shell").unwrap();
        assert_eq!(expectation.expect_seconds, MAX_SECONDS);
        assert_eq!(expectation.intervene_after_seconds, MAX_SECONDS);
    }

    #[test]
    fn derived_table_matches_the_documented_classes() {
        assert_eq!(Expectation::derived("read").expect_seconds, 15);
        assert_eq!(Expectation::derived("grep").expect_seconds, 60);
        assert_eq!(Expectation::derived("glob").expect_seconds, 60);
        assert_eq!(Expectation::derived("code_intel").expect_seconds, 45);
        assert_eq!(Expectation::derived("code_map").expect_seconds, 45);
        assert_eq!(Expectation::derived("edit").expect_seconds, 45);
        assert_eq!(Expectation::derived("shell").expect_seconds, 300);
        assert_eq!(Expectation::derived("subagent").expect_seconds, 600);
        assert_eq!(Expectation::derived("webfetch").expect_seconds, 120);
        assert_eq!(Expectation::derived("websearch").expect_seconds, 60);
        assert_eq!(Expectation::derived("mcp_github_search").expect_seconds, 60);
        assert_eq!(Expectation::derived("goal_set").expect_seconds, 30);
        assert_eq!(Expectation::derived("goal_complete").expect_seconds, 30);
        assert_eq!(Expectation::derived("skill").expect_seconds, 15);
        assert_eq!(Expectation::derived("skill_lint").expect_seconds, 15);
        assert_eq!(Expectation::derived("skill_write").expect_seconds, 30);
        assert_eq!(Expectation::derived("job").expect_seconds, 600);
        assert_eq!(Expectation::derived("lane").expect_seconds, 600);
    }

    #[test]
    fn shell_explicit_timeout_floors_expectation_clocks() {
        let mut input = json!({
            "command": "bash scripts/build.sh",
            "timeout": 1_800_000
        });
        let exp = extract(&mut input, "shell").unwrap();
        assert_eq!(exp.expect_seconds, 1800);
        assert_eq!(exp.intervene_after_seconds, 1815);
    }

    /// A blocking wait must never be derived below the tool's own maximum wait.
    #[test]
    fn roster_derived_window_covers_its_maximum_wait() {
        let derived = Expectation::derived("roster");
        assert_eq!(derived.expect_seconds, 900);
        assert_eq!(derived.intervene_after_seconds, 902);
        assert_eq!(
            derived.why,
            "wait for a running child to settle or a peer message before returning"
        );
    }

    /// The invariant behind the derived table: the intervention deadline is at
    /// least the tool's own maximum blocking duration plus the grace, otherwise
    /// a wait the tool was allowed to perform is reported as a hang.
    #[test]
    fn wait_style_tools_cover_their_maximum_blocking_duration() {
        // (tool, maximum blocking seconds the tool itself accepts by default)
        // `roster`: MAX_ROSTER_WAIT_SECONDS = 900.
        // `lane`: DEFAULT_TIMEOUT_MS = 300_000 and the derived class is 600.
        // Deviations, left as-is on purpose: `shell` accepts `timeout: 0`
        // (unbounded) and `subagent` can run 3600 s under `/complex`; while a
        // direct child is busy the observer exempts the strip instead of
        // cancelling it, so those two stay soft bounds.
        let wait_style = [("roster", 900_u32), ("job", 300_u32), ("lane", 300_u32)];
        for (tool, max_blocking) in wait_style {
            let derived = Expectation::derived(tool);
            assert!(
                derived.intervene_after_seconds >= max_blocking.saturating_add(GRACE_SECONDS),
                "{tool}: derived intervene {} must be >= max blocking {max_blocking} + {GRACE_SECONDS}",
                derived.intervene_after_seconds
            );
        }
    }

    #[test]
    fn extract_leniently_parses_strings_and_top_level_clocks() {
        // String numbers in expectation object
        let mut input1 = json!({
            "command": "uptime",
            "expectation": {
                "why": "check load",
                "expect_seconds": "2",
                "intervene_after_seconds": "10"
            }
        });
        let exp1 = extract(&mut input1, "shell").unwrap();
        assert_eq!(exp1.expect_seconds, 2);
        assert_eq!(exp1.intervene_after_seconds, 10);
        assert_eq!(exp1.why, "check load");

        // Top-level clocks and null expectation
        let mut input2 = json!({
            "command": "cat /proc/loadavg",
            "expect_seconds": "2",
            "intervene_after_seconds": "10",
            "expectation": null
        });
        let exp2 = extract(&mut input2, "shell").unwrap();
        assert_eq!(exp2.expect_seconds, 2);
        assert_eq!(exp2.intervene_after_seconds, 10);
        assert_eq!(exp2.why, "run a command and return its result");
        assert!(input2.get("expect_seconds").is_none());
        assert!(input2.get("intervene_after_seconds").is_none());
        assert!(input2.get("expectation").is_none());
        assert_eq!(input2["command"], "cat /proc/loadavg");

        // String expectation
        let mut input3 = json!({
            "path": "test.txt",
            "expectation": "read the config file"
        });
        let exp3 = extract(&mut input3, "read").unwrap();
        assert_eq!(exp3.why, "read the config file");
        assert_eq!(exp3.expect_seconds, 15);
    }
}
