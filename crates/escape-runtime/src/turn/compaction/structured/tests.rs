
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
