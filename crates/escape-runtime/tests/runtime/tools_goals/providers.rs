//! Host `ToolProvider` tools merge into the runtime tool registry.

use std::sync::Arc;

use escape_runtime::ToolProvider;
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};

use crate::support::*;

struct ProbeTool;

#[async_trait::async_trait]
impl Tool for ProbeTool {
    fn name(&self) -> &'static str {
        "provider_probe"
    }

    fn description(&self) -> &'static str {
        "probe tool supplied by a host ToolProvider"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }

    async fn execute(&self, _ctx: &ToolContext, _input: Value) -> Result<ToolResult, ToolError> {
        Ok(ToolResult::text("probe ok"))
    }
}

struct ProbeProvider;

impl ToolProvider for ProbeProvider {
    fn tools(&self, _session: &escape_types::SessionInfo, _agent: &str) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(ProbeTool)]
    }
}

#[tokio::test]
async fn tool_provider_tools_merge_into_the_registry() {
    let harness = Harness::new(
        vec![text_script("done")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.runtime.add_tool_provider(Arc::new(ProbeProvider));
    harness.prompt("hi").await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 1);
    let probe = requests[0]
        .tools
        .iter()
        .find(|tool| tool.name == "provider_probe")
        .expect("provider tool reaches the model request");
    let required = probe.input_schema["required"].as_array().expect("schema");
    assert!(required.iter().any(|value| value == "expectation"));
    assert!(
        requests[0].tools.iter().any(|tool| tool.name == "read"),
        "static tools survive the provider merge"
    );
}
