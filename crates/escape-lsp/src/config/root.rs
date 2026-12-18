//! Executable lookup and project root marker resolution.

use std::path::{Path, PathBuf};

/// Resolve `program` to an executable file, searching the project's
/// `node_modules/.bin` first and then `PATH`.
#[must_use]
pub fn resolve_executable(program: &str, root: &Path) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    let looks_like_path = program.contains('/') || program.contains('\\');
    if looks_like_path {
        let candidate = Path::new(program);
        let candidate = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            root.join(candidate)
        };
        return candidate.is_file().then_some(candidate);
    }

    let mut directories = Vec::new();
    let mut cursor = Some(root);
    while let Some(directory) = cursor {
        directories.push(directory.join("node_modules").join(".bin"));
        cursor = directory.parent();
    }
    if let Some(path) = std::env::var_os("PATH") {
        directories.extend(std::env::split_paths(&path));
    }

    let candidates = executable_names(program);
    for directory in directories {
        for name in &candidates {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn executable_names(program: &str) -> Vec<String> {
    let mut names = vec![program.to_owned()];
    if cfg!(windows) {
        let already_has_extension = Path::new(program).extension().is_some();
        if !already_has_extension {
            let path_ext =
                std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
            for extension in path_ext.split(';').filter(|part| !part.is_empty()) {
                names.push(format!("{program}{}", extension.to_ascii_lowercase()));
            }
        }
    }
    names
}

/// Nearest project root for a language server, found by walking up from the
/// file towards `workspace_root`.
#[must_use]
pub fn resolve_root(server_id: &str, file: &Path, workspace_root: &Path) -> PathBuf {
    let markers = root_markers(server_id);
    let workspace_root = canonical_or_owned(workspace_root);
    find_marker_dir(markers, file, &workspace_root).unwrap_or(workspace_root)
}

/// Whether an explicit marker for `server_id` exists anywhere between `file` and
/// `workspace_root`.
pub(crate) fn has_explicit_root_marker(
    server_id: &str,
    file: &Path,
    workspace_root: &Path,
) -> bool {
    let workspace_root = canonical_or_owned(workspace_root);
    find_marker_dir(root_markers(server_id), file, &workspace_root).is_some()
}

fn find_marker_dir(markers: &[&str], file: &Path, workspace_root: &Path) -> Option<PathBuf> {
    let start = file.parent().map(canonical_or_owned);
    let mut cursor = start.as_deref();
    while let Some(directory) = cursor {
        if has_marker(directory, markers) {
            return Some(directory.to_path_buf());
        }
        if directory == workspace_root {
            break;
        }
        cursor = directory.parent();
    }
    None
}

fn has_marker(directory: &Path, markers: &[&str]) -> bool {
    markers.iter().any(|marker| {
        if let Some(file) = marker.strip_suffix("[workspace]") {
            // `Cargo.toml[workspace]`: only a manifest that declares a
            // workspace roots rust-analyzer; member manifests are skipped so
            // one server serves the whole workspace.
            return std::fs::read_to_string(directory.join(file)).is_ok_and(|text| {
                text.lines()
                    .any(|line| line.trim_start().starts_with("[workspace"))
            });
        }
        if let Some(suffix) = marker.strip_prefix('*') {
            return std::fs::read_dir(directory).is_ok_and(|entries| {
                entries.filter_map(Result::ok).any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .ends_with(&suffix.to_ascii_lowercase())
                })
            });
        }
        directory.join(marker).exists()
    })
}

fn canonical_or_owned(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn root_markers(server_id: &str) -> &'static [&'static str] {
    match server_id {
        "rust" => &["Cargo.toml[workspace]"],
        "deno" => &["deno.json", "deno.jsonc"],
        "typescript" | "vue" | "svelte" | "astro" | "eslint" | "oxlint" | "biome" => {
            &["tsconfig.json", "jsconfig.json", "package.json"]
        }
        "gopls" => &["go.mod"],
        "pyright" | "ty" => &[
            "pyproject.toml",
            "setup.py",
            "setup.cfg",
            "requirements.txt",
            "pyrightconfig.json",
        ],
        "ruby-lsp" => &["Gemfile", ".ruby-version"],
        "elixir-ls" => &["mix.exs"],
        "zls" => &["build.zig"],
        "csharp" | "fsharp" | "razor" => &["*.csproj", "*.fsproj", "*.sln"],
        "jdtls" => &[
            "pom.xml",
            "build.gradle",
            "build.gradle.kts",
            "settings.gradle",
            ".git",
        ],
        "kotlin-ls" => &["build.gradle.kts", "settings.gradle.kts", "build.gradle"],
        "dart" => &["pubspec.yaml"],
        "ocaml-lsp" => &["dune-project", "dune"],
        "terraform" => &[".terraform", "*.tf"],
        "gleam" => &["gleam.toml"],
        "clojure-lsp" => &["deps.edn", "project.clj"],
        "nixd" => &["flake.nix", "default.nix"],
        "haskell-language-server" => &["*.cabal", "stack.yaml", "cabal.project"],
        "julials" => &["Project.toml", "JuliaProject.toml"],
        _ => &[".git"],
    }
}
