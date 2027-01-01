
pub(super) fn preserve_raw_tool(
    mut native_map: Option<Native>,
    raw_name: Option<&str>,
    canonical_name: &str,
) -> Option<Native> {
    let Some(raw) = raw_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return native_map;
    };
    let renamed = raw != canonical_name;
    let needs_tool = native_map
        .as_ref()
        .is_some_and(|map| !map.contains_key("tool"));
    if renamed || needs_tool {
        let map = native_map.get_or_insert_with(Map::new);
        if !map.contains_key("tool") {
            map.insert("tool".to_owned(), Value::String(raw.to_owned()));
        }
        if renamed && !map.contains_key("rawTool") {
            map.insert("rawTool".to_owned(), Value::String(raw.to_owned()));
        }
    }
    native_map
}

pub(super) fn native_to_map(value: Option<Value>) -> Option<Native> {
    match value {
        Some(Value::Object(map)) if !map.is_empty() => Some(map),
        Some(Value::Null) | None => None,
        Some(other) => {
            let mut map = Map::new();
            map.insert("value".to_owned(), other);
            Some(map)
        }
    }
}

pub(super) fn value_to_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        Value::Null => Map::new(),
        other => {
            let mut map = Map::new();
            map.insert("value".to_owned(), other);
            map
        }
    }
}

fn current_tool_input(state: &ToolState) -> Map<String, Value> {
    match state {
        ToolState::Running { input, .. }
        | ToolState::Completed { input, .. }
        | ToolState::Error { input, .. } => input.clone(),
        ToolState::Streaming { .. } => Map::new(),
    }
}
