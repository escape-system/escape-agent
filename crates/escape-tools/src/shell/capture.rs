//! Bounded head/tail output capture, stream framing, and 8-slot atomic spill storage.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Default total capture memory budget per command (10 MiB).
pub const DEFAULT_CAPTURE_LIMIT_BYTES: usize = 10 * 1024 * 1024;
/// Minimum capture budget large enough for head/tail split overhead.
pub const MIN_CAPTURE_LIMIT_BYTES: usize = 1024;
/// Maximum raw segment size read/framed per record (64 KiB).
pub const MAX_SEGMENT_BYTES: usize = 64 * 1024;
/// Per-record accounting overhead so many tiny lines stay bounded.
pub const RECORD_OVERHEAD_BYTES: usize = 32;
/// Tail byte cap applied when rendering a truncated preview so single giant
/// lines without newlines cannot bypass line-count truncation.
pub const OUTPUT_PREVIEW_BYTES: usize = 10_000;
/// Number of round-robin spill slots in the owner-only output directory.
pub const OUTPUT_SLOTS: usize = 8;
/// Maximum time to wait for stdout/stderr EOF after the shell process exits.
pub const OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

const REPLACEMENT_CHAR_LEN_UTF8: usize = '\u{FFFD}'.len_utf8();
const READ_CHUNK_BYTES: usize = 64 * 1024;

static CALL_INDEX: AtomicUsize = AtomicUsize::new(0);

/// Largest raw byte segment allowed for `capture_limit` so worst-case invalid
/// UTF-8 decoding (3x expansion to U+FFFD) still fits within half the budget.
pub(super) fn max_segment_bytes(capture_limit: usize) -> usize {
    ((capture_limit / 2).saturating_sub(RECORD_OVERHEAD_BYTES + 1) / REPLACEMENT_CHAR_LEN_UTF8)
        .clamp(1, MAX_SEGMENT_BYTES)
}

#[derive(Debug)]
pub(super) struct RawSegment {
    pub(super) bytes: Vec<u8>,
    pub(super) ends_line: bool,
    pub(super) raw_bytes: u32,
}

impl RawSegment {
    fn new(mut bytes: Vec<u8>, ends_line: bool) -> Self {
        let raw_bytes = u32::try_from(bytes.len() + usize::from(ends_line)).unwrap_or(u32::MAX);
        if ends_line && bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
        Self {
            bytes,
            ends_line,
            raw_bytes,
        }
    }

    pub(super) fn into_record(self, is_stderr: bool) -> CaptureRecord {
        CaptureRecord {
            is_stderr,
            text: String::from_utf8_lossy(&self.bytes).into_owned(),
            ends_line: self.ends_line,
            raw_bytes: self.raw_bytes,
        }
    }
}

#[derive(Debug)]
pub(super) struct CaptureRecord {
    pub(super) is_stderr: bool,
    pub(super) text: String,
    pub(super) ends_line: bool,
    pub(super) raw_bytes: u32,
}

impl CaptureRecord {
    fn budget_cost(&self) -> usize {
        self.text.len() + usize::from(self.ends_line) + RECORD_OVERHEAD_BYTES
    }
}

/// Bounded head/tail capture buffer with separate stdout/stderr byte tracking.
///
/// The head retains up to `limit / 2`; once output moves to the tail, any
/// unused head budget rolls over into the tail, which evicts the oldest
/// records when full.
#[derive(Debug)]
pub(super) struct CaptureBuffer {
    limit: usize,
    pub(super) head: Vec<CaptureRecord>,
    pub(super) tail: VecDeque<CaptureRecord>,
    head_cost: usize,
    tail_cost: usize,
    pub(super) dropped_stdout_bytes: usize,
    pub(super) dropped_stderr_bytes: usize,
    pub(super) stdout_bytes: usize,
    pub(super) stderr_bytes: usize,
}

impl CaptureBuffer {
    pub(super) fn new(capture_limit: usize) -> Self {
        Self {
            limit: capture_limit,
            head: Vec::new(),
            tail: VecDeque::new(),
            head_cost: 0,
            tail_cost: 0,
            dropped_stdout_bytes: 0,
            dropped_stderr_bytes: 0,
            stdout_bytes: 0,
            stderr_bytes: 0,
        }
    }

    pub(super) fn push(&mut self, record: CaptureRecord) {
        if record.is_stderr {
            self.stderr_bytes = self.stderr_bytes.saturating_add(record.raw_bytes as usize);
        } else {
            self.stdout_bytes = self.stdout_bytes.saturating_add(record.raw_bytes as usize);
        }
        let cost = record.budget_cost();
        if self.tail.is_empty() && self.head_cost + cost <= self.limit / 2 {
            self.head_cost += cost;
            self.head.push(record);
            return;
        }
        while self.head_cost + self.tail_cost + cost > self.limit {
            let Some(evicted) = self.tail.pop_front() else {
                break;
            };
            self.tail_cost = self.tail_cost.saturating_sub(evicted.budget_cost());
            let dropped = if evicted.is_stderr {
                &mut self.dropped_stderr_bytes
            } else {
                &mut self.dropped_stdout_bytes
            };
            *dropped = dropped.saturating_add(evicted.raw_bytes as usize);
        }
        self.tail_cost = self.tail_cost.saturating_add(cost);
        self.tail.push_back(record);
    }

    pub(super) fn take_snapshot(&mut self) -> CapturedSnapshot {
        let taken = std::mem::replace(self, Self::new(self.limit));
        taken.into_snapshot()
    }

    pub(super) fn into_snapshot(self) -> CapturedSnapshot {
        let head_record_count = self.head.len();
        let mut records = self.head;
        records.extend(self.tail);
        let (stdout, stderr, interleaved) = split_records(
            &records,
            head_record_count,
            self.dropped_stdout_bytes,
            self.dropped_stderr_bytes,
        );
        CapturedSnapshot {
            stdout,
            stderr,
            interleaved,
            dropped_stdout_bytes: self.dropped_stdout_bytes,
            dropped_stderr_bytes: self.dropped_stderr_bytes,
            stdout_bytes: self.stdout_bytes,
            stderr_bytes: self.stderr_bytes,
        }
    }
}

#[derive(Debug)]
pub(super) struct CapturedSnapshot {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) interleaved: String,
    pub(super) dropped_stdout_bytes: usize,
    pub(super) dropped_stderr_bytes: usize,
    pub(super) stdout_bytes: usize,
    pub(super) stderr_bytes: usize,
}

impl CapturedSnapshot {
    pub(super) fn dropped_total(&self) -> usize {
        self.dropped_stdout_bytes
            .saturating_add(self.dropped_stderr_bytes)
    }
}

#[derive(Default)]
struct JoinedText {
    text: String,
    wrote_any: bool,
    open_line: bool,
}

impl JoinedText {
    fn push(&mut self, record: &CaptureRecord) {
        if self.wrote_any && !self.open_line {
            self.text.push('\n');
        }
        self.text.push_str(&record.text);
        self.wrote_any = true;
        self.open_line = !record.ends_line;
    }

    fn mark_gap(&mut self) {
        self.open_line = false;
    }
}

pub(super) fn split_records(
    records: &[CaptureRecord],
    head_record_count: usize,
    dropped_stdout_bytes: usize,
    dropped_stderr_bytes: usize,
) -> (String, String, String) {
    let dropped_bytes = dropped_stdout_bytes.saturating_add(dropped_stderr_bytes);
    let mut stdout = JoinedText::default();
    let mut stderr = JoinedText::default();
    let mut interleaved = JoinedText::default();
    let mut open_stream: Option<bool> = None;

    let push_notice = |interleaved: &mut JoinedText, open_stream: &mut Option<bool>| {
        if interleaved.wrote_any {
            interleaved.text.push('\n');
        }
        interleaved.text.push_str("[... output omitted ...]");
        interleaved.wrote_any = true;
        interleaved.open_line = false;
        *open_stream = None;
    };

    for (index, record) in records.iter().enumerate() {
        if dropped_bytes > 0 && index == head_record_count {
            push_notice(&mut interleaved, &mut open_stream);
            if dropped_stdout_bytes > 0 {
                stdout.mark_gap();
            }
            if dropped_stderr_bytes > 0 {
                stderr.mark_gap();
            }
        }

        interleaved.open_line = open_stream == Some(record.is_stderr);
        interleaved.push(record);
        open_stream = (!record.ends_line).then_some(record.is_stderr);

        if record.is_stderr {
            stderr.push(record);
        } else {
            stdout.push(record);
        }
    }
    if dropped_bytes > 0 && head_record_count >= records.len() {
        push_notice(&mut interleaved, &mut open_stream);
    }

    (stdout.text, stderr.text, interleaved.text)
}

fn incomplete_utf8_suffix_len(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let byte = bytes[bytes.len() - back];
        if byte & 0xC0 == 0x80 {
            continue;
        }
        let sequence_len = match byte {
            0xF0.. => 4,
            0xE0.. => 3,
            0xC0.. => 2,
            _ => 1,
        };
        return if sequence_len > back { back } else { 0 };
    }
    0
}

/// Keep a trailing `\r` or incomplete UTF-8 sequence pending so CRLF and
/// multi-byte characters split across chunks/segments remain intact.
fn take_splittable_prefix(pending: &mut Vec<u8>) -> Option<Vec<u8>> {
    let mut cut = pending.len() - incomplete_utf8_suffix_len(pending);
    if cut > 0 && pending[cut - 1] == b'\r' {
        cut -= 1;
    }
    if cut == 0 {
        return None;
    }
    let rest = pending.split_off(cut);
    Some(std::mem::replace(pending, rest))
}

#[derive(Debug)]
pub(super) struct StreamParser {
    pending: Vec<u8>,
    max_segment: usize,
}

impl StreamParser {
    pub(super) fn new(max_segment: usize) -> Self {
        Self {
            pending: Vec::new(),
            max_segment: max_segment.max(1),
        }
    }

    pub(super) fn push_chunk(&mut self, chunk: &[u8], out: &mut Vec<RawSegment>) {
        let mut slice = chunk;
        while !slice.is_empty() {
            if let Some(nl) = memchr::memchr(b'\n', slice) {
                self.push_non_newline(&slice[..nl], out);
                out.push(RawSegment::new(std::mem::take(&mut self.pending), true));
                slice = &slice[nl + 1..];
            } else {
                self.push_non_newline(slice, out);
                break;
            }
        }
    }

    fn push_non_newline(&mut self, mut bytes: &[u8], out: &mut Vec<RawSegment>) {
        while !bytes.is_empty() {
            let room = self.max_segment.saturating_sub(self.pending.len());
            if room == 0 {
                if let Some(prefix) = take_splittable_prefix(&mut self.pending) {
                    out.push(RawSegment::new(prefix, false));
                } else {
                    self.pending.push(bytes[0]);
                    bytes = &bytes[1..];
                }
                continue;
            }
            let take = bytes.len().min(room);
            self.pending.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.pending.len() >= self.max_segment
                && let Some(prefix) = take_splittable_prefix(&mut self.pending)
            {
                out.push(RawSegment::new(prefix, false));
            }
        }
    }

    pub(super) fn finish(&mut self, out: &mut Vec<RawSegment>) {
        if !self.pending.is_empty() {
            out.push(RawSegment::new(std::mem::take(&mut self.pending), false));
        }
    }
}

/// Concurrently drain stdout and stderr into `capture` using 64 KiB chunks.
pub(super) async fn collect_streams<O, E>(
    mut stdout: O,
    mut stderr: E,
    capture: Arc<Mutex<CaptureBuffer>>,
    max_segment: usize,
) -> io::Result<()>
where
    O: AsyncRead + Unpin + Send + 'static,
    E: AsyncRead + Unpin + Send + 'static,
{
    let mut out_buf = vec![0u8; READ_CHUNK_BYTES];
    let mut err_buf = vec![0u8; READ_CHUNK_BYTES];
    let mut out_parser = StreamParser::new(max_segment);
    let mut err_parser = StreamParser::new(max_segment);
    let mut out_done = false;
    let mut err_done = false;
    let mut segments = Vec::new();

    while !out_done || !err_done {
        tokio::select! {
            res = stdout.read(&mut out_buf), if !out_done => {
                match res? {
                    0 => {
                        out_done = true;
                        out_parser.finish(&mut segments);
                        push_segments(&capture, false, &mut segments);
                    }
                    n => {
                        out_parser.push_chunk(&out_buf[..n], &mut segments);
                        push_segments(&capture, false, &mut segments);
                    }
                }
            }
            res = stderr.read(&mut err_buf), if !err_done => {
                match res? {
                    0 => {
                        err_done = true;
                        err_parser.finish(&mut segments);
                        push_segments(&capture, true, &mut segments);
                    }
                    n => {
                        err_parser.push_chunk(&err_buf[..n], &mut segments);
                        push_segments(&capture, true, &mut segments);
                    }
                }
            }
        }
    }
    Ok(())
}

fn push_segments(
    capture: &Arc<Mutex<CaptureBuffer>>,
    is_stderr: bool,
    segments: &mut Vec<RawSegment>,
) {
    if segments.is_empty() {
        return;
    }
    if let Ok(mut guard) = capture.lock() {
        for segment in segments.drain(..) {
            guard.push(segment.into_record(is_stderr));
        }
    } else {
        segments.clear();
    }
}

/// Await the output collector up to `drain_timeout` after process exit so
/// backgrounded descendants holding stdio open cannot hang the tool call.
pub(super) async fn drain_output_task(
    mut task: JoinHandle<io::Result<()>>,
    drain_timeout: Duration,
) -> (bool, Option<String>) {
    match tokio::time::timeout(drain_timeout, &mut task).await {
        Ok(Ok(Ok(()))) => (false, None),
        Ok(Ok(Err(error))) => (
            false,
            Some(format!("Failed to collect shell output: {error}")),
        ),
        Ok(Err(error)) => (
            false,
            Some(format!("Failed to collect shell output: {error}")),
        ),
        Err(_) => {
            task.abort();
            (true, None)
        }
    }
}

/// Spawn a collector task for two pipes, respecting cancellation cleanly.
pub(super) fn spawn_stream_collector<O, E>(
    stdout: O,
    stderr: E,
    capture: Arc<Mutex<CaptureBuffer>>,
    max_segment: usize,
    cancel: CancellationToken,
) -> JoinHandle<io::Result<()>>
where
    O: AsyncRead + Unpin + Send + 'static,
    E: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        tokio::select! {
            res = collect_streams(stdout, stderr, capture, max_segment) => res,
            () = cancel.cancelled() => Ok(()),
        }
    })
}

/// Count logical lines in `text` using SIMD `memchr`.
pub(super) fn count_lines_memchr(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let newlines = memchr::memchr_iter(b'\n', text.as_bytes()).count();
    newlines + usize::from(!text.ends_with('\n'))
}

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
