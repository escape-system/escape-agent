#[path = "tools/code_map.rs"]
mod code_map;
#[path = "tools/common.rs"]
mod common;
#[path = "tools/file_tools.rs"]
mod file_tools;
#[path = "tools/regressions.rs"]
mod regressions;
#[path = "tools/search_and_shell.rs"]
mod search_and_shell;

use escape_tools::ToolRegistry;

#[tokio::test]
async fn registry_definitions_are_sorted_without_expectation() {
    let registry = ToolRegistry::with_defaults();
    let names: Vec<&str> = registry.names();
    assert_eq!(
        names,
        vec![
            "code_intel",
            "edit",
            "glob",
            "grep",
            "key_health",
            "patch",
            "read",
            "shell",
            "symbol_edit",
            "todowrite",
            "webfetch",
            "websearch",
            "write"
        ]
    );
    for definition in registry.definitions() {
        assert!(definition.parameters.get("properties").is_some());
        assert!(
            definition.parameters["properties"]
                .get("expectation")
                .is_none()
        );
    }
}
