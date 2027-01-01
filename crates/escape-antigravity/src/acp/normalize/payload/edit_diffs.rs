
fn annotate_edit_diffs(
    content: &mut [Value],
    raw_input: Option<&Value>,
    locations: Option<&[ToolCallLocation]>,
    status: Option<&ToolCallStatus>,
    roots: &[PathBuf],
) {
    let pending = !matches!(
        status,
        Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
    );
    let cwd = roots.first().map(PathBuf::as_path);
    for entry in content.iter_mut() {
        let Some(obj) = entry.as_object_mut() else {
            continue;
        };
        if obj.get("type").and_then(Value::as_str) != Some("diff") || obj.contains_key("patch") {
            continue;
        }
        let Some(path) = obj.get("path").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        let pre_edit = if pending && !roots.is_empty() {
            read_pre_edit_file_confined(roots, cwd, &path)
        } else {
            None
        };
        match antigravity_edit_patch(&path, raw_input, locations, pre_edit.as_deref()) {
            Some(EditDiffPreview::Patch { text, is_snippet }) => {
                if text.chars().count() > TOOL_TEXT_LIMIT {
                    obj.insert("patch".to_owned(), json!({ "format": "omitted" }));
                } else if is_snippet {
                    obj.insert(
                        "patch".to_owned(),
                        json!({ "format": "snippet", "text": text }),
                    );
                } else {
                    obj.insert("patch".to_owned(), json!({ "text": text }));
                }
            }
            Some(EditDiffPreview::Omitted) => {
                obj.insert("patch".to_owned(), json!({ "format": "omitted" }));
            }
            None => {}
        }
    }
}
