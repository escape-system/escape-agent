use super::output::RIPWIRE_STDERR_LIMIT_BYTES;
use super::*;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

#[cfg(unix)]
fn executable_script(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn discovery_requires_the_executable_bit() {
    let dir = tempfile::TempDir::new().unwrap();
    let plain = dir.path().join("ripwire");
    fs::write(&plain, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&plain).unwrap().permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&plain, perms.clone()).unwrap();

    assert!(!is_executable_file(&plain), "mode 0644 is not executable");
    assert!(
        resolve_ripwire_binary(Some(plain.as_os_str()), None, None).is_none(),
        "a readable but non-executable RIPWIRE_PATH must be rejected"
    );

    perms.set_mode(0o755);
    fs::set_permissions(&plain, perms).unwrap();
    assert!(is_executable_file(&plain));
    assert_eq!(
        resolve_ripwire_binary(Some(plain.as_os_str()), None, None),
        Some(plain.clone())
    );
    assert!(
        resolve_ripwire_binary(Some(dir.path().as_os_str()), None, None).is_none(),
        "a directory is not an executable file"
    );
}

#[cfg(unix)]
#[test]
fn discovery_order_and_no_hardcoded_home() {
    let root = tempfile::TempDir::new().unwrap();
    let custom = executable_script(root.path(), "custom-ripwire");
    let home = root.path().join("home");
    let home_bin = home.join(".local/bin");
    fs::create_dir_all(&home_bin).unwrap();
    let home_ripwire = executable_script(&home_bin, "ripwire");
    let on_path = root.path().join("pathdir");
    fs::create_dir_all(&on_path).unwrap();
    let path_ripwire = executable_script(&on_path, "ripwire");

    // RIPWIRE_PATH wins over $HOME and PATH.
    assert_eq!(
        resolve_ripwire_binary(
            Some(custom.as_os_str()),
            Some(home.as_os_str()),
            Some(on_path.as_os_str())
        ),
        Some(custom.clone())
    );
    // $HOME/.local/bin is second.
    assert_eq!(
        resolve_ripwire_binary(None, Some(home.as_os_str()), Some(on_path.as_os_str())),
        Some(home_ripwire.clone())
    );
    // PATH is the last resort.
    assert_eq!(
        resolve_ripwire_binary(None, None, Some(on_path.as_os_str())),
        Some(path_ripwire.clone())
    );
    // A missing HOME is skipped, not replaced by a hardcoded one.
    assert_eq!(
        resolve_ripwire_binary(None, None, None),
        None,
        "no inputs must not resolve a hardcoded /root path"
    );

    // The old hardcoded candidate must not be reachable through HOME when
    // HOME points elsewhere: only the given home is searched.
    let other_home = root.path().join("other-home");
    fs::create_dir_all(&other_home).unwrap();
    assert_eq!(
        resolve_ripwire_binary(
            None,
            Some(other_home.as_os_str()),
            Some(on_path.as_os_str())
        ),
        Some(path_ripwire),
        "an unrelated HOME falls through to PATH"
    );
    // Unset HOME and PATH find nothing even though /root/.local/bin/ripwire
    // exists on some machines: that path is no longer a candidate.
    assert_eq!(
        resolve_ripwire_binary(None, None, Some(OsStr::new(""))),
        None
    );
}

#[test]
fn windows_env_allowlist_keeps_system_vars_and_blocks_secrets() {
    for name in [
        "SYSTEMROOT",
        "WINDIR",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "COMSPEC",
        "PATHEXT",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "HOMEDRIVE",
        "HOMEPATH",
        "OS",
        "PROCESSOR_ARCHITECTURE",
        "NUMBER_OF_PROCESSORS",
        "USERNAME",
        "PUBLIC",
        "ALLUSERSPROFILE",
    ] {
        assert!(
            is_allowed_ripwire_env_for(name, true),
            "Windows system env {name} must pass through"
        );
    }
    for name in ["PATH", "HOME", "RIPWIRE_PATH", "RIPWIRE_TRACE"] {
        assert!(is_allowed_ripwire_env_for(name, false), "{name}");
        assert!(is_allowed_ripwire_env_for(name, true), "{name}");
    }
    assert!(
        is_allowed_ripwire_env_for("ripwire_debug", true),
        "Windows env names are case-insensitive"
    );
    assert!(
        !is_allowed_ripwire_env_for("ripwire_debug", false),
        "non-Windows env names are case-sensitive"
    );
    for secret in [
        "AWS_SECRET_ACCESS_KEY",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "ESCAPE_SERVER_PASSWORD",
        "TOKEN",
    ] {
        assert!(!is_allowed_ripwire_env_for(secret, false), "{secret}");
        assert!(!is_allowed_ripwire_env_for(secret, true), "{secret}");
    }
}

#[test]
fn windows_search_candidates_follow_pathext_and_home_order() {
    let root = tempfile::TempDir::new().unwrap();
    let home = root.path().join("home");
    let path_dir = root.path().join("bin");
    fs::create_dir_all(home.join(".local").join("bin")).unwrap();
    fs::create_dir_all(&path_dir).unwrap();

    let candidates = ripwire_candidates(
        None,
        None,
        Some(home.as_os_str()),
        Some(path_dir.as_os_str()),
        Some(".EXE;.CMD"),
        true,
    );
    let home_dir = home.join(".local").join("bin");
    let home_exe = home_dir.join("ripwire.EXE");
    let home_cmd = home_dir.join("ripwire.CMD");
    let path_exe = path_dir.join("ripwire.EXE");
    let path_cmd = path_dir.join("ripwire.CMD");
    let position = |target: &PathBuf| {
        candidates
            .iter()
            .position(|candidate| candidate == target)
            .unwrap_or_else(|| panic!("missing candidate {}", target.display()))
    };
    assert!(position(&home_exe) < position(&home_cmd));
    assert!(position(&home_cmd) < position(&path_exe));
    assert!(position(&path_exe) < position(&path_cmd));
    assert!(
        candidates.contains(&home_dir.join("ripwire")),
        "bare name is kept as the final per-directory fallback"
    );
    assert!(
        candidates
            .iter()
            .all(|candidate| !candidate.ends_with("ripwire.exe")
                || candidate == &path_exe
                || candidate == &home_exe),
        "PATHEXT casing is honored"
    );

    let defaults = ripwire_candidates(None, None, None, Some(path_dir.as_os_str()), None, true);
    let names: Vec<String> = defaults
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec![
            "ripwire.COM",
            "ripwire.EXE",
            "ripwire.BAT",
            "ripwire.CMD",
            "ripwire"
        ]
    );

    let posix = ripwire_candidates(
        None,
        None,
        None,
        Some(path_dir.as_os_str()),
        Some(".EXE"),
        false,
    );
    assert_eq!(posix, vec![path_dir.join("ripwire")]);
}

#[test]
fn windows_pathext_resolution_prefers_first_extension() {
    let root = tempfile::TempDir::new().unwrap();
    let path_dir = root.path().join("bin");
    fs::create_dir_all(&path_dir).unwrap();
    for name in ["ripwire.EXE", "ripwire.CMD"] {
        let path = path_dir.join(name);
        fs::write(&path, "stub").unwrap();
        #[cfg(unix)]
        {
            let mut perms = fs::metadata(&path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).unwrap();
        }
    }
    let resolved = resolve_ripwire_binary_for(
        None,
        None,
        None,
        Some(path_dir.as_os_str()),
        Some(".EXE;.CMD"),
        true,
    );
    assert_eq!(resolved, Some(path_dir.join("ripwire.EXE")));
}

#[test]
fn windows_home_falls_back_to_userprofile() {
    assert_eq!(
        select_home(
            Some(OsStr::new("C:\\home")),
            Some(OsStr::new("C:\\Users\\u")),
            true
        ),
        Some(OsStr::new("C:\\home"))
    );
    assert_eq!(
        select_home(Some(OsStr::new("")), Some(OsStr::new("C:\\Users\\u")), true),
        Some(OsStr::new("C:\\Users\\u"))
    );
    assert_eq!(
        select_home(None, Some(OsStr::new("C:\\Users\\u")), false),
        None
    );
}

#[test]
fn invocation_flags_follow_the_measured_mode_contract() {
    let target = Path::new("/tmp/project");

    let default_map = RipwireInvocation::new(target, "", 1200, 50);
    assert_eq!(
        default_map.args,
        vec![
            "/tmp/project".to_string(),
            "--max-tokens=1200".to_string(),
            "--top-k=50".to_string()
        ]
    );

    let task_lens = RipwireInvocation::new(target, "server start", 1200, 50);
    assert_eq!(
        task_lens.args,
        vec![
            "/tmp/project".to_string(),
            "--for=server start".to_string(),
            "--token-budget=1200".to_string()
        ]
    );
    // ripwire 0.6.8 ignores both flags under --for and warns on stderr.
    assert!(
        !task_lens.args.iter().any(|arg| arg.starts_with("--top-k")),
        "--top-k is not read by --for"
    );
    assert!(
        !task_lens
            .args
            .iter()
            .any(|arg| arg.starts_with("--max-tokens")),
        "--max-tokens is not read by --for"
    );
}

#[test]
fn timeout_override_rejects_zero_and_garbage() {
    assert_eq!(
        ripwire_timeout_ms(None),
        DEFAULT_RIPWIRE_TIMEOUT_MS,
        "unset env uses the default"
    );
    assert_eq!(
        ripwire_timeout_ms(Some(OsStr::new("250"))),
        250,
        "a numeric override is honoured"
    );
    assert_eq!(
        ripwire_timeout_ms(Some(OsStr::new("0"))),
        DEFAULT_RIPWIRE_TIMEOUT_MS,
        "zero must not disable the guard"
    );
    assert_eq!(
        ripwire_timeout_ms(Some(OsStr::new("soon"))),
        DEFAULT_RIPWIRE_TIMEOUT_MS,
        "garbage falls back instead of failing"
    );
}

#[test]
fn cold_timeout_override_precedence_and_validation() {
    assert_eq!(
        ripwire_cold_timeout_ms(None, None),
        DEFAULT_RIPWIRE_COLD_TIMEOUT_MS,
        "unset cold and warm env uses 120s cold default"
    );
    assert_eq!(
        ripwire_cold_timeout_ms(Some(OsStr::new("45000")), Some(OsStr::new("5000"))),
        45_000,
        "explicit cold override wins over warm override"
    );
    assert_eq!(
        ripwire_cold_timeout_ms(None, Some(OsStr::new("250"))),
        250,
        "explicit warm override bounds cold timeout when cold env is unset"
    );
    assert_eq!(
        ripwire_cold_timeout_ms(Some(OsStr::new("0")), Some(OsStr::new("300"))),
        300,
        "zero cold override falls through to valid warm override"
    );
    assert_eq!(
        ripwire_cold_timeout_ms(Some(OsStr::new("bad")), Some(OsStr::new("0"))),
        DEFAULT_RIPWIRE_COLD_TIMEOUT_MS,
        "garbage and zero fall back to cold default"
    );
}

#[test]
fn stderr_is_trimmed_and_bounded() {
    assert_eq!(trimmed_stderr(b""), None);
    assert_eq!(trimmed_stderr(b"   \n\t"), None, "whitespace is not text");
    assert_eq!(
        trimmed_stderr(b" warning: nope \n"),
        Some("warning: nope".to_string())
    );

    let long = format!("{}END", "x".repeat(RIPWIRE_STDERR_LIMIT_BYTES));
    let trimmed = trimmed_stderr(long.as_bytes()).unwrap();
    assert!(
        trimmed.len() <= RIPWIRE_STDERR_LIMIT_BYTES + '…'.len_utf8(),
        "trimmed stderr stays bounded, got {} bytes",
        trimmed.len()
    );
    assert!(trimmed.ends_with('…'), "a cut is marked: {trimmed}");
    assert!(!trimmed.contains("END"), "the tail is dropped");

    // Multi-byte input must not panic on a non-char-boundary cut.
    let unicode = "é".repeat(RIPWIRE_STDERR_LIMIT_BYTES);
    assert!(trimmed_stderr(unicode.as_bytes()).is_some());
}

#[test]
fn compact_cli_strips_only_glossary_comments() {
    let sample = "<!-- ripwire communities schema=v1 glossary -->\n\
                  <communities>\n\
                  <!-- t=modscope glossary -->\n\
                  <community id=\"c1\"/>\n\
                  <!-- files=10 symbols=42 -->\n\
                  </communities>";
    let compacted = compact_ripwire_cli_output(sample);
    assert!(!compacted.contains("ripwire communities"));
    assert!(!compacted.contains("t=modscope"));
    assert!(compacted.contains("<community id=\"c1\"/>"));
    assert!(compacted.contains("<!-- files=10 symbols=42 -->"));

    let mock_echo = "/tmp/repo\n--max-tokens=1200\n--top-k=7\n";
    assert_eq!(compact_ripwire_cli_output(mock_echo), mock_echo);
}

#[test]
fn trim_analyze_xml_filters_prefix_and_fills_budget() {
    let xml = "<r>\
        <f p=\"src/a.rs\"><s t=\"fn\" n=\"alpha\"></s><s t=\"fn\" n=\"beta\"></s></f>\
        <f p=\"src/b.rs\"><s t=\"fn\" n=\"gamma\"></s><s t=\"fn\" n=\"delta\"></s></f>\
        <f p=\"other/c.rs\"><s t=\"fn\" n=\"zeta\"></s></f>\
        <!-- files=3 symbols=5 -->\
        <about schema=\"ripwire.map/v1\"/></r>";

    let scoped = trim_analyze_xml_to_budget(xml, Some("src"), 400, 10);
    assert!(scoped.contains("src/a.rs"));
    assert!(scoped.contains("src/b.rs"));
    assert!(!scoped.contains("other/c.rs"));
    assert!(scoped.contains("alpha"));
    assert!(scoped.contains("<!-- files=3 symbols=5 -->"));

    let capped_syms = trim_analyze_xml_to_budget(xml, None, 1200, 2);
    assert!(capped_syms.contains("src/a.rs"));
    assert!(!capped_syms.contains("src/b.rs"));
}

#[test]
fn strip_comments_preserves_rust_attributes_and_code() {
    let body = "#[derive(Debug)]\n// doc comment\npub fn run() {\n    /* block\n       comment */\n\n\n    let x = 1;\n}\n";
    let compressed = strip_comments_and_blank_runs(body);
    assert!(compressed.contains("#[derive(Debug)]"));
    assert!(!compressed.contains("doc comment"));
    assert!(!compressed.contains("block"));
    assert!(compressed.contains("pub fn run() {"));
    assert!(compressed.contains("let x = 1;"));
}
