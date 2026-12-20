//! `read` tool: numbered text pages, whole-file reads, directory listings and media.

#[cfg(test)]
mod tests;

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{Value, json};

use crate::util;
use crate::{Tool, ToolContext, ToolError, ToolResult};

pub const MAX_READ_LINES: usize = 2_000;
pub const MAX_READ_BYTES: usize = 50 * 1024;
/// Hard ceiling for inline image/PDF media reads (10 MiB raw ≈ 13.3 MiB base64 in JSON),
/// aligned with provider and ACP attachment limits.
pub const MAX_MEDIA_BYTES: u64 = 10 * 1024 * 1024;
/// Hard ceiling for a whole-file read. Larger files must be searched with
/// `grep` (or read in bounded sections by another tool).
pub const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_LINE_LENGTH: usize = 2_000;
const MAX_HEAVY_LINE_LENGTH: usize = 32_768;
const MAX_WHOLE_DIR_ENTRIES: usize = 10_000;
/// Bytes inspected to decide whether a file is image/PDF media.
const MEDIA_SNIFF_BYTES: usize = 16;

#[derive(Debug, Default, Clone, Copy)]
pub struct ReadTool;

#[async_trait]
impl Tool for ReadTool {
    fn name(&self) -> &str {
        "read"
    }

    fn description(&self) -> &str {
        "Read the contents of a file or directory. Supports text files, images, and PDFs. Images and PDFs are presented directly to the model. Each text line is prefixed by its 1-based line number as <line>: <content>. The prefix is for reference and is not part of the file content. Directory entries are returned one per line. Use offset and limit to read large files or directories in sections, or pass `whole: true` (automatic for Heavy mode) to read complete untruncated files."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "File or directory to read"
                },
                "offset": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "The line or directory entry to start reading from (1-based)"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "The maximum number of lines or directory entries to read (defaults to and capped at 2000 unless reading whole)"
                },
                "whole": {
                    "type": "boolean",
                    "description": "Read the entire file without 50 KB / 2000-line pagination (automatic for `heavy` agent and Primary Heavy mode; ignored when `offset` or `limit` is set)."
                }
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    #[allow(clippy::too_many_lines)] // Read dispatch plus formatting stays in one place.
    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let path = util::required_string(&input, "path")?;
        let offset = util::optional_u64(&input, "offset")?;
        let limit = util::optional_u64(&input, "limit")?;
        let requested_whole = match input.get("whole") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(flag)) => Some(*flag),
            Some(_) => return Err(ToolError::new("`whole` must be a boolean")),
        };
        let whole_mode =
            offset.is_none() && limit.is_none() && requested_whole.unwrap_or(ctx.whole_read);
        let directory = ctx.directory.clone();
        let absolute = util::resolve(ctx, &path);
        if crate::sandbox::is_protected_secret_path(&absolute) {
            return Err(ToolError::new(format!(
                "Access denied: tool `read` may not access protected credential artifact `{path}`."
            )));
        }

        tokio::task::spawn_blocking(move || {
            execute_read_sync(&directory, &absolute, &path, offset, limit, whole_mode)
        })
        .await
        .map_err(|error| ToolError::new(format!("Read task failed: {error}")))?
    }
}

#[allow(clippy::too_many_lines)] // Single synchronous filesystem read/paginate flow on blocking pool.
fn execute_read_sync(
    directory: &Path,
    absolute: &Path,
    path: &str,
    offset: Option<u64>,
    limit: Option<u64>,
    whole_mode: bool,
) -> Result<ToolResult, ToolError> {
    let metadata = match fs::metadata(absolute) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(ToolError::new(util::missing_path_message(
                Some(directory),
                absolute,
                path,
                "File not found",
            )));
        }
        Err(error) => {
            return Err(ToolError::new(format!("Unable to read {path}: {error}")));
        }
    };

    if metadata.is_dir() {
        return list_directory(path, absolute, offset, limit, whole_mode);
    }
    if !metadata.is_file() {
        return Err(non_regular(path));
    }

    let mut file = File::open(absolute)
        .map_err(|error| ToolError::new(format!("Unable to read {path}: {error}")))?;
    let metadata = file
        .metadata()
        .map_err(|error| ToolError::new(format!("Unable to read {path}: {error}")))?;
    if !metadata.is_file() {
        return Err(non_regular(path));
    }

    let display_path = Path::new(path);
    let bytes = read_prefix(&mut file, path)?;
    if bytes.is_empty() {
        if is_pdf_extension(display_path) {
            return Err(empty_media(path, "PDF"));
        }
        if is_raster_image_extension(display_path) {
            return Err(empty_media(path, "image"));
        }
    }
    let media = media_mime(&bytes);
    let is_media = media.is_some();
    let byte_limit = if is_media {
        MAX_MEDIA_BYTES
    } else {
        MAX_FILE_BYTES
    };
    if metadata.len() > byte_limit {
        return Err(if is_media {
            media_too_large(path, metadata.len(), byte_limit)
        } else {
            too_large(path, metadata.len(), byte_limit)
        });
    }
    let bytes = read_bounded(file, bytes, byte_limit)
        .map_err(|error| ToolError::new(format!("Unable to read {path}: {error}")))?;
    let observed = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if observed > byte_limit {
        return Err(if is_media {
            media_too_large(path, observed, byte_limit)
        } else {
            too_large(path, observed, byte_limit)
        });
    }

    if let Some(mime) = media {
        if mime.starts_with("image/") {
            if is_svg_extension(display_path) || is_svg_extension(absolute) {
                return Err(svg_rejected(path, "has an SVG extension"));
            }
            if contains_svg_payload(&bytes) {
                return Err(svg_rejected(path, "contains SVG markup"));
            }
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let uri = format!("data:{mime};base64,{encoded}");
        let label = if mime == "application/pdf" {
            "PDF read successfully"
        } else {
            "Image read successfully"
        };
        let file_name = display_path
            .file_name()
            .or_else(|| absolute.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty());
        let mut file_part = json!({"type": "file", "uri": uri, "mime": mime});
        if let Some(name) = file_name
            && let Some(obj) = file_part.as_object_mut()
        {
            obj.insert("name".to_string(), Value::String(name));
        }
        return Ok(ToolResult::new(
            Some(label.to_string()),
            Some(json!([
                {"type": "text", "text": label},
                file_part
            ])),
            Some(json!({"truncated": false})),
        ));
    }

    if is_raster_image_extension(display_path) && looks_like_svg_document(&bytes) {
        return Err(svg_rejected(path, "contains SVG markup"));
    }

    if bytes.contains(&0) {
        return Err(ToolError::new(format!("Cannot read binary file: {path}")));
    }

    let text = String::from_utf8_lossy(&bytes);
    let lines = split_lines(&text);
    let line_cap = if whole_mode {
        MAX_HEAVY_LINE_LENGTH
    } else {
        MAX_LINE_LENGTH
    };

    let paged =
        !whole_mode && (offset.is_some() || limit.is_some() || bytes.len() > MAX_READ_BYTES);
    if !paged {
        let mut output = String::new();
        if lines.is_empty() {
            let _ = write!(output, "Read file {path}, 0 lines");
        } else {
            let _ = write!(output, "Read file {path}, lines 1-{}", lines.len());
            for (index, line) in lines.iter().enumerate() {
                let _ = write!(output, "\n{}: {}", index + 1, clamp_line(line, line_cap));
            }
        }
        return Ok(ToolResult::new(
            Some(output),
            None,
            Some(json!({
                "truncated": false,
                "whole": whole_mode,
                "lines": lines.len(),
            })),
        ));
    }

    let start = util::to_usize(offset.unwrap_or(1).max(1));
    let requested = limit
        .map_or(MAX_READ_LINES, |value| {
            if value == 0 {
                MAX_READ_LINES
            } else {
                util::to_usize(value)
            }
        })
        .min(MAX_READ_LINES);

    let mut selected: Vec<String> = Vec::new();
    let mut size = 0usize;
    let mut next: Option<usize> = None;

    for (index, line) in lines.iter().enumerate().skip(start - 1) {
        let number = index + 1;
        if selected.len() >= requested || size >= MAX_READ_BYTES {
            next = Some(number);
            break;
        }
        let clamped = clamp_line(line, line_cap);
        let line_size = clamped.len() + usize::from(!selected.is_empty());
        if size + line_size > MAX_READ_BYTES {
            next = Some(number);
            break;
        }
        selected.push(clamped);
        size += line_size;
    }

    let total = lines.len();
    if selected.is_empty() && start != 1 {
        return Err(ToolError::new(format!(
            "Offset {start} is out of range for this file ({total} {})",
            if total == 1 { "line" } else { "lines" }
        )));
    }

    let mut output = String::new();
    if selected.is_empty() {
        let _ = write!(output, "Read file {path}, 0 lines");
    } else {
        let _ = write!(
            output,
            "Read file {path}, lines {start}-{} of {total}",
            start + selected.len() - 1
        );
        for (index, line) in selected.iter().enumerate() {
            let _ = write!(output, "\n{}: {}", start + index, line);
        }
    }
    if let Some(next) = next {
        let _ = write!(
            output,
            "\n[Output truncated. Continue reading with offset: {next}]"
        );
    }

    Ok(ToolResult::new(
        Some(output),
        None,
        Some(json!({"truncated": next.is_some(), "lines": total})),
    ))
}

fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    if text.ends_with('\n') {
        lines.pop();
    }
    lines
}

fn clamp_line(line: &str, max_len: usize) -> String {
    if line.chars().count() > max_len {
        let head: String = line.chars().take(max_len).collect();
        format!("{head}... (line truncated to {max_len} chars)")
    } else {
        line.to_string()
    }
}

fn media_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else {
        None
    }
}

fn non_regular(display: &str) -> ToolError {
    ToolError::new(format!(
        "Cannot read non-regular file (device, FIFO, socket or directory): {display}"
    ))
}

fn has_extension(path: &Path, exts: &[&str]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            exts.iter()
                .any(|candidate| ext.eq_ignore_ascii_case(candidate))
        })
}

fn is_raster_image_extension(path: &Path) -> bool {
    has_extension(
        path,
        &[
            "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "heic", "heif", "avif",
            "ico",
        ],
    )
}

fn is_svg_extension(path: &Path) -> bool {
    has_extension(path, &["svg", "svgz"])
}

fn is_pdf_extension(path: &Path) -> bool {
    has_extension(path, &["pdf"])
}

fn starts_with_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && haystack[..needle.len()].eq_ignore_ascii_case(needle)
}

/// Scans the full raw byte buffer (not just head/tail windows) for embedded SVG
/// markup or namespace identifiers so raster+SVG polyglots cannot bypass checks.
fn contains_svg_payload(bytes: &[u8]) -> bool {
    const SVG_NS: &[u8] = b"http://www.w3.org/2000/svg";
    const DOCTYPE_SVG: &[u8] = b"<!doctype svg";
    for (idx, &byte) in bytes.iter().enumerate() {
        let tail = &bytes[idx..];
        match byte {
            b'<' => {
                if starts_with_ascii_ci(tail, DOCTYPE_SVG) {
                    return true;
                }
                if starts_with_ascii_ci(tail, b"<svg")
                    && tail.get(4).is_some_and(|next| {
                        matches!(next, b' ' | b'>' | b'/' | b'\t' | b'\n' | b'\r')
                    })
                {
                    return true;
                }
                if starts_with_ascii_ci(tail, b"</svg")
                    && tail
                        .get(5)
                        .is_some_and(|next| matches!(next, b' ' | b'>' | b'\t' | b'\n' | b'\r'))
                {
                    return true;
                }
            }
            b'h' | b'H' if starts_with_ascii_ci(tail, SVG_NS) => return true,
            _ => {}
        }
    }
    false
}

fn looks_like_svg_document(bytes: &[u8]) -> bool {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let trimmed = stripped
        .iter()
        .position(|b| !b.is_ascii_whitespace() && *b != 0)
        .map_or(&[][..], |idx| &stripped[idx..]);
    if starts_with_ascii_ci(trimmed, b"<svg")
        || starts_with_ascii_ci(trimmed, b"<?xml")
        || starts_with_ascii_ci(trimmed, b"<!doctype svg")
        || starts_with_ascii_ci(trimmed, b"<!doctype html")
        || starts_with_ascii_ci(trimmed, b"<html")
        || starts_with_ascii_ci(trimmed, b"<script")
    {
        return true;
    }
    contains_svg_payload(bytes)
}

fn format_mib(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    let whole = bytes / MIB;
    let rem = bytes % MIB;
    if rem == 0 {
        format!("{whole} MiB")
    } else {
        let hundredths = (rem * 100).div_ceil(MIB);
        if hundredths >= 100 {
            format!("{}.00 MiB", whole + 1)
        } else {
            format!("{whole}.{hundredths:02} MiB")
        }
    }
}

fn empty_media(display: &str, kind: &str) -> ToolError {
    ToolError::new(format!(
        "Empty {kind} file: {display} is 0 bytes and cannot be read as media"
    ))
    .with_metadata(json!({"code": "empty_media", "size": 0}))
}

fn svg_rejected(display: &str, reason: &str) -> ToolError {
    ToolError::new(format!(
        "Cannot read SVG as raster image: {display} {reason}. SVG is not supported as an image attachment; convert it to PNG, JPEG, GIF, or WebP, or read it as a `.svg` text file."
    ))
    .with_metadata(json!({"code": "unsupported_media_svg"}))
}

fn media_too_large(display: &str, size: u64, limit: u64) -> ToolError {
    let size_mib = format_mib(size);
    let limit_mib = format_mib(limit);
    ToolError::new(format!(
        "Media file too large to read: {display} is {size} bytes ({size_mib}), which exceeds the {limit} byte ({limit_mib}) media limit (base64 encoding adds ~33% overhead). Resize, compress, or split it before reading."
    ))
    .with_metadata(json!({"code": "file_too_large", "size": size, "limit": limit}))
}

fn too_large(display: &str, size: u64, limit: u64) -> ToolError {
    ToolError::new(format!(
        "File too large to read: {display} is {size} bytes, which exceeds the {limit} byte read limit; use grep to search it"
    ))
    .with_metadata(json!({"code": "file_too_large", "size": size, "limit": limit}))
}

fn read_prefix(file: &mut File, display: &str) -> Result<Vec<u8>, ToolError> {
    let mut prefix = vec![0_u8; MEDIA_SNIFF_BYTES];
    let mut filled = 0_usize;
    while filled < prefix.len() {
        match file.read(&mut prefix[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                return Err(ToolError::new(format!("Unable to read {display}: {error}")));
            }
        }
    }
    prefix.truncate(filled);
    Ok(prefix)
}

fn read_bounded<R: Read>(reader: R, mut bytes: Vec<u8>, limit: u64) -> io::Result<Vec<u8>> {
    let remaining = limit.saturating_sub(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
    let mut bounded = reader.take(remaining.saturating_add(1));
    bounded.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn list_directory(
    display: &str,
    directory: &Path,
    offset: Option<u64>,
    limit: Option<u64>,
    whole_mode: bool,
) -> Result<ToolResult, ToolError> {
    let mut entries: Vec<(String, bool)> = Vec::new();
    let read = fs::read_dir(directory)
        .map_err(|error| ToolError::new(format!("Unable to read {display}: {error}")))?;
    for entry in read.flatten() {
        let entry_path = entry.path();
        if crate::sandbox::is_protected_secret_path(&entry_path) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let metadata = fs::metadata(&entry_path);
        let is_dir = metadata.as_ref().is_ok_and(fs::Metadata::is_dir);
        let is_file = metadata.as_ref().is_ok_and(fs::Metadata::is_file);
        let is_symlink = entry.file_type().is_ok_and(|kind| kind.is_symlink());
        if !is_dir && !is_file && !is_symlink {
            continue;
        }
        entries.push((if is_dir { format!("{name}/") } else { name }, is_dir));
    }
    entries.sort_by(|left, right| {
        if left.1 == right.1 {
            left.0.cmp(&right.0)
        } else if left.1 {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Greater
        }
    });

    let start = util::to_usize(offset.unwrap_or(1).max(1));
    let cap = if whole_mode {
        MAX_WHOLE_DIR_ENTRIES
    } else {
        MAX_READ_LINES
    };
    let requested = limit
        .map_or(cap, |value| {
            if value == 0 {
                cap
            } else {
                util::to_usize(value)
            }
        })
        .min(cap);
    let total = entries.len();
    let selected: Vec<&(String, bool)> = entries.iter().skip(start - 1).take(requested).collect();
    if selected.is_empty() && start != 1 {
        return Err(ToolError::new(format!(
            "Offset {start} is out of range for this directory ({total} {})",
            if total == 1 { "entry" } else { "entries" }
        )));
    }
    let truncated = start - 1 + selected.len() < total;

    let mut output = String::new();
    if selected.is_empty() {
        let _ = write!(output, "Read directory {display}, 0 entries");
    } else {
        let _ = write!(
            output,
            "Read directory {display}, entries {start}-{}",
            start + selected.len() - 1
        );
        for (name, _) in &selected {
            output.push('\n');
            output.push_str(name);
        }
    }
    if truncated {
        let _ = write!(
            output,
            "\n[Output truncated (showing {}-{} of {total}). Continue reading with offset: {}]",
            start,
            start + selected.len() - 1,
            start + selected.len()
        );
    }

    Ok(ToolResult::new(
        Some(output),
        None,
        Some(json!({"truncated": truncated, "total": total})),
    ))
}
