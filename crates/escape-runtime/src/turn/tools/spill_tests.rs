
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_tool_output_stays_inline_without_spilling() {
        let result = escape_tools::ToolResult::text("hello world");
        let (parts, metadata) = tool_content(&result, ".", "call_small");
        assert_eq!(
            parts,
            vec![ToolContent::Text {
                text: "hello world".to_owned()
            }]
        );
        assert!(metadata.is_none());
    }

    #[test]
    fn oversized_tool_output_spills_to_disk_and_truncates_inline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dir_str = dir.path().to_string_lossy().into_owned();
        let big = format!(
            "HEAD_MARKER_{}_{}_TAIL_MARKER",
            "a".repeat(30_000),
            "b".repeat(30_000)
        );
        let result = escape_tools::ToolResult::text(big.clone());
        let (parts, metadata) = tool_content(&result, &dir_str, "call_oversized_1");
        assert_eq!(parts.len(), 1);
        let ToolContent::Text { text } = &parts[0] else {
            panic!("expected text part");
        };
        assert!(text.starts_with("HEAD_MARKER_"));
        assert!(text.ends_with("_TAIL_MARKER"));
        assert!(text.contains("Full untruncated output saved to"));
        assert!(text.chars().count() < MAX_INLINE_TOOL_OUTPUT_CHARS);

        let meta = metadata.expect("metadata");
        assert_eq!(meta.get("truncated").and_then(Value::as_bool), Some(true));
        let spill_path = meta
            .get("spillPath")
            .and_then(Value::as_str)
            .expect("spillPath");
        let saved = std::fs::read_to_string(spill_path).expect("read spilled file");
        assert_eq!(saved, big);
    }
}
