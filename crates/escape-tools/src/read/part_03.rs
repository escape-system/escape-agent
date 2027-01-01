
fn list_directory(
    display: &str,
    directory: &Path,
    offset: Option<u64>,
    limit: Option<u64>,
    whole_mode: bool,
) -> Result<ToolResult, ToolError> {
    let mut entries: Vec<(String, bool)> = Vec::new();
    let read = fs::read_dir(directory)
        .map_err(|error| ToolError::new(format!("Unable to read {display}: {error}")))?;
    for entry in read.flatten() {
        let entry_path = entry.path();
        if crate::sandbox::is_protected_secret_path(&entry_path) {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let (is_dir, is_file, is_symlink) = if file_type.is_symlink() {
            let metadata = fs::metadata(&entry_path);
            (
                metadata.as_ref().is_ok_and(fs::Metadata::is_dir),
                metadata.as_ref().is_ok_and(fs::Metadata::is_file),
                true,
            )
        } else {
            (file_type.is_dir(), file_type.is_file(), false)
        };
        if !is_dir && !is_file && !is_symlink {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push((if is_dir { format!("{name}/") } else { name }, is_dir));
    }
    entries.sort_by(|left, right| {
        if left.1 == right.1 {
            left.0.cmp(&right.0)
        } else if left.1 {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Greater
        }
    });

    let start = util::to_usize(offset.unwrap_or(1).max(1));
    let cap = if whole_mode {
        MAX_WHOLE_DIR_ENTRIES
    } else {
        MAX_READ_LINES
    };
    let requested = limit
        .map_or(cap, |value| {
            if value == 0 {
                cap
            } else {
                util::to_usize(value)
            }
        })
        .min(cap);
    let total = entries.len();
    let selected: Vec<&(String, bool)> = entries.iter().skip(start - 1).take(requested).collect();
    if selected.is_empty() && start != 1 {
        return Err(ToolError::new(format!(
            "Offset {start} is out of range for this directory ({total} {})",
            if total == 1 { "entry" } else { "entries" }
        )));
    }
    let truncated = start - 1 + selected.len() < total;

    let mut output = String::new();
    if selected.is_empty() {
        let _ = write!(output, "Read directory {display}, 0 entries");
    } else {
        let _ = write!(
            output,
            "Read directory {display}, entries {start}-{}",
            start + selected.len() - 1
        );
        for (name, _) in &selected {
            output.push('\n');
            output.push_str(name);
        }
    }
    if truncated {
        let _ = write!(
            output,
            "\n[Output truncated (showing {}-{} of {total}). Continue reading with offset: {}]",
            start,
            start + selected.len() - 1,
            start + selected.len()
        );
    }

    Ok(ToolResult::new(
        Some(output),
        None,
        Some(json!({"truncated": truncated, "total": total})),
    ))
}
