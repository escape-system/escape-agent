//! `file:` URI conversion for LSP payloads.

use std::path::{Path, PathBuf};

use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};

/// Bytes escaped in the path component. Slash and drive-letter colon are kept
/// literal, matching what editors send.
const PATH_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'<')
    .add(b'>')
    .add(b'`')
    .add(b'#')
    .add(b'?')
    .add(b'{')
    .add(b'}')
    .add(b'|')
    .add(b'^')
    .add(b'[')
    .add(b']')
    .add(b'%')
    .add(b'\\');

/// Convert an absolute path to a percent-encoded `file:` URI.
///
/// `<` and `>` are legal in the LSP `DocumentUri` but escaped for safety.
#[must_use]
pub fn path_to_uri(path: &Path) -> String {
    path_to_uri_for(path, cfg!(windows))
}

fn path_to_uri_for(path: &Path, windows: bool) -> String {
    let text = if windows {
        path.to_string_lossy().replace('\\', "/")
    } else {
        path.to_string_lossy().into_owned()
    };
    if !windows {
        let with_slash = if text.starts_with('/') {
            text
        } else {
            format!("/{text}")
        };
        return format!("file://{}", utf8_percent_encode(&with_slash, PATH_SET));
    }
    // Verbatim paths from `canonicalize`: `\\?\C:\...` and `\\?\UNC\...`.
    let unbiased = text.strip_prefix("//?/").unwrap_or(&text);
    if let Some(unc) = unbiased.strip_prefix("UNC/") {
        return format!("file://{}", utf8_percent_encode(unc, PATH_SET));
    }
    let text = unbiased.strip_prefix("//./").unwrap_or(unbiased);
    if let Some(unc) = text.strip_prefix("//") {
        // `\\server\share\file` becomes `file://server/share/file`.
        return format!("file://{}", utf8_percent_encode(unc, PATH_SET));
    }
    let with_slash = if text.starts_with('/') {
        text.to_owned()
    } else {
        format!("/{text}")
    };
    format!("file://{}", utf8_percent_encode(&with_slash, PATH_SET))
}

/// Parse a `file:` URI back to a path. Returns `None` for other schemes.
#[must_use]
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    uri_to_path_for(uri, cfg!(windows))
}

fn uri_to_path_for(uri: &str, windows: bool) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = match rest.strip_prefix("localhost") {
        Some(after) if after.is_empty() || after.starts_with('/') => after,
        _ => rest,
    };
    let decoded = percent_decode_str(rest).decode_utf8().ok()?;
    let decoded = decoded.as_ref();
    if !windows {
        return Some(PathBuf::from(decoded));
    }
    if let Some(unc) = decoded.strip_prefix("//") {
        // `file:////server/share` keeps the authority in the path component.
        let unc = unc.trim_start_matches('/');
        return Some(PathBuf::from(format!("\\\\{}", unc.replace('/', "\\"))));
    }
    let without_slash = decoded.strip_prefix('/').unwrap_or(decoded);
    // `C:/x` (possibly `C%3A/x` decoded) becomes `C:\x`.
    let mut chars = without_slash.chars();
    let is_drive = matches!(chars.next(), Some(letter) if letter.is_ascii_alphabetic())
        && chars.next() == Some(':');
    if is_drive {
        return Some(PathBuf::from(without_slash.replace('/', "\\")));
    }
    if decoded.starts_with('/') {
        return Some(PathBuf::from(decoded.replace('/', "\\")));
    }
    // `file://server/share/x` (no localhost authority) is a UNC path.
    Some(PathBuf::from(format!("\\\\{}", decoded.replace('/', "\\"))))
}

/// Whether the URI addresses a local file.
#[must_use]
pub fn is_file_uri(uri: &str) -> bool {
    uri.starts_with("file://")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_paths_round_trip() {
        let path = if cfg!(windows) {
            PathBuf::from("C:\\work dir\\caf\u{e9}.rs")
        } else {
            PathBuf::from("/work dir/caf\u{e9}.rs")
        };
        let uri = path_to_uri(&path);
        assert!(uri.starts_with("file:///"), "{uri}");
        assert!(uri.contains("%20"), "{uri}");
        assert!(!uri.contains(' '), "{uri}");
        assert_eq!(uri_to_path(&uri).as_deref(), Some(path.as_path()));
    }

    #[test]
    fn reserved_characters_are_escaped() {
        let path = if cfg!(windows) {
            PathBuf::from("C:\\a#b?c%d\\x.rs")
        } else {
            PathBuf::from("/a#b?c%d/x.rs")
        };
        let uri = path_to_uri(&path);
        assert!(uri.contains("%23"), "{uri}");
        assert!(uri.contains("%3F"), "{uri}");
        assert!(uri.contains("%25"), "{uri}");
        assert_eq!(uri_to_path(&uri).as_deref(), Some(path.as_path()));
    }

    #[test]
    fn rejects_non_file_uris() {
        assert!(uri_to_path("https://example.com/a.rs").is_none());
        assert!(!is_file_uri("https://example.com"));
    }

    #[test]
    fn empty_path_is_still_a_file_uri() {
        assert!(path_to_uri(Path::new("")).starts_with("file://"));
    }

    #[test]
    fn windows_drive_paths_convert_both_ways() {
        let path = PathBuf::from("C:\\work dir\\caf\u{e9}.rs");
        let uri = path_to_uri_for(&path, true);
        assert_eq!(uri, "file:///C:/work%20dir/caf%C3%A9.rs");
        assert_eq!(uri_to_path_for(&uri, true), Some(path));

        // Percent-encoded drive colon and lowercase drive letters.
        assert_eq!(
            uri_to_path_for("file:///C%3A/Users/me/a.rs", true),
            Some(PathBuf::from(r"C:\Users\me\a.rs"))
        );
        assert_eq!(
            uri_to_path_for("file:///c:/x/y.rs", true),
            Some(PathBuf::from(r"c:\x\y.rs"))
        );
        assert_eq!(
            uri_to_path_for("file://localhost/C:/x.rs", true),
            Some(PathBuf::from(r"C:\x.rs"))
        );
        // Drive-less rooted URIs keep their leading separator.
        assert_eq!(
            uri_to_path_for("file:///workspace/a.rs", true),
            Some(PathBuf::from(r"\workspace\a.rs"))
        );
    }

    #[test]
    fn windows_verbatim_and_unc_paths_convert() {
        let uri = path_to_uri_for(Path::new(r"\\?\C:\work\a.rs"), true);
        assert_eq!(uri, "file:///C:/work/a.rs");
        assert_eq!(
            uri_to_path_for(&uri, true),
            Some(PathBuf::from(r"C:\work\a.rs"))
        );

        let uri = path_to_uri_for(Path::new(r"\\server\share\a b.rs"), true);
        assert_eq!(uri, "file://server/share/a%20b.rs");
        assert_eq!(
            uri_to_path_for(&uri, true),
            Some(PathBuf::from(r"\\server\share\a b.rs"))
        );

        let uri = path_to_uri_for(Path::new(r"\\?\UNC\server\share\a.rs"), true);
        assert_eq!(uri, "file://server/share/a.rs");
        assert_eq!(
            uri_to_path_for("file:////server/share/a.rs", true),
            Some(PathBuf::from(r"\\server\share\a.rs"))
        );
    }

    #[test]
    fn unix_paths_keep_their_shape() {
        let uri = path_to_uri_for(Path::new("/work dir/x.rs"), false);
        assert_eq!(uri, "file:///work%20dir/x.rs");
        assert_eq!(
            uri_to_path_for(&uri, false),
            Some(PathBuf::from("/work dir/x.rs"))
        );
        // Backslash is a literal filename byte on Unix, not a separator.
        let uri = path_to_uri_for(Path::new(r"/a\b"), false);
        assert_eq!(uri, "file:///a%5Cb");
        assert_eq!(uri_to_path_for(&uri, false), Some(PathBuf::from(r"/a\b")));
    }
}
