
fn parse_document(text: &str) -> Result<Map<String, Value>, ApiError> {
    let value: Value = jsonc_parser::parse_to_serde_value::<Value>(text, &ParseOptions::default())
        .map_err(|error| {
            ApiError::bad_request(format!("existing config is not valid JSONC: {error}"))
        })?;
    match value {
        Value::Object(object) => Ok(object),
        _ => Err(ApiError::bad_request(
            "existing config is not a JSON object",
        )),
    }
}

fn write_document(path: &std::path::Path, document: &Map<String, Value>) -> Result<(), ApiError> {
    let Some(parent) = path.parent() else {
        return Err(ApiError::internal("config path has no parent"));
    };
    std::fs::create_dir_all(parent).map_err(|error| {
        ApiError::internal(format!(
            "create config directory {}: {error}",
            parent.display()
        ))
    })?;
    let bytes = serde_json::to_vec_pretty(&Value::Object(document.clone()))
        .map_err(|error| ApiError::internal(format!("encode config: {error}")))?;
    atomic_write(path, &bytes)
}

fn atomic_write(path: &std::path::Path, bytes: &[u8]) -> Result<(), ApiError> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    if let Err(error) = std::fs::write(&temp, bytes) {
        let _ = std::fs::remove_file(&temp);
        return Err(ApiError::internal(format!("write config temp: {error}")));
    }
    let renamed = {
        #[cfg(not(windows))]
        {
            std::fs::rename(&temp, path)
        }
        #[cfg(windows)]
        {
            if path.exists() {
                let _ = std::fs::remove_file(path);
            }
            std::fs::rename(&temp, path)
        }
    };
    if let Err(error) = renamed {
        let _ = std::fs::remove_file(&temp);
        return Err(ApiError::internal(format!("install config: {error}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deep_merge_preserves_siblings_and_creates_backup() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("escape.jsonc"),
            "{\n // keep\n \"model\": \"fake/model\",\n \"observer\": {\"tick_ms\": 1000, \"enabled\": true},\n}",
        )
        .unwrap();
        update_document_with_backup(dir.path(), 0, "patch", |doc| {
            let mut root = Value::Object(std::mem::take(doc));
            schema::deep_merge(&mut root, &json!({"observer": {"enabled": false}}));
            if let Value::Object(map) = root {
                *doc = map;
            }
            Ok(())
        })
        .unwrap();
        let value: Value = jsonc_parser::parse_to_serde_value::<Value>(
            &std::fs::read_to_string(dir.path().join("escape.jsonc")).unwrap(),
            &ParseOptions::default(),
        )
        .unwrap();
        assert_eq!(value["model"], "fake/model");
        assert_eq!(value["observer"]["enabled"], false);
        assert_eq!(
            value["observer"]["tick_ms"], 1000,
            "deep-merge preserves siblings"
        );
        assert_eq!(history::list_backups(dir.path()).len(), 1);
    }

    #[test]
    fn invalid_jsonc_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("escape.jsonc"), "{ broken").unwrap();
        let error = update_document(dir.path(), |doc| {
            doc.insert("shell".to_owned(), json!("bash"));
            Ok(())
        })
        .unwrap_err();
        assert_eq!(error.status(), 400);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("escape.jsonc")).unwrap(),
            "{ broken"
        );
    }

    fn env_map<'a>(
        pairs: &'a [(&'a str, &'a str)],
    ) -> impl Fn(&str) -> Option<std::ffi::OsString> + 'a {
        move |key| {
            pairs
                .iter()
                .find_map(|(name, value)| (*name == key).then(|| (*value).into()))
        }
    }

    #[test]
    fn global_dir_resolution_order_is_platform_aware() {
        // Every source set: env override wins on both platforms.
        assert_eq!(
            global_dir_from(
                true,
                env_map(&[
                    ("ESCAPE_CONFIG_DIR", "/custom/cfg"),
                    ("XDG_CONFIG_HOME", "/xdg"),
                    ("APPDATA", "C:/Users/u/AppData/Roaming"),
                    ("HOME", "/home/u"),
                    ("USERPROFILE", "C:/Users/u"),
                ])
            ),
            PathBuf::from("/custom/cfg")
        );
        // XDG beats APPDATA on both platforms.
        assert_eq!(
            global_dir_from(
                false,
                env_map(&[("XDG_CONFIG_HOME", "/xdg"), ("HOME", "/home/u")])
            ),
            PathBuf::from("/xdg").join("escape-agent")
        );
        // Windows: APPDATA is consulted before HOME.
        assert_eq!(
            global_dir_from(
                true,
                env_map(&[
                    ("APPDATA", "C:/Users/u/AppData/Roaming"),
                    ("HOME", "/home/u"),
                ])
            ),
            PathBuf::from("C:/Users/u/AppData/Roaming").join("escape-agent")
        );
        // Linux ignores APPDATA and falls through to HOME.
        assert_eq!(
            global_dir_from(
                false,
                env_map(&[
                    ("APPDATA", "C:/Users/u/AppData/Roaming"),
                    ("HOME", "/home/u"),
                ])
            ),
            PathBuf::from("/home/u").join(".config/escape-agent")
        );
        // Windows: HOME wins over USERPROFILE when both exist.
        assert_eq!(
            global_dir_from(
                true,
                env_map(&[("HOME", "/home/u"), ("USERPROFILE", "C:/Users/u")])
            ),
            PathBuf::from("/home/u").join(".config/escape-agent")
        );
        // Windows: USERPROFILE is the last env fallback.
        assert_eq!(
            global_dir_from(true, env_map(&[("USERPROFILE", "C:/Users/u")])),
            PathBuf::from("C:/Users/u").join(".config/escape-agent")
        );
        // Linux ignores USERPROFILE (behavior unchanged).
        assert_eq!(
            global_dir_from(false, env_map(&[("USERPROFILE", "C:/Users/u")])),
            PathBuf::from(".escape-agent")
        );
        // Nothing set falls back to the repo-local config dir.
        assert_eq!(
            global_dir_from(true, env_map(&[])),
            PathBuf::from(".escape-agent")
        );
    }
}
