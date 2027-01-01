
fn is_applied_receipt(applied: Option<&Value>) -> bool {
    match applied {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("false")
        }
        _ => false,
    }
}

fn format_receipt_lines(lines: Option<&Value>) -> Option<String> {
    match lines {
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(Value::Object(obj)) => {
            let start = obj.get("start").and_then(Value::as_u64)?;
            let end = obj.get("end").and_then(Value::as_u64)?;
            Some(format!("{start}-{end}"))
        }
        _ => None,
    }
}

async fn lookup_ripwire_symbol_file(
    binary: &Path,
    root: &Path,
    cancel: &tokio_util::sync::CancellationToken,
    timeout: std::time::Duration,
    mcp_sym: &str,
    mcp_file: Option<&str>,
) -> Option<std::path::PathBuf> {
    if let Some(rel) = mcp_file {
        let p = root.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    let mut args = Map::new();
    args.insert("path".to_string(), json!(root));
    args.insert("symbol".to_string(), json!(mcp_sym));
    let out = call_mcp_tool_with_scip(
        binary,
        root,
        None,
        cancel,
        timeout,
        "find_symbol",
        &Value::Object(args),
    )
    .await
    .ok()?;
    let val = parse_mcp_json_text(&out.text)?;
    let arr = val
        .get("defs")
        .or_else(|| val.get("results"))
        .or_else(|| val.get("matches"))
        .and_then(Value::as_array)?;
    let mut files = Vec::new();
    for entry in arr {
        let rel = entry
            .get("file")
            .or_else(|| entry.get("p"))
            .or_else(|| entry.get("path"))
            .and_then(Value::as_str)?;
        let abs = root.join(rel);
        if abs.is_file() && !files.contains(&abs) {
            files.push(abs);
        }
    }
    single_unique_file(files)
}

fn single_unique_file(files: Vec<std::path::PathBuf>) -> Option<std::path::PathBuf> {
    match <[std::path::PathBuf; 1]>::try_from(files) {
        Ok([only]) => Some(only),
        Err(_) => None,
    }
}

fn canonical_eq(a: &Path, b: &Path) -> bool {
    let ca = fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

#[cfg(test)]
mod tests {
    use super::{restore_swallowed_rust_prefix, single_unique_file};
    use std::path::{Path, PathBuf};

    #[test]
    fn single_unique_file_handles_empty_single_and_multiple() {
        assert_eq!(single_unique_file(Vec::new()), None);
        assert_eq!(
            single_unique_file(vec![PathBuf::from("only.rs")]),
            Some(PathBuf::from("only.rs"))
        );
        assert_eq!(
            single_unique_file(vec![PathBuf::from("a.rs"), PathBuf::from("b.rs")]),
            None
        );
    }

    #[test]
    fn restore_swallowed_rust_prefix_handles_0_6_8_and_0_7_2_and_explicit_attrs() {
        let path = Path::new("lib.rs");
        let before = "/// Important doc\n#[inline]\npub fn target() -> i32 {\n    1\n}\n";
        let after_072 = "/// Important doc\npub fn target() -> i32 {\n    42\n}\n";
        let after_068 = "/// Important doc\n#[inline]\npub fn target() -> i32 {\n    42\n}\n";

        let fixed = restore_swallowed_rust_prefix(
            path,
            before,
            after_072,
            2,
            4,
            "pub fn target() -> i32 {\n    42\n}",
        )
        .expect("restores swallowed #[inline]");
        assert_eq!(fixed, after_068);

        assert!(
            restore_swallowed_rust_prefix(
                path,
                before,
                after_068,
                3,
                5,
                "pub fn target() -> i32 {\n    42\n}",
            )
            .is_none()
        );

        assert!(
            restore_swallowed_rust_prefix(
                path,
                before,
                after_072,
                2,
                4,
                "#[inline(always)]\npub fn target() -> i32 {\n    42\n}",
            )
            .is_none()
        );

        assert!(
            restore_swallowed_rust_prefix(
                Path::new("app.py"),
                "@dec\ndef f():\n    pass\n",
                "def f():\n    return 1\n",
                1,
                3,
                "def f():\n    return 1",
            )
            .is_none()
        );
    }
}
