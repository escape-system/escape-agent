use super::format::identifier_at;
use super::*;

#[test]
fn parses_documented_operations() {
    for (name, operation) in [
        ("goToDefinition", LspOperation::GoToDefinition),
        ("findReferences", LspOperation::FindReferences),
        ("hover", LspOperation::Hover),
        ("documentSymbol", LspOperation::DocumentSymbol),
        ("workspaceSymbol", LspOperation::WorkspaceSymbol),
        ("goToImplementation", LspOperation::GoToImplementation),
        ("prepareCallHierarchy", LspOperation::PrepareCallHierarchy),
        ("incomingCalls", LspOperation::IncomingCalls),
        ("outgoingCalls", LspOperation::OutgoingCalls),
    ] {
        assert_eq!(LspOperation::parse(name), Some(operation), "{name}");
    }
    assert_eq!(
        LspOperation::parse("go_to_definition"),
        Some(LspOperation::GoToDefinition)
    );
    assert!(LspOperation::parse("rename").is_none());
}

#[test]
fn formats_only_severity_one_up_to_the_limit() {
    let path = Path::new("/a.rs");
    let mut items = Vec::new();
    for index in 0..30 {
        items.push(json!({
            "range": {"start": {"line": index, "character": 2}, "end": {"line": index, "character": 4}},
            "severity": 1,
            "message": format!("bad {index}"),
        }));
    }
    items.push(json!({
        "range": {"start": {"line": 1, "character": 1}, "end": {"line": 1, "character": 2}},
        "severity": 2,
        "message": "warning",
    }));
    let text = format_errors(path, &items).unwrap();
    assert!(text.starts_with("LSP errors detected in this file:\n<diagnostics file=\"/a.rs\">"));
    assert!(text.ends_with("</diagnostics>"));
    assert!(!text.contains("warning"));
    assert_eq!(text.matches("ERROR [").count(), ERROR_TEXT_LIMIT);
    assert!(text.contains("ERROR [1:3] bad 0"));
}

#[test]
fn no_errors_means_no_text() {
    let items = vec![json!({"severity": 2, "message": "warn"})];
    assert!(format_errors(Path::new("/a.rs"), &items).is_none());
    assert!(format_errors(Path::new("/a.rs"), &[]).is_none());
}

#[test]
fn unpositioned_or_empty_diagnostics_format_truthfully() {
    let items = vec![
        json!({"severity": 1, "message": "file error"}),
        json!({"severity": 1, "message": ""}),
    ];
    let text = format_errors(Path::new("/a.rs"), &items).unwrap();
    assert!(text.contains("ERROR file error"));
    assert!(text.contains("ERROR (no diagnostic message)"));
    assert!(!text.contains("[1:1]"));
}

#[test]
fn finds_identifiers_at_the_cursor() {
    let text = "let alpha_beta = foo(1);";
    let offset = text.find("alpha_beta").unwrap() + 3;
    assert_eq!(identifier_at(text, offset).as_deref(), Some("alpha_beta"));
    assert_eq!(identifier_at(text, 0).as_deref(), Some("let"));
    assert!(identifier_at("  ()  ", 2).is_none());
}

#[test]
fn input_requires_file_path_for_positional_operations() {
    let input = LspToolInput {
        operation: "hover".into(),
        file_path: None,
        line: Some(1),
        character: Some(1),
        query: None,
    };
    let error = required_file(&input).unwrap_err();
    assert_eq!(
        error.to_string(),
        "invalid LSP arguments: `filePath` is required for hover"
    );
}

#[test]
fn from_value_normalizes_strict_schema_empty_strings_and_zero_positions() {
    let parsed = LspToolInput::from_value(json!({
        "operation": "workspaceSymbol",
        "filePath": "   ",
        "query": "",
        "line": 0,
        "character": 0
    }))
    .expect("valid workspaceSymbol input");
    assert_eq!(parsed.operation, "workspaceSymbol");
    assert!(parsed.file_path.is_none());
    assert!(parsed.query.is_none());
    assert!(parsed.line.is_none());
    assert!(parsed.character.is_none());

    let positional = LspToolInput::from_value(json!({
        "operation": "hover",
        "filePath": "src/lib.rs",
        "line": 4,
        "character": 9,
        "query": "alpha"
    }))
    .expect("valid hover input");
    assert_eq!(positional.file_path.as_deref(), Some("src/lib.rs"));
    assert_eq!(positional.line, Some(4));
    assert_eq!(positional.character, Some(9));
    assert_eq!(positional.query.as_deref(), Some("alpha"));
}
