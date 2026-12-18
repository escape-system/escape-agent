use serde_json::Value;

/// Extracts patch target paths from unified diff/apply-patch text.
#[must_use]
pub fn patch_target_paths(patch_text: &str) -> Vec<String> {
    crate::patch::patch_targets(patch_text)
}

fn extract_symbol_file(sym: &str) -> Option<String> {
    let sym = sym.trim();
    if let Some(rest) = sym.strip_prefix('@') {
        let file = rest
            .rsplit_once(':')
            .filter(|(_, suffix)| !suffix.contains(['/', '\\']))
            .map_or(rest, |(f, _)| f)
            .trim();
        return (!file.is_empty()).then(|| file.to_owned());
    }
    if !sym.contains("::")
        && let Some((file, suffix)) = sym.rsplit_once(':')
        && !suffix.trim().is_empty()
        && !suffix.contains(['/', '\\'])
    {
        let trimmed = file.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_owned());
    }
    None
}

/// Target file paths touched by a `symbol_edit` input (path, symbol handle or
/// per-edit path/symbol).
#[must_use]
pub fn symbol_edit_target_paths(input: &Value) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    let mut push = |candidate: String| {
        if !candidate.is_empty() && !paths.contains(&candidate) {
            paths.push(candidate);
        }
    };
    if let Some(raw) = input
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        push(raw.to_owned());
    }
    if let Some(sym) = input.get("symbol").and_then(Value::as_str)
        && let Some(file) = extract_symbol_file(sym)
    {
        push(file);
    }
    if let Some(edits) = input.get("edits").and_then(Value::as_array) {
        for edit in edits {
            if let Some(raw) = edit
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                push(raw.to_owned());
            } else if let Some(sym) = edit.get("symbol").and_then(Value::as_str)
                && let Some(file) = extract_symbol_file(sym)
            {
                push(file);
            }
        }
    }
    paths
}
