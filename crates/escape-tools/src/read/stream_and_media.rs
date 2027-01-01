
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
