use serde_json::Value;

use super::EditRadarReport;

pub(super) fn populate_from_situational_awareness(val: &Value, report: &mut EditRadarReport) {
    if let Some(arr) = val.get("tests_to_run").and_then(Value::as_array) {
        for item in arr.iter().take(8) {
            if let Some(file) = extract_path_or_string(item)
                && !report.suggested_tests.contains(&file)
            {
                report.suggested_tests.push(file);
            }
        }
    }
    if let Some(arr) = val.get("forgotten").and_then(Value::as_array) {
        for item in arr.iter().take(6) {
            if let Some(file) = extract_path_or_string(item)
                && !report.forgotten_partners.contains(&file)
            {
                report.forgotten_partners.push(file);
            }
        }
    }
    if let Some(arr) = val.get("blast_radius").and_then(Value::as_array) {
        for item in arr.iter().take(5) {
            if let Some(file) = extract_path_or_string(item)
                && !report.blast_radius_files.contains(&file)
            {
                report.blast_radius_files.push(file);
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
                if !trimmed.is_empty() && !report.regressions.contains(&trimmed.to_string()) {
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

fn extract_path_or_string(item: &Value) -> Option<String> {
    if let Some(s) = item.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    item.get("file")
        .or_else(|| item.get("path"))
        .or_else(|| item.get("test"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}
