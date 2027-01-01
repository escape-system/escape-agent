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
