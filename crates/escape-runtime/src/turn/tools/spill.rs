use std::io::Write as _;
use std::path::Path;

const MAX_SPILL_PREFIX_CHARS: usize = 64;

pub(super) fn spill_tool_output(directory: &str, call_id: &str, text: &str) -> Option<String> {
    let prefix = spill_prefix(call_id);
    let primary_dir = Path::new(directory)
        .join(".escape-agent")
        .join("tool-output");
    if let Ok(path) = write_spill_file(&primary_dir, &prefix, text) {
        return Some(path);
    }
    let fallback_dir = std::env::temp_dir().join("escape-tool-output");
    write_spill_file(&fallback_dir, &prefix, text).ok()
}

fn spill_prefix(call_id: &str) -> String {
    let sanitized: String = call_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .take(MAX_SPILL_PREFIX_CHARS)
        .collect();
    if sanitized.is_empty() {
        format!("tool-{}-", escape_types::now_millis())
    } else {
        format!("{sanitized}-")
    }
}

fn ensure_spill_dir(dir: &Path) -> std::io::Result<()> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    match builder.create(dir) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "spill directory must be a non-symlink directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

fn write_spill_file(dir: &Path, prefix: &str, text: &str) -> std::io::Result<String> {
    ensure_spill_dir(dir)?;
    let mut file = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".txt")
        .tempfile_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(text.as_bytes())?;
    file.flush()?;
    let (_handle, path) = file.keep().map_err(|err| err.error)?;
    Ok(path.to_string_lossy().into_owned())
}

pub(super) fn char_boundary_end(text: &str, max_chars: usize) -> usize {
    text.char_indices()
        .nth(max_chars)
        .map_or(text.len(), |(idx, _)| idx)
}

pub(super) fn char_boundary_tail(text: &str, tail_chars: usize) -> usize {
    let total = text.chars().count();
    let skip = total.saturating_sub(tail_chars);
    text.char_indices().nth(skip).map_or(0, |(idx, _)| idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spill_creates_unique_atomic_files_without_following_symlinks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sentinel = dir.path().join("sentinel.txt");
        std::fs::write(&sentinel, "do-not-overwrite").expect("sentinel");

        let spill_dir = dir.path().join(".escape-agent").join("tool-output");
        std::fs::create_dir_all(&spill_dir).expect("spill dir");
        let predictable = spill_dir.join("call_1.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&sentinel, &predictable).expect("symlink");
        #[cfg(not(unix))]
        std::fs::write(&predictable, "existing").expect("existing");

        let first =
            spill_tool_output(&dir.path().to_string_lossy(), "call_1", "payload one").unwrap();
        let second =
            spill_tool_output(&dir.path().to_string_lossy(), "call_1", "payload two").unwrap();

        assert_ne!(first, second);
        assert_ne!(first, predictable.to_string_lossy());
        assert_ne!(second, predictable.to_string_lossy());
        assert_eq!(
            std::fs::read_to_string(&sentinel).unwrap(),
            "do-not-overwrite"
        );
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "payload one");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "payload two");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_meta = std::fs::symlink_metadata(&first).expect("file meta");
            assert!(!file_meta.file_type().is_symlink());
            assert_eq!(file_meta.permissions().mode() & 0o777, 0o600);
            let dir_meta = std::fs::symlink_metadata(&spill_dir).expect("dir meta");
            assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn spill_fallback_dir_uses_owner_only_permissions() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Regular file blocks creating `<file>/.escape-agent/tool-output`, forcing fallback.
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, "x").expect("blocker");

        let path = spill_tool_output(&blocker.to_string_lossy(), "fallback_call", "data")
            .expect("fallback spill");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "data");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_meta = std::fs::symlink_metadata(&path).expect("file meta");
            assert_eq!(file_meta.permissions().mode() & 0o777, 0o600);
            let parent = Path::new(&path).parent().expect("parent");
            let dir_meta = std::fs::symlink_metadata(parent).expect("dir meta");
            assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);
        }
        let _ = std::fs::remove_file(&path);
    }
}
