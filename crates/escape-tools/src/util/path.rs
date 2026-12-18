use std::fs;
use std::path::{Component, Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};

use crate::ToolContext;

pub fn resolve(ctx: &ToolContext, input: &str) -> PathBuf {
    resolve_from(&ctx.directory, input)
}

pub fn resolve_from(base: &Path, input: &str) -> PathBuf {
    let path = Path::new(input);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

/// Replace path separators with `/` for wire output.
pub fn slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Display `target` relative to `base`, using `/` separators. Leaves the
/// location (for example an authorised absolute search root) fall back to a
/// slashed absolute path.
pub fn relative_display(base: &Path, target: &Path) -> String {
    let base = lexical_absolute(base);
    let target = lexical_absolute(target);
    let base_components: Vec<Component<'_>> = base.components().collect();
    let target_components: Vec<Component<'_>> = target.components().collect();

    let mut common = 0;
    while common < base_components.len()
        && common < target_components.len()
        && base_components[common] == target_components[common]
    {
        common += 1;
    }

    // Different roots (for example two Windows drives) cannot be relativized.
    if common == 0 && target.is_absolute() {
        return slash(&target);
    }

    let mut out = PathBuf::new();
    for _ in common..base_components.len() {
        out.push("..");
    }
    for component in &target_components[common..] {
        out.push(component.as_os_str());
    }
    if out.as_os_str().is_empty() {
        ".".to_string()
    } else {
        slash(&out)
    }
}

pub(super) fn lexical_absolute(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Glob matcher with ripgrep's basename semantics: patterns without a `/`
/// match the file name at any depth, patterns with one match the whole
/// root-relative path.
#[derive(Debug, Clone)]
pub struct PathGlob {
    matcher: GlobMatcher,
    basename: bool,
}

impl PathGlob {
    pub fn new(pattern: &str) -> Result<Self, String> {
        let basename = !pattern.contains('/');
        let matcher = GlobBuilder::new(pattern)
            .literal_separator(!basename)
            .build()
            .map_err(|error| error.to_string())?
            .compile_matcher();
        Ok(Self { matcher, basename })
    }

    pub fn is_match(&self, relative: &str) -> bool {
        if self.basename {
            Path::new(relative)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| self.matcher.is_match(name))
        } else {
            self.matcher.is_match(relative)
        }
    }
}

/// Format a missing-path error message and append nearby non-secret entries
/// from the nearest existing ancestor directory when available.
pub fn missing_path_message(
    base: Option<&Path>,
    target: &Path,
    display: &str,
    prefix: &str,
) -> String {
    let mut message = format!("{prefix}: {display}");
    let Some((ancestor, missing_tail)) = nearest_existing_ancestor(base, target) else {
        return message;
    };
    if let Ok(meta) = fs::metadata(&ancestor)
        && !meta.is_dir()
    {
        let ancestor_display = match base {
            Some(root) => relative_display(root, &ancestor),
            None => slash(&ancestor),
        };
        let _ = std::fmt::Write::write_fmt(
            &mut message,
            format_args!("\nAncestor path is a file, not a directory: {ancestor_display}"),
        );
        return message;
    }

    let Ok(read_dir) = fs::read_dir(&ancestor) else {
        return message;
    };
    let needle = missing_tail
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&missing_tail)
        .to_ascii_lowercase();
    let needle_stem = Path::new(&needle)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&needle)
        .to_owned();

    let mut candidates: Vec<(u8, String)> = Vec::new();
    for entry in read_dir.take(150).flatten() {
        let path = entry.path();
        if crate::sandbox::is_protected_secret_path(&path) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let is_dir = entry.file_type().is_ok_and(|ft| ft.is_dir());
        let formatted = if is_dir {
            format!("{name}/")
        } else {
            name.clone()
        };
        let low = name.to_ascii_lowercase();
        let score = if !needle.is_empty() && low == needle {
            4
        } else if !needle_stem.is_empty()
            && (low.starts_with(&needle_stem) || low.contains(&needle_stem))
        {
            3
        } else if !needle.is_empty() && shared_prefix_len(&low, &needle) >= 3 {
            2
        } else {
            u8::from(is_dir)
        };
        candidates.push((score, formatted));
    }
    if candidates.is_empty() {
        return message;
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let shown: Vec<String> = candidates.into_iter().take(8).map(|(_, s)| s).collect();
    let ancestor_display = match base {
        Some(root) => relative_display(root, &ancestor),
        None => slash(&ancestor),
    };
    let _ = std::fmt::Write::write_fmt(
        &mut message,
        format_args!(
            "\nNearby existing entries in {ancestor_display}: {}",
            shown.join(", ")
        ),
    );
    message
}

fn nearest_existing_ancestor(base: Option<&Path>, target: &Path) -> Option<(PathBuf, String)> {
    let abs_target = lexical_absolute(target);
    let abs_base = base.map(lexical_absolute);
    let mut cur = abs_target.parent()?.to_path_buf();
    for _ in 0..4 {
        if let Some(root) = &abs_base
            && !cur.starts_with(root)
        {
            if root.exists() {
                let tail = abs_target.strip_prefix(root).map(slash).unwrap_or_default();
                return Some((root.clone(), tail));
            }
            return None;
        }
        if cur.exists() {
            let tail = abs_target.strip_prefix(&cur).map(slash).unwrap_or_default();
            return Some((cur, tail));
        }
        if !cur.pop() {
            break;
        }
    }
    None
}

fn shared_prefix_len(a: &str, b: &str) -> usize {
    a.chars()
        .zip(b.chars())
        .take_while(|(ca, cb)| ca == cb)
        .count()
}
