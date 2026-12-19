use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::body::to_bytes;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use escape_server::AppState;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::Value;
use tower::ServiceExt;

pub(crate) struct Harness {
    _base: tempfile::TempDir,
    pub(crate) root: PathBuf,
    pub(crate) outside: PathBuf,
    pub(crate) state: AppState,
}

pub(crate) fn harness() -> Harness {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("project");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::create_dir_all(root.join("adir")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::create_dir_all(root.join("nested_dir")).unwrap();
    std::fs::write(root.join("text.txt"), "hello world").unwrap();
    std::fs::write(root.join("empty.txt"), "").unwrap();
    std::fs::write(root.join("binary.bin"), [0u8, 1, 2, 255]).unwrap();
    std::fs::write(root.join("zebra.txt"), "z").unwrap();
    std::fs::write(root.join("Alpha.txt"), "a").unwrap();
    std::fs::write(root.join("sub").join("nested.txt"), "nested").unwrap();
    std::fs::write(root.join("src").join("nested.rs"), "fn main() {}").unwrap();
    std::fs::write(root.join("docs").join("nested.md"), "# nested").unwrap();
    std::fs::write(root.join("nested_dir").join("inner.txt"), "inner").unwrap();
    std::fs::write(root.join("ignored.txt"), "ignored").unwrap();
    std::fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
    std::fs::write(root.join(".hidden.txt"), "hidden").unwrap();
    std::fs::write(root.join("big.bin"), vec![7u8; 1024]).unwrap();
    let outside = base.path().join("secret.txt");
    std::fs::write(&outside, "secret").unwrap();

    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        root.clone(),
    );

    Harness {
        _base: base,
        root,
        outside,
        state,
    }
}

pub(crate) async fn request(
    app: &axum::Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, headers, bytes.to_vec())
}

pub(crate) async fn get(app: &axum::Router, uri: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
    request(app, Method::GET, uri, &[]).await
}

pub(crate) fn json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

pub(crate) fn path_uri(path: &Path) -> String {
    // Test paths only contain ASCII; encode spaces defensively.
    path.to_string_lossy()
        .replace('\\', "/")
        .replace(' ', "%20")
}

/// Render an absolute path the way the fs routes do: without Windows' `\\?\`
/// verbatim prefix.
pub(crate) fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text.into_owned()
    }
}

pub(crate) fn create_file_symlink(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    }
}

pub(crate) fn create_dir_link(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
}

pub(crate) fn entry_dir(body: &Value, name: &str) -> bool {
    body["data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == name && entry["type"] == "directory")
}
