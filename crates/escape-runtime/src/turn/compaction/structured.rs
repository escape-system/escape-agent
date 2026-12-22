//! Lenient structured JSON compaction summary parser and markdown renderer.
//!
//! Models may emit either a raw JSON object or a fenced ```` ```json ```` block
//! (optionally preceded by a legacy `<analysis>...</analysis>` scratchpad).
//! Parsing is brace-balanced and never repairs truncated JSON, so parse failure
//! or truncation falls back losslessly to the raw response text.
//!
//! Durable `<mission-state>` is owned strictly by the mission ledger and is
//! never read from or overwritten by fields in a [`StructuredSummary`].

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

/// Structured output of a compaction summary model call.
///
/// Fields deserialize leniently — omitted fields default to empty, and objects,
/// arrays, or numbers where strings were requested are coerced to strings so a
/// single enriched field never discards an otherwise valid summary.
///
/// Unknown top-level fields (including any model-hallucinated `mission_state`)
/// are kept in [`Self::extra`], ignored when deciding emptiness, and ignored by
/// [`Self::render`] so the durable ledger's `<mission-state>` stays
/// authoritative.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StructuredSummary {
    #[serde(default, deserialize_with = "lenient_string_list")]
    pub user_intent: Vec<String>,
    #[serde(default, deserialize_with = "lenient_string_list")]
    pub technical_concepts: Vec<String>,
    #[serde(default, deserialize_with = "lenient_file_list")]
    pub files: Vec<FileActivity>,
    #[serde(default, deserialize_with = "lenient_string_list")]
    pub errors_and_fixes: Vec<String>,
    #[serde(default, deserialize_with = "lenient_string_list")]
    pub problem_solving: Vec<String>,
    #[serde(default, deserialize_with = "lenient_string_list")]
    pub user_messages: Vec<String>,
    #[serde(default, deserialize_with = "lenient_string_list")]
    pub pending_tasks: Vec<String>,
    #[serde(default, deserialize_with = "lenient_string_opt")]
    pub current_work: Option<String>,
    #[serde(default, deserialize_with = "lenient_string_opt")]
    pub next_step: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// One file touched or inspected during the compacted session segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileActivity {
    #[serde(default, deserialize_with = "lenient_string")]
    pub path: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub summary: String,
    #[serde(default, deserialize_with = "lenient_string_opt")]
    pub key_code: Option<String>,
}

fn stringify_lenient(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        serde_json::Value::Object(map) => map
            .iter()
            .map(|(k, v)| format!("{k}: {}", stringify_lenient(v)))
            .collect::<Vec<_>>()
            .join("; "),
        serde_json::Value::Array(items) => items
            .iter()
            .map(stringify_lenient)
            .collect::<Vec<_>>()
            .join("; "),
        other => other.to_string(),
    }
}

fn lenient_string_list<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::Array(items) => items.iter().map(stringify_lenient).collect(),
        serde_json::Value::Null => Vec::new(),
        other => vec![stringify_lenient(&other)],
    })
}

fn lenient_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(stringify_lenient(&value))
}

fn lenient_string_opt<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::Null => None,
        other => Some(stringify_lenient(&other)),
    })
}

fn lenient_file_list<'de, D>(deserializer: D) -> Result<Vec<FileActivity>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    let items = match value {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Null => return Ok(Vec::new()),
        other => vec![other],
    };
    Ok(items
        .into_iter()
        .filter_map(|item| match item {
            serde_json::Value::Object(_) => serde_json::from_value(item).ok(),
            other => {
                let path = stringify_lenient(&other);
                (!path.trim().is_empty()).then_some(FileActivity {
                    path,
                    summary: String::new(),
                    key_code: None,
                })
            }
        })
        .collect())
}

impl StructuredSummary {
    /// Parses a structured summary from `response_text`.
    ///
    /// Returns `None` when no anchored, brace-balanced, non-empty JSON summary
    /// is present so callers can keep the raw response text losslessly.
    #[must_use]
    pub fn parse(response_text: &str) -> Option<Self> {
        json_candidates(response_text).into_iter().find_map(|cand| {
            let value: serde_json::Value = serde_json::from_str(cand).ok()?;
            if !value.is_object() {
                return None;
            }
            let mut summary: Self = serde_json::from_value(value).ok()?;
            summary.normalize();
            (!summary.is_empty()).then_some(summary)
        })
    }

    /// Renders populated sections as clean markdown.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        push_list_section(&mut out, "User Intent", &self.user_intent);
        push_list_section(&mut out, "Technical Concepts", &self.technical_concepts);
        if !self.files.is_empty() {
            push_heading(&mut out, "Files");
            for file in &self.files {
                let title = if file.path.trim().is_empty() {
                    "(unnamed file)"
                } else {
                    file.path.trim()
                };
                let _ = writeln!(out, "### {title}");
                if !file.summary.trim().is_empty() {
                    let _ = writeln!(out, "{}", file.summary.trim());
                }
                if let Some(code) = file
                    .key_code
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let fence = code_fence_for(code);
                    let _ = writeln!(out, "\n{fence}\n{code}\n{fence}");
                }
                out.push('\n');
            }
        }
        push_list_section(&mut out, "Errors + Fixes", &self.errors_and_fixes);
        push_list_section(&mut out, "Problem Solving", &self.problem_solving);
        push_list_section(&mut out, "User Messages", &self.user_messages);
        push_list_section(&mut out, "Pending Tasks", &self.pending_tasks);
        push_text_section(&mut out, "Current Work", self.current_work.as_deref());
        push_text_section(&mut out, "Next Step", self.next_step.as_deref());
        out.trim_end().to_owned()
    }

    fn normalize(&mut self) {
        fn blank(s: &str) -> bool {
            s.trim().is_empty()
        }
        for list in [
            &mut self.user_intent,
            &mut self.technical_concepts,
            &mut self.errors_and_fixes,
            &mut self.problem_solving,
            &mut self.user_messages,
            &mut self.pending_tasks,
        ] {
            list.retain(|s| !blank(s));
        }
        for file in &mut self.files {
            if file.key_code.as_deref().is_some_and(blank) {
                file.key_code = None;
            }
        }
        self.files
            .retain(|f| !blank(&f.path) || !blank(&f.summary) || f.key_code.is_some());
        if self.current_work.as_deref().is_some_and(blank) {
            self.current_work = None;
        }
        if self.next_step.as_deref().is_some_and(blank) {
            self.next_step = None;
        }
    }

    fn is_empty(&self) -> bool {
        self.user_intent.is_empty()
            && self.technical_concepts.is_empty()
            && self.files.is_empty()
            && self.errors_and_fixes.is_empty()
            && self.problem_solving.is_empty()
            && self.user_messages.is_empty()
            && self.pending_tasks.is_empty()
            && self.current_work.is_none()
            && self.next_step.is_none()
    }
}

/// Parses `response_text` as a [`StructuredSummary`] and renders markdown when
/// usable, or returns `response_text` verbatim as a lossless fallback.
#[must_use]
pub fn format_summary_or_raw(response_text: &str) -> String {
    match StructuredSummary::parse(response_text) {
        Some(summary) => {
            let rendered = summary.render();
            if rendered.trim().is_empty() {
                response_text.to_owned()
            } else {
                rendered
            }
        }
        None => response_text.to_owned(),
    }
}

fn push_heading(out: &mut String, title: &str) {
    if !out.is_empty() && !out.ends_with("\n\n") {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
    }
    let _ = writeln!(out, "## {title}");
}

fn push_list_section(out: &mut String, title: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    push_heading(out, title);
    for item in items {
        let _ = writeln!(out, "- {}", item.trim());
    }
}

fn push_text_section(out: &mut String, title: &str, text: Option<&str>) {
    let Some(text) = text.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    push_heading(out, title);
    let _ = writeln!(out, "{text}");
}

fn code_fence_for(content: &str) -> String {
    let mut max_run = 0usize;
    let mut run = 0usize;
    for ch in content.chars() {
        if ch == '`' {
            run += 1;
            max_run = max_run.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat(max_run.max(2) + 1)
}

/// Candidate JSON documents in `text`, ordered last `</analysis>` terminator
/// first, then from offset 0. Only candidates that sit directly at their marker,
/// brace-balance cleanly, and account for every later `</analysis>` occurrence
/// are accepted — preventing scratchpad examples or quoted prose snippets from
/// shadowing the real summary or eroding the lossless fallback.
fn json_candidates(text: &str) -> Vec<&str> {
    const TERMINATOR: &str = "</analysis>";

    let cuts: Vec<usize> = std::iter::once(0)
        .chain(
            text.match_indices(TERMINATOR)
                .map(|(idx, _)| idx + TERMINATOR.len()),
        )
        .collect();

    let mut candidates = Vec::new();
    for &cut in cuts.iter().rev() {
        let tail = &text[cut..];
        let later_terminators = tail.matches(TERMINATOR).count();
        candidates.extend(
            fenced_json_blocks(tail)
                .chain(leading_object(tail))
                .filter(|candidate| candidate.matches(TERMINATOR).count() == later_terminators),
        );
    }
    candidates.extend(leading_object(text));
    candidates.dedup();
    candidates
}

fn fenced_json_blocks(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("```json")
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter_map(|(idx, marker)| leading_object(&text[idx + marker.len()..]))
}

fn leading_object(text: &str) -> Option<&str> {
    let text = text.trim_start();
    if !text.starts_with('{') {
        return None;
    }

    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    for (idx, ch) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[..=idx]);
                }
            }
            _ => {}
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL_RESPONSE: &str = r#"<analysis>
The user asked to fix a bug in parser.rs. I traced it to an off-by-one
in {brace handling} and patched it.
</analysis>

```json
{
  "user_intent": ["Fix the parser bug", "Add a regression test"],
  "technical_concepts": ["off-by-one", "tokenizer"],
  "files": [
    {"path": "src/parser.rs", "summary": "Fixed off-by-one in scan loop", "key_code": "fn scan(&mut self) { .. }"}
  ],
  "errors_and_fixes": ["Panic on empty input, fixed with early return"],
  "problem_solving": ["Root-caused via failing unit test"],
  "user_messages": ["fix the parser bug", "add a test"],
  "pending_tasks": ["Add a regression test"],
  "current_work": "Writing the regression test in tests/parser.rs",
  "next_step": "Finish the regression test",
  "mission_state": {"override": "must-be-ignored"}
}
```"#;

    #[test]
    fn parses_fenced_json_after_analysis_and_ignores_mission_state_extra() {
        let summary = StructuredSummary::parse(FULL_RESPONSE).expect("should parse");
        assert_eq!(
            summary.user_intent,
            vec!["Fix the parser bug", "Add a regression test"]
        );
        assert_eq!(summary.files.len(), 1);
        assert_eq!(summary.files[0].path, "src/parser.rs");
        assert!(summary.extra.contains_key("mission_state"));

        let rendered = summary.render();
        assert!(rendered.contains("## User Intent"));
        assert!(rendered.contains("- Fix the parser bug"));
        assert!(rendered.contains("### src/parser.rs"));
        assert!(rendered.contains("fn scan(&mut self) { .. }"));
        assert!(rendered.contains("## Next Step"));
        assert!(!rendered.contains("must-be-ignored"));
        assert!(!rendered.contains("mission_state"));
    }

    #[test]
    fn parses_fenced_json_without_analysis() {
        let response = FULL_RESPONSE
            .split_once("</analysis>")
            .map(|(_, rest)| rest.trim_start())
            .expect("fixture has analysis terminator");
        let summary = StructuredSummary::parse(response).expect("should parse");
        assert_eq!(
            summary.next_step.as_deref(),
            Some("Finish the regression test")
        );
    }

    #[test]
    fn unusable_and_truncated_responses_fall_back_to_raw_text() {
        for text in [
            "Here is a plain markdown summary.\n## Objective\nShip wave 1.",
            "{}",
            r#"{"notes": "unknown fields alone are not a summary"}"#,
            r#"{"current_work": ""}"#,
            r#"{"files": [{}], "user_intent": [" "]}"#,
            "```json\n{\"user_intent\": [\"Fix the bug\"], \"pending_tasks\": [\"Write tests\"",
            r#"Prose mentioning {"current_work": "migrate parser"} inline."#,
            "<analysis>\n```json\n{\"user_intent\": [\"example only\"]}\n```\n</analysis>\nFailed to summarize.",
            "<analysis>\nQuoted </analysis>:\n```json\n{\"user_intent\": [\"example only\"]}\n```\n</analysis>\nFailed.",
        ] {
            assert!(
                StructuredSummary::parse(text).is_none(),
                "expected raw-text fallback for: {text}"
            );
            assert_eq!(format_summary_or_raw(text), text);
        }
    }

    #[test]
    fn embedded_fences_and_quoted_analysis_terminator_do_not_break_extraction() {
        let quoted_fence = "```json\n{\"user_intent\": [\"Document config\"], \"files\": [{\"path\": \"docs/config.md\", \"summary\": \"Examples\", \"key_code\": \"```json\\n{\\\"retries\\\": 3}\\n```\"}]}\n```";
        let summary = StructuredSummary::parse(quoted_fence).expect("should parse");
        assert_eq!(
            summary.files[0].key_code.as_deref(),
            Some("```json\n{\"retries\": 3}\n```")
        );

        let with_analysis = "<analysis>\nEditing prompt.\n</analysis>\n```json\n{\"user_intent\": [\"Tighten <analysis>...</analysis> instructions\"]}\n```";
        let summary = StructuredSummary::parse(with_analysis).expect("should parse");
        assert_eq!(
            summary.user_intent,
            vec!["Tighten <analysis>...</analysis> instructions"]
        );

        let without_analysis =
            "```json\n{\"user_intent\": [\"Removed <analysis>...</analysis>\"]}\n```";
        let summary = StructuredSummary::parse(without_analysis).expect("should parse");
        assert_eq!(
            summary.user_intent,
            vec!["Removed <analysis>...</analysis>"]
        );
    }

    #[test]
    fn lenient_coercion_and_dynamic_markdown_fences() {
        let text = r#"{
            "user_intent": "fix flaky test",
            "errors_and_fixes": [
                {"error": "cursor drifted", "fix": "bounded channel"},
                "plain entry",
                null
            ],
            "files": [
                "src/parser.rs",
                {"path": "docs/build.md", "summary": 42, "key_code": "```bash\ncargo test\n```\n````\nnested\n````"},
                ""
            ],
            "pending_tasks": [42],
            "current_work": {"task": "verify", "status": "running"}
        }"#;
        let summary = StructuredSummary::parse(text).expect("should parse leniently");
        assert_eq!(summary.user_intent, vec!["fix flaky test"]);
        assert_eq!(
            summary.errors_and_fixes,
            vec!["error: cursor drifted; fix: bounded channel", "plain entry"]
        );
        assert_eq!(summary.pending_tasks, vec!["42"]);
        assert_eq!(
            summary.current_work.as_deref(),
            Some("task: verify; status: running")
        );
        assert_eq!(summary.files.len(), 2);
        assert_eq!(summary.files[1].summary, "42");

        let rendered = summary.render();
        assert_eq!(rendered.matches("\n`````\n").count(), 2);
    }
}
