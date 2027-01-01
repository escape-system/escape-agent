
#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn subagent_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "agent": { "type": "string" },
                "description": { "type": "string" },
                "prompt": { "type": "string" },
                "model": { "type": "string" },
                "key": { "type": "string" },
                "sessionID": { "type": "string" },
                "force_new": { "type": "boolean" },
                "background": { "type": "boolean" },
                "role": { "type": "string", "enum": ["worker", "coordinator"] },
                "spawn": {
                    "type": "object",
                    "properties": {
                        "allow": { "type": "boolean" },
                        "max_depth": { "type": "integer", "minimum": 0 },
                        "attach": { "type": "string", "enum": ["peer", "parent", "child"] }
                    }
                },
                "lane": { "type": "string" },
                "group": { "type": "string" },
                "partitions": { "type": "integer", "minimum": 2, "maximum": 16 },
                "partition_index": { "type": "integer", "minimum": 0, "maximum": 15 },
                "partition_count": { "type": "integer", "minimum": 2, "maximum": 16 },
                "allow_peers": { "type": "array", "items": { "type": "string" } },
                "capabilities": { "type": "array", "items": { "type": "string" } }
            },
            "required": ["prompt"]
        })
    }

    #[test]
    fn fireworks_session_id_continuation_strips_partition_and_empty_fillers() {
        let mut input = json!({
            "agent": "general",
            "allow_peers": [],
            "background": true,
            "capabilities": [],
            "description": "resume worker",
            "force_new": false,
            "group": "",
            "key": "",
            "lane": "",
            "model": "",
            "partition_count": 2,
            "partition_index": 0,
            "partitions": 2,
            "prompt": "continue task",
            "role": "worker",
            "sessionID": "ses_abc123",
            "spawn": { "allow": false, "attach": "child", "max_depth": 0 }
        })
        .as_object()
        .unwrap()
        .clone();

        repair_tool_input("subagent", Some(&subagent_schema()), &mut input);

        assert_eq!(input.get("sessionID"), Some(&json!("ses_abc123")));
        assert!(!input.contains_key("partitions"));
        assert!(!input.contains_key("partition_index"));
        assert!(!input.contains_key("partition_count"));
        assert!(!input.contains_key("model"));
        assert!(!input.contains_key("key"));
        assert!(!input.contains_key("lane"));
        assert!(!input.contains_key("group"));
        assert!(!input.contains_key("spawn"));
        assert!(!input.contains_key("capabilities"));
    }

    #[test]
    fn fireworks_fresh_spawn_strips_accidental_partitions_and_preserves_organizer_role() {
        let mut input = json!({
            "agent": "organizer",
            "allow_peers": [],
            "background": true,
            "capabilities": [],
            "description": "phase 1",
            "force_new": false,
            "group": "",
            "key": "",
            "lane": "",
            "model": "",
            "partition_count": 2,
            "partition_index": 0,
            "partitions": 2,
            "prompt": "coordinate wave",
            "role": "worker",
            "sessionID": "",
            "spawn": { "allow": false, "attach": "child", "max_depth": 0 }
        })
        .as_object()
        .unwrap()
        .clone();

        repair_tool_input("subagent", Some(&subagent_schema()), &mut input);

        assert!(!input.contains_key("partitions"));
        assert!(!input.contains_key("partition_index"));
        assert!(!input.contains_key("partition_count"));
        assert!(
            !input.contains_key("role"),
            "organizer must not be downgraded to worker"
        );
        assert!(
            !input.contains_key("spawn"),
            "organizer must not lose spawn permission"
        );
        assert!(!input.contains_key("sessionID"));
        assert!(!input.contains_key("allow_peers"));
    }

    #[test]
    fn explicit_non_filler_partition_with_session_id_is_preserved_for_validation() {
        let mut input = json!({
            "sessionID": "ses_abc123",
            "prompt": "continue",
            "partitions": 3
        })
        .as_object()
        .unwrap()
        .clone();

        repair_tool_input("subagent", Some(&subagent_schema()), &mut input);
        assert_eq!(input.get("partitions"), Some(&json!(3)));
    }

    #[test]
    fn explicit_fresh_auto_partition_is_preserved() {
        let mut input = json!({
            "agent": "general",
            "description": "fanout",
            "prompt": "audit crate",
            "partitions": 2,
            "background": true
        })
        .as_object()
        .unwrap()
        .clone();

        repair_tool_input("subagent", Some(&subagent_schema()), &mut input);
        assert_eq!(input.get("partitions"), Some(&json!(2)));
    }

    #[test]
    fn coerces_stringified_primitives_and_strips_empty_array_elements() {
        let schema = json!({
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "limit": { "type": "integer" },
                "include_models": { "type": "boolean" },
                "urls": { "type": "array", "items": { "type": "string" } },
                "provider": { "type": "string" }
            },
            "required": ["query"]
        });
        let mut input = json!({
            "query": "rust",
            "limit": "25",
            "include_models": "true",
            "urls": "[\"https://example.com\", \"\"]",
            "provider": ""
        })
        .as_object()
        .unwrap()
        .clone();

        repair_tool_input("custom", Some(&schema), &mut input);
        assert_eq!(input.get("limit"), Some(&json!(25)));
        assert_eq!(input.get("include_models"), Some(&json!(true)));
        assert_eq!(input.get("urls"), Some(&json!(["https://example.com"])));
        assert!(!input.contains_key("provider"));
    }
}
