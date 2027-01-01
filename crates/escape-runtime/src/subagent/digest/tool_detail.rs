
fn focus_tool_detail(messages: &[Value], target_id: &str) -> Option<String> {
    for message in messages {
        let Some(parts) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for part in parts {
            if part.get("type").and_then(Value::as_str) != Some("tool") {
                continue;
            }
            let part_id = part
                .get("id")
                .or_else(|| part.get("callID"))
                .or_else(|| part.get("toolCallId"))
                .and_then(Value::as_str);
            if part_id != Some(target_id) {
                continue;
            }
            let name = part.get("name").and_then(Value::as_str).unwrap_or("tool");
            let state = part.get("state");
            let status = state
                .and_then(|s| s.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("?");
            let mut out = format!("TARGET TOOL CALL ({target_id}, {name}: {status}):\n");
            if let Some(input) = state.and_then(|s| s.get("input"))
                && !input.is_null()
            {
                let serialized = input.to_string();
                out.push_str("input: ");
                push_bounded(&mut out, &serialized, 1_500, "…[truncated]");
                out.push('\n');
            }
            if let Some(err) = tool_error_summary(state) {
                let _ = writeln!(out, "error: {err}");
            }
            if let Some(content) = state
                .and_then(|s| s.get("content"))
                .and_then(Value::as_array)
            {
                let mut body = String::new();
                for item in content {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        if !body.is_empty() {
                            body.push('\n');
                        }
                        body.push_str(text);
                    }
                }
                if !body.trim().is_empty() {
                    out.push_str("output: ");
                    push_bounded(&mut out, body.trim(), 3_000, "…[truncated]");
                    out.push('\n');
                }
            } else if let Some(output) = state.and_then(|s| s.get("output")).and_then(Value::as_str)
                && !output.trim().is_empty()
            {
                out.push_str("output: ");
                push_bounded(&mut out, output.trim(), 3_000, "…[truncated]");
                out.push('\n');
            }
            return Some(out);
        }
    }
    None
}
