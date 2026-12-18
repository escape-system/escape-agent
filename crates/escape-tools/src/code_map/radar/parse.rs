use serde_json::Value;

use super::EditRadarReport;

pub(super) fn populate_from_situational_awareness(val: &Value, report: &mut EditRadarReport) {
    for file in extract_test_paths(val).into_iter().take(8) {
        if !report.suggested_tests.contains(&file) {
            report.suggested_tests.push(file);
        }
    }
    if let Some(arr) = val.get("forgotten").and_then(Value::as_array) {
        for item in arr {
            for file in extract_paths_from_item(item) {
                if !report.forgotten_partners.contains(&file) {
                    report.forgotten_partners.push(file);
                    if report.forgotten_partners.len() >= 6 {
                        break;
                    }
                }
            }
            if report.forgotten_partners.len() >= 6 {
                break;
            }
        }
    }
    if let Some(arr) = val.get("blast_radius").and_then(Value::as_array) {
        for item in arr {
            for file in extract_paths_from_item(item) {
                if !report.blast_radius_files.contains(&file) {
                    report.blast_radius_files.push(file);
                    if report.blast_radius_files.len() >= 5 {
                        break;
                    }
                }
            }
            if report.blast_radius_files.len() >= 5 {
                break;
            }
        }
    }
}

pub(super) fn populate_from_quality_delta(val: &Value, report: &mut EditRadarReport) {
    let items = val
        .get("r")
        .or_else(|| val.get("regressions"))
        .or_else(|| val.get("findings"))
        .and_then(Value::as_array);
    if let Some(arr) = items {
        for item in arr.iter().take(6) {
            if let Some(s) = item.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() && !report.regressions.iter().any(|i| i == trimmed) {
                    report.regressions.push(trimmed.to_string());
                }
                continue;
            }
            let kind = item
                .get("kind")
                .or_else(|| item.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("finding");
            let sym = item
                .get("sym")
                .or_else(|| item.get("symbol"))
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let loc = item
                .get("p")
                .or_else(|| item.get("file"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let desc = if !sym.is_empty() && !loc.is_empty() {
                format!("{kind}: `{sym}` ({loc})")
            } else if !loc.is_empty() {
                format!("{kind}: {loc}")
            } else {
                kind.to_string()
            };
            if !report.regressions.contains(&desc) {
                report.regressions.push(desc);
            }
        }
    }
}

/// Extracts test file paths from `situational_awareness` or `symbol_edit` receipts,
/// handling both plain strings and nested `{"test"|"p"|"file"|"path": str | [str]}` shapes.
pub(crate) fn extract_test_paths(val: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(arr) = val.get("tests_to_run").and_then(Value::as_array) else {
        return out;
    };
    for item in arr {
        for path in extract_paths_from_item(item) {
            if !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}

fn extract_paths_from_item(item: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(s) = item.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
        return out;
    }
    for key in ["file", "path", "p", "test"] {
        match item.get(key) {
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if !trimmed.is_empty() && !out.iter().any(|i: &String| i == trimmed) {
                    out.push(trimmed.to_string());
                }
            }
            Some(Value::Array(arr)) => {
                for sub in arr {
                    if let Some(s) = sub.as_str() {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() && !out.iter().any(|i: &String| i == trimmed) {
                            out.push(trimmed.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}
