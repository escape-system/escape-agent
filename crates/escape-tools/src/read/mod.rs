//! `read` tool: numbered text pages, whole-file reads, directory listings and media.

#[cfg(test)]
mod tests;

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Cursor, Read};
use std::path::Path;

use async_trait::async_trait;
use base64::Engine as _;
use memchr::memmem::Finder;
use serde_json::{Value, json};

use crate::util;
use crate::{Tool, ToolContext, ToolError, ToolResult};

pub const MAX_READ_LINES: usize = 2_000;
pub const MAX_READ_BYTES: usize = 50 * 1024;
/// Hard ceiling for inline image/PDF media reads (10 MiB raw ≈ 13.3 MiB base64 in JSON),
/// aligned with provider and ACP attachment limits.
pub const MAX_MEDIA_BYTES: u64 = 10 * 1024 * 1024;
/// Hard ceiling for a whole-file read. Larger files must be searched with
/// `grep` or read in bounded windows via `offset`/`limit`.
pub const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Cap for pseudo-files whose `metadata.len()` reports 0 (e.g. `/proc/self/pagemap`).
const PSEUDO_FILE_MAX_BYTES: u64 = 1024 * 1024 + 3;
const MAX_LINE_LENGTH: usize = 2_000;
const MAX_HEAVY_LINE_LENGTH: usize = 32_768;
const MAX_WHOLE_DIR_ENTRIES: usize = 10_000;
/// Bytes inspected to decide whether a file is image/PDF media.
const MEDIA_SNIFF_BYTES: usize = 16;
const STREAM_BUF_BYTES: usize = 64 * 1024;

// Cloud-only placeholder flags (OneDrive Files On-Demand, iCloud File Provider).
const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
const SF_DATALESS: u32 = 0x4000_0000;

#[cfg_attr(not(windows), allow(dead_code))]
fn windows_attributes_are_placeholder(attributes: u32) -> bool {
    attributes
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn macos_flags_are_placeholder(flags: u32) -> bool {
    flags & SF_DATALESS != 0
}

#[cfg(windows)]
fn is_cloud_placeholder(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    windows_attributes_are_placeholder(metadata.file_attributes())
}

#[cfg(target_os = "macos")]
fn is_cloud_placeholder(metadata: &fs::Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    macos_flags_are_placeholder(metadata.st_flags())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn is_cloud_placeholder(_metadata: &fs::Metadata) -> bool {
    false
}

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
                    "description": "The line or directory entry to start reading from (1-based; 0 or omitted starts at 1)"
                },
                "limit": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "The maximum number of lines or directory entries to read (0 or omitted defaults to and caps at 2000 unless reading whole)"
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
        let offset = util::optional_u64(&input, "offset")?.filter(|v| *v > 0);
        let limit = util::optional_u64(&input, "limit")?.filter(|v| *v > 0);
        let requested_whole = match input.get("whole") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(flag)) => Some(*flag),
            Some(_) => return Err(ToolError::new("`whole` must be a boolean")),
        };
        let whole_mode = offset.is_none()
            && limit.is_none()
            && (ctx.whole_read || requested_whole.unwrap_or(false));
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
    if is_cloud_placeholder(&metadata) {
        return Err(cloud_placeholder_error(path, metadata.len()));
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
    let prefix = read_prefix(&mut file, path)?;
    if prefix.is_empty() {
        if is_pdf_extension(display_path) {
            return Err(empty_media(path, "PDF"));
        }
        if is_raster_image_extension(display_path) {
            return Err(empty_media(path, "image"));
        }
    }
    let media = media_mime(&prefix);
    if let Some(mime) = media {
        if metadata.len() > MAX_MEDIA_BYTES {
            return Err(media_too_large(path, metadata.len(), MAX_MEDIA_BYTES));
        }
        let bytes = read_bounded(file, prefix, MAX_MEDIA_BYTES)
            .map_err(|error| ToolError::new(format!("Unable to read {path}: {error}")))?;
        let observed = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if observed > MAX_MEDIA_BYTES {
            return Err(media_too_large(path, observed, MAX_MEDIA_BYTES));
        }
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

    if is_raster_image_extension(display_path) && looks_like_svg_document(&prefix) {
        return Err(svg_rejected(path, "contains SVG markup"));
    }

    // Explicitly paginated text reads stream line-by-line without buffering
    // the entire file into RAM, allowing bounded slices from files >10 MiB.
    if !whole_mode && (offset.is_some() || limit.is_some()) {
        if memchr::memchr(0, &prefix).is_some() {
            return Err(ToolError::new(format!("Cannot read binary file: {path}")));
        }
        return stream_read_paged(file, prefix, metadata.len(), path, offset, limit);
    }

    let is_pseudo = metadata.len() == 0;
    let byte_limit = if is_pseudo {
        PSEUDO_FILE_MAX_BYTES
    } else {
        MAX_FILE_BYTES
    };
    if metadata.len() > byte_limit {
        return Err(too_large(path, metadata.len(), byte_limit));
    }
    if memchr::memchr(0, &prefix).is_some() {
        return Err(ToolError::new(format!("Cannot read binary file: {path}")));
    }
    let read_limit = if is_pseudo {
        byte_limit.saturating_sub(1)
    } else {
        byte_limit
    };
    let bytes = read_bounded(file, prefix, read_limit)
        .map_err(|error| ToolError::new(format!("Unable to read {path}: {error}")))?;
    let observed = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if !is_pseudo && observed > byte_limit {
        return Err(too_large(path, observed, byte_limit));
    }

    if is_raster_image_extension(display_path) && looks_like_svg_document(&bytes) {
        return Err(svg_rejected(path, "contains SVG markup"));
    }
    if memchr::memchr(0, &bytes).is_some() {
        return Err(ToolError::new(format!("Cannot read binary file: {path}")));
    }

    let text = String::from_utf8_lossy(&bytes);
    let lines = split_lines(&text);
    let line_cap = if whole_mode {
        MAX_HEAVY_LINE_LENGTH
    } else {
        MAX_LINE_LENGTH
    };

    let paged = !whole_mode && bytes.len() > MAX_READ_BYTES;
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

    let mut selected: Vec<String> = Vec::new();
    let mut size = 0usize;
    let mut next: Option<usize> = None;
    for (index, line) in lines.iter().enumerate() {
        let number = index + 1;
        if selected.len() >= MAX_READ_LINES || size >= MAX_READ_BYTES {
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
    let mut output = String::new();
    if selected.is_empty() {
        let _ = write!(output, "Read file {path}, 0 lines");
    } else {
        let _ = write!(
            output,
            "Read file {path}, lines 1-{} of {total}",
            selected.len()
        );
        for (index, line) in selected.iter().enumerate() {
            let _ = write!(output, "\n{}: {}", index + 1, line);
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

/// Stream a bounded line window via `BufReader` without loading the whole file.
#[allow(clippy::too_many_lines)]
fn stream_read_paged(
    file: File,
    prefix: Vec<u8>,
    file_len: u64,
    path: &str,
    offset: Option<u64>,
    limit: Option<u64>,
) -> Result<ToolResult, ToolError> {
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
    let is_pseudo = file_len == 0;
    let remaining_pseudo = PSEUDO_FILE_MAX_BYTES.saturating_sub(prefix.len() as u64);
    let capped_file: Box<dyn Read> = if is_pseudo {
        Box::new(file.take(remaining_pseudo))
    } else {
        Box::new(file)
    };
    let mut reader =
        BufReader::with_capacity(STREAM_BUF_BYTES, Cursor::new(prefix).chain(capped_file));
    let max_capture_bytes = MAX_LINE_LENGTH.saturating_mul(4).saturating_add(16);
    let mut capture_buf = Vec::with_capacity(256);
    let mut selected: Vec<String> = Vec::new();
    let mut size = 0usize;
    let mut next: Option<usize> = None;
    let mut line_no = 0usize;
    let mut hit_eof = false;
    let mut total_lines = 0usize;
    let mut last_byte: Option<u8> = None;

    loop {
        let read_state = read_line_bounded(&mut reader, &mut capture_buf, max_capture_bytes)
            .map_err(|error| ToolError::new(format!("Unable to read {path}: {error}")))?;
        if read_state.binary_nul {
            return Err(ToolError::new(format!("Cannot read binary file: {path}")));
        }
        if read_state.bytes_read == 0 {
            hit_eof = true;
            break;
        }
        line_no += 1;
        total_lines = line_no;
        last_byte = Some(if read_state.ended_with_newline {
            b'\n'
        } else {
            b'x'
        });

        if line_no < start {
            continue;
        }
        if selected.len() >= requested || size >= MAX_READ_BYTES {
            next = Some(line_no);
            break;
        }
        let trimmed = capture_buf
            .strip_suffix(b"\r")
            .unwrap_or(capture_buf.as_slice());
        let decoded = String::from_utf8_lossy(trimmed);
        let clamped = if read_state.truncated_line {
            clamp_oversized_line(&decoded, MAX_LINE_LENGTH)
        } else {
            clamp_line(&decoded, MAX_LINE_LENGTH)
        };
        let line_size = clamped.len() + usize::from(!selected.is_empty());
        if size + line_size > MAX_READ_BYTES {
            next = Some(line_no);
            break;
        }
        selected.push(clamped);
        size += line_size;
    }

    let known_total = if hit_eof {
        Some(total_lines)
    } else if file_len <= MAX_FILE_BYTES && !is_pseudo {
        let mut scratch = vec![0u8; STREAM_BUF_BYTES];
        let mut extra_newlines = 0usize;
        let mut tail_last = last_byte;
        loop {
            let n = reader
                .read(&mut scratch)
                .map_err(|error| ToolError::new(format!("Unable to read {path}: {error}")))?;
            if n == 0 {
                break;
            }
            extra_newlines += memchr::memchr_iter(b'\n', &scratch[..n]).count();
            tail_last = Some(scratch[n - 1]);
        }
        let current_newlines = total_lines.saturating_sub(usize::from(last_byte != Some(b'\n')));
        let total_newlines = current_newlines + extra_newlines;
        Some(total_newlines + usize::from(tail_last.is_some() && tail_last != Some(b'\n')))
    } else {
        None
    };

    if selected.is_empty() && start != 1 {
        let total_label = known_total.map_or_else(
            || "file ended earlier".to_string(),
            |total| format!("{total} {}", if total == 1 { "line" } else { "lines" }),
        );
        return Err(ToolError::new(format!(
            "Offset {start} is out of range for this file ({total_label})"
        )));
    }

    let mut output = String::new();
    if selected.is_empty() {
        let _ = write!(output, "Read file {path}, 0 lines");
    } else if let Some(total) = known_total {
        let _ = write!(
            output,
            "Read file {path}, lines {start}-{} of {total}",
            start + selected.len() - 1
        );
    } else {
        let _ = write!(
            output,
            "Read file {path}, lines {start}-{}",
            start + selected.len() - 1
        );
    }
    for (index, line) in selected.iter().enumerate() {
        let _ = write!(output, "\n{}: {}", start + index, line);
    }
    if let Some(next) = next {
        let _ = write!(
            output,
            "\n[Output truncated. Continue reading with offset: {next}]"
        );
    }

    let mut meta = json!({"truncated": next.is_some()});
    if let (Some(total), Some(obj)) = (known_total, meta.as_object_mut()) {
        obj.insert("lines".to_string(), json!(total));
    }
    Ok(ToolResult::new(Some(output), None, Some(meta)))
}

struct LineReadState {
    bytes_read: usize,
    ended_with_newline: bool,
    truncated_line: bool,
    binary_nul: bool,
}

fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_capture: usize,
) -> io::Result<LineReadState> {
    out.clear();
    let mut bytes_read = 0usize;
    let mut ended_with_newline = false;
    let mut truncated_line = false;
    let mut binary_nul = false;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        let nl = memchr::memchr(b'\n', buf);
        let consume = nl.map_or(buf.len(), |pos| pos + 1);
        let slice = &buf[..consume];
        if memchr::memchr(0, slice).is_some() {
            binary_nul = true;
            reader.consume(consume);
            break;
        }
        let payload = nl.map_or(slice, |pos| &slice[..pos]);
        if out.len() < max_capture {
            let room = max_capture - out.len();
            if payload.len() <= room {
                out.extend_from_slice(payload);
            } else {
                out.extend_from_slice(&payload[..room]);
                truncated_line = true;
            }
        } else if !payload.is_empty() {
            truncated_line = true;
        }
        bytes_read = bytes_read.saturating_add(consume);
        reader.consume(consume);
        if nl.is_some() {
            ended_with_newline = true;
            break;
        }
        if bytes_read >= usize::try_from(MAX_FILE_BYTES).unwrap_or(usize::MAX) {
            truncated_line = true;
            break;
        }
    }
    Ok(LineReadState {
        bytes_read,
        ended_with_newline,
        truncated_line,
        binary_nul,
    })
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
    if line.len() > max_len && line.chars().count() > max_len {
        let head: String = line.chars().take(max_len).collect();
        format!("{head}... (line truncated to {max_len} chars)")
    } else {
        line.to_string()
    }
}

fn clamp_oversized_line(line: &str, max_len: usize) -> String {
    let head: String = line.chars().take(max_len).collect();
    format!("{head}... (line truncated to {max_len} chars)")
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

fn cloud_placeholder_error(display: &str, size: u64) -> ToolError {
    ToolError::new(format!(
        "Cannot read cloud-only placeholder file (not downloaded locally): {display} ({size} bytes)"
    ))
    .with_metadata(json!({"code": "cloud_placeholder", "size": size}))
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
    const SVG_NS_PREFIX_LEN: usize = b"http://www.w3.org/".len();
    const DOCTYPE_SVG: &[u8] = b"<!doctype svg";

    let ns_finder = Finder::new(b"2000/");
    for pos in ns_finder.find_iter(bytes) {
        if pos >= SVG_NS_PREFIX_LEN
            && starts_with_ascii_ci(&bytes[pos - SVG_NS_PREFIX_LEN..], SVG_NS)
        {
            return true;
        }
    }

    let mut offset = 0usize;
    while let Some(rel) = memchr::memchr(b'<', &bytes[offset..]) {
        let idx = offset + rel;
        let tail = &bytes[idx..];
        if starts_with_ascii_ci(tail, DOCTYPE_SVG) {
            return true;
        }
        if starts_with_ascii_ci(tail, b"<svg")
            && tail
                .get(4)
                .is_some_and(|next| matches!(next, b' ' | b'>' | b'/' | b'\t' | b'\n' | b'\r'))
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
        offset = idx + 1;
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
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let (is_dir, is_file, is_symlink) = if file_type.is_symlink() {
            let metadata = fs::metadata(&entry_path);
            (
                metadata.as_ref().is_ok_and(fs::Metadata::is_dir),
                metadata.as_ref().is_ok_and(fs::Metadata::is_file),
                true,
            )
        } else {
            (file_type.is_dir(), file_type.is_file(), false)
        };
        if !is_dir && !is_file && !is_symlink {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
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
