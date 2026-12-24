//! Shared captured output tail reading and state labels for jobs.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use escape_jobs::JobState;
use escape_tools::util;

use super::{MAX_BYTES, MAX_LINES};

/// Captured trailing output slice.
#[derive(Debug, Clone)]
pub struct Tail {
    /// Trailing UTF-8 text.
    pub text: String,
    /// Whether bytes or lines exceeded the preview cap.
    pub truncated: bool,
}

/// Reads at most `MAX_BYTES` / `MAX_LINES` from the end of `path`.
pub fn read_tail(path: &Path) -> io::Result<Tail> {
    let length = fs::metadata(path)?.len();
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(length.saturating_sub(MAX_BYTES as u64)))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let tail = String::from_utf8_lossy(&bytes).into_owned();
    let mut lines: Vec<&str> = tail.split('\n').collect();
    if tail.ends_with('\n') {
        lines.pop();
    }
    let total = util::count_lines(path)?;
    let truncated = length > MAX_BYTES as u64 || total > MAX_LINES;
    let text = if lines.len() > MAX_LINES {
        lines[lines.len() - MAX_LINES..].join("\n")
    } else {
        tail
    };
    Ok(Tail { text, truncated })
}

/// Reads a compact preview (`max_lines` / `max_bytes`) for async completion notifications.
/// Reads only the trailing bytes so large logs never trigger a full-file line scan.
pub fn read_compact_tail(path: &Path, max_lines: usize, max_bytes: usize) -> Option<String> {
    if max_lines == 0 || max_bytes == 0 {
        return None;
    }
    let length = fs::metadata(path).ok()?.len();
    let window = max_bytes.saturating_mul(2).clamp(4096, MAX_BYTES) as u64;
    let start_offset = length.saturating_sub(window);
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(start_offset)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let mut byte_offset = 0;
    if start_offset > 0 {
        while byte_offset < bytes.len() && (bytes[byte_offset] & 0b1100_0000) == 0b1000_0000 {
            byte_offset += 1;
        }
    }
    let tail = String::from_utf8_lossy(&bytes[byte_offset..]);
    let trimmed = tail.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    let mut snippet = lines[start..].join("\n");
    if snippet.len() > max_bytes {
        let mut idx = snippet.len().saturating_sub(max_bytes);
        while !snippet.is_char_boundary(idx) && idx < snippet.len() {
            idx += 1;
        }
        snippet = format!("...\n{}", &snippet[idx..]);
    }
    Some(snippet)
}

pub(crate) fn tail_body(tail: Tail) -> String {
    if tail.text.is_empty() {
        "(no output)".to_owned()
    } else if tail.truncated {
        format!(
            "{}\n\n[truncated to the last {} lines / {} KiB]",
            tail.text,
            MAX_LINES,
            MAX_BYTES / 1024
        )
    } else {
        tail.text
    }
}

pub(crate) fn status_name(state: &JobState) -> &'static str {
    state.label()
}

pub(crate) fn status_exit(state: &JobState) -> Option<i32> {
    match state {
        JobState::Succeeded { exit } | JobState::Failed { exit, .. } => Some(*exit),
        _ => None,
    }
}
