
/// Produce a bounded tail preview respecting `max_lines`, `max_bytes`, and
/// [`OUTPUT_PREVIEW_BYTES`] (snapped to a UTF-8 char boundary).
pub(super) fn preview_output(
    full_output: &str,
    max_lines: usize,
    max_bytes: usize,
) -> (String, bool, usize, usize) {
    let total_lines = count_lines_memchr(full_output);
    let exceeded_lines = total_lines > max_lines;
    let exceeded_bytes = full_output.len() > max_bytes;
    if !exceeded_lines && !exceeded_bytes {
        return (full_output.to_string(), false, total_lines, total_lines);
    }

    let lines: Vec<&str> = full_output.split('\n').collect();
    let line_count = lines.len();
    let start_idx = line_count.saturating_sub(max_lines);
    let mut preview = lines[start_idx..].join("\n");
    let byte_cap = max_bytes.min(OUTPUT_PREVIEW_BYTES);
    if preview.len() > byte_cap {
        preview = truncate_preview_tail_bytes(preview, byte_cap);
    }
    let shown = count_lines_memchr(&preview);
    (preview, true, total_lines, shown)
}

/// Snap a tail slice to `byte_cap` bytes at a valid UTF-8 char boundary so
/// single giant lines without newlines cannot exceed the preview cap.
fn truncate_preview_tail_bytes(preview: String, byte_cap: usize) -> String {
    if preview.len() <= byte_cap {
        return preview;
    }
    let mut start = preview.len() - byte_cap;
    while start < preview.len() && !preview.is_char_boundary(start) {
        start += 1;
    }
    if let Some(nl_rel) = memchr::memchr(b'\n', &preview.as_bytes()[start..])
        && start + nl_rel + 1 < preview.len()
    {
        start += nl_rel + 1;
    }
    preview[start..].to_string()
}

/// Ensure the spill directory exists with owner-only (`0o700`) permissions on Unix.
pub(super) fn ensure_private_output_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        if !dir.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
        }
        let perms = fs::Permissions::from_mode(0o700);
        let _ = fs::set_permissions(dir, perms);
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

/// Persist `content` atomically into the next round-robin slot (`output-0..7`).
pub(super) fn save_spill_slot(content: &str) -> io::Result<PathBuf> {
    let dir = crate::util::tool_output_dir();
    let slot = CALL_INDEX.fetch_add(1, Ordering::Relaxed) % OUTPUT_SLOTS;
    save_spill_slot_in(&dir, slot, content)
}

pub(super) fn save_spill_slot_in(dir: &Path, slot: usize, content: &str) -> io::Result<PathBuf> {
    ensure_private_output_dir(dir)?;
    let path = dir.join(format!("output-{}", slot % OUTPUT_SLOTS));
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(content.as_bytes())?;
    temp.persist(&path).map_err(|err| err.error)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(is_stderr: bool, text: &str, ends_line: bool) -> CaptureRecord {
        CaptureRecord {
            is_stderr,
            text: text.to_string(),
            ends_line,
            raw_bytes: u32::try_from(text.len() + usize::from(ends_line)).unwrap_or(u32::MAX),
        }
    }

    #[test]
    fn capture_buffer_head_tail_split_and_rollover() {
        // Unused head budget rolls over into tail without dropping.
        let mut rollover = CaptureBuffer::new(MIN_CAPTURE_LIMIT_BYTES);
        for _ in 0..5 {
            rollover.push(record(false, &"x".repeat(159), false));
        }
        rollover.push(record(false, "xxxxx", false));
        assert_eq!(rollover.dropped_stdout_bytes, 0);
        assert_eq!(rollover.head.len() + rollover.tail.len(), 6);

        // Overflow evicts oldest tail records and tracks stdout/stderr separately.
        let limit = 2 * 10 * (RECORD_OVERHEAD_BYTES + 1);
        let mut buffer = CaptureBuffer::new(limit);
        for index in 0..100 {
            buffer.push(record(index % 2 == 0, "", true));
        }
        let retained = buffer.head.len() + buffer.tail.len();
        assert!(retained <= 20, "retained {retained}");
        assert_eq!(
            buffer.dropped_stdout_bytes + buffer.dropped_stderr_bytes,
            100 - retained
        );
        assert!(buffer.dropped_stdout_bytes > 0);
        assert!(buffer.dropped_stderr_bytes > 0);
        let snapshot = buffer.into_snapshot();
        assert!(snapshot.interleaved.contains("[... output omitted ...]"));
        assert_eq!(snapshot.stdout_bytes, 50);
        assert_eq!(snapshot.stderr_bytes, 50);
    }

    #[test]
    fn stream_parser_preserves_crlf_and_multibyte_utf8_across_chunks() {
        let mut parser = StreamParser::new(4);
        let mut segments = Vec::new();
        parser.push_chunk(b"xxx\r", &mut segments);
        parser.push_chunk(b"\na\xe2\x82", &mut segments);
        parser.push_chunk(b"\xacb\n\xf0\x9f\xa6\x80", &mut segments);
        parser.finish(&mut segments);

        let mut buffer = CaptureBuffer::new(4096);
        for seg in segments {
            buffer.push(seg.into_record(false));
        }
        let snap = buffer.into_snapshot();
        assert_eq!(snap.stdout, "xxx\na\u{20ac}b\n\u{1f980}");
        assert!(!snap.stdout.contains('\r'));
    }

    #[test]
    fn preview_output_caps_single_giant_line_on_char_boundary() {
        let giant = "\u{20ac}".repeat(8_000); // 24,000 bytes, 1 line
        let (preview, truncated, total, shown) = preview_output(&giant, 2_000, 50_000);
        // 24,000 <= 50,000 and 1 <= 2,000 -> not truncated.
        assert!(!truncated);
        assert_eq!(total, 1);
        assert_eq!(shown, 1);
        assert_eq!(preview.len(), giant.len());

        let huge = "\u{20ac}".repeat(20_000); // 60,000 bytes > 50,000
        let (preview, truncated, total, shown) = preview_output(&huge, 2_000, 50_000);
        assert!(truncated);
        assert_eq!(total, 1);
        assert_eq!(shown, 1);
        assert!(preview.len() <= OUTPUT_PREVIEW_BYTES);
        assert!(preview.chars().all(|c| c == '\u{20ac}'));
    }

    #[tokio::test]
    async fn drain_output_task_times_out_when_pipe_stays_open() {
        let (writer, reader) = tokio::io::duplex(1024);
        let (_err_writer, err_reader) = tokio::io::duplex(1024);
        let capture = Arc::new(Mutex::new(CaptureBuffer::new(4096)));
        let task = tokio::spawn(collect_streams(reader, err_reader, capture, 64));

        let started = std::time::Instant::now();
        let (timed_out, err) = drain_output_task(task, OUTPUT_DRAIN_TIMEOUT).await;
        assert!(timed_out);
        assert!(err.is_none());
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(400) && elapsed < Duration::from_secs(3),
            "unexpected drain elapsed: {elapsed:?}"
        );
        drop(writer);
    }

    #[cfg(unix)]
    #[test]
    fn spill_dir_is_owner_only_and_uses_round_robin_slots() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("private-output");
        let p0 = save_spill_slot_in(&dir, 0, "hello").unwrap();
        let p8 = save_spill_slot_in(&dir, 8, "replaced").unwrap();
        assert_eq!(p0, p8);
        assert_eq!(fs::read_to_string(&p0).unwrap(), "replaced");
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}
