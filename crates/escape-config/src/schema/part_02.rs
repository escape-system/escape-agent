
/// Attribute every schema field to its winning source layer (`default` | `global` | `env` | `project` | `system`).
#[must_use]
pub fn compute_sources(
    entries: &[ConfigEntry],
    global_dir: &std::path::Path,
    system_dir: &std::path::Path,
) -> BTreeMap<String, String> {
    let def = schema();
    let mut sources = BTreeMap::new();
    for field in &def.fields {
        sources.insert(field.path.clone(), "default".to_owned());
    }
    let global_key = crate::discovery::path_key(global_dir);
    let system_key = crate::discovery::path_key(system_dir);

    for entry in entries {
        if entry.kind != EntryKind::Document {
            continue;
        }
        let layer = match entry.path.as_deref() {
            None => "env",
            Some(path) => {
                let key = crate::discovery::path_key(std::path::Path::new(path));
                if key.starts_with(&system_key) {
                    "system"
                } else if key.starts_with(&global_key) {
                    "global"
                } else {
                    "project"
                }
            }
        };
        for field in &def.fields {
            if get_path(&entry.info, &field.path).is_some() {
                sources.insert(field.path.clone(), layer.to_owned());
            }
        }
    }
    sources
}

/// Build an effective view merging schema defaults underneath the normalized `merged` document.
#[must_use]
pub fn effective_with_defaults(merged: &Value) -> Value {
    let mut base = Value::Object(Map::new());
    for field in &schema().fields {
        set_path(&mut base, &field.path, field.default.clone());
    }
    deep_merge(&mut base, merged);
    base
}

fn set_path(root: &mut Value, path: &str, value: Value) {
    let parts: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return;
    }
    let mut current = root;
    for part in &parts[..parts.len() - 1] {
        if !current.is_object() {
            *current = Value::Object(Map::new());
        }
        let map = current.as_object_mut().expect("object guaranteed");
        current = map
            .entry((*part).to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    if let Some(map) = current.as_object_mut() {
        map.insert(parts[parts.len() - 1].to_owned(), value);
    }
}

/// Parse a JSONC string and validate it against the Escape Agent config schema.
pub fn validate_jsonc_str(text: &str) -> Result<Vec<ValidationIssue>, String> {
    let value = crate::jsonc::parse_jsonc(text).map_err(|err| format!("invalid JSONC: {err}"))?;
    Ok(validate_patch(&value))
}

/// Collect dotted top-level / leaf keys that changed between two JSON values.
#[must_use]
pub fn diff_keys(before: &Value, after: &Value) -> Vec<String> {
    let mut changed = Vec::new();
    collect_diff("", before, after, &mut changed);
    changed.sort();
    changed.dedup();
    changed
}

fn collect_diff(prefix: &str, before: &Value, after: &Value, out: &mut Vec<String>) {
    if before == after {
        return;
    }
    match (before, after) {
        (Value::Object(b), Value::Object(a)) => {
            for (k, v) in b {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                match a.get(k) {
                    Some(av) => collect_diff(&path, v, av, out),
                    None => out.push(path),
                }
            }
            for k in a.keys() {
                if !b.contains_key(k) {
                    let path = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    out.push(path);
                }
            }
        }
        _ => {
            if !prefix.is_empty() {
                out.push(prefix.to_owned());
            }
        }
    }
}
