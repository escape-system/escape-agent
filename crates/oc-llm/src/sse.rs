//! Incremental Server-Sent Events parser.
//!
//! Handles chunk boundaries (including split UTF-8), CRLF and LF, comments,
//! multi-line `data:` fields, unknown fields, and the `OpenAI` `[DONE]` sentinel.
//! It never panics on malformed input.

/// One dispatched SSE event.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Parser-owned buffers used by the reusing API.
#[derive(Debug, Default)]
struct ReuseState {
    spare_event: Option<String>,
    events: Vec<SseEvent>,
    recycled: Vec<SseEvent>,
}

/// Text lines are assembled per byte chunk; complete lines are decoded as UTF-8.
#[derive(Debug, Default)]
pub struct SseParser {
    line: Vec<u8>,
    data: String,
    event: Option<String>,
    retry: Option<u64>,
    reuse: ReuseState,
}

impl SseParser {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one byte chunk and return every event completed by it.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        let mut events = Vec::new();
        let mut start = 0;
        for (idx, &byte) in chunk.iter().enumerate() {
            if byte == b'\n' {
                let slice = &chunk[start..idx];
                if self.line.is_empty() {
                    let line = slice.strip_suffix(b"\r").unwrap_or(slice);
                    process_sse_line(
                        &mut self.data,
                        &mut self.event,
                        &mut self.retry,
                        line,
                        &mut events,
                    );
                } else {
                    self.line.extend_from_slice(slice);
                    let line = self.line.strip_suffix(b"\r").unwrap_or(&self.line);
                    process_sse_line(
                        &mut self.data,
                        &mut self.event,
                        &mut self.retry,
                        line,
                        &mut events,
                    );
                    self.line.clear();
                }
                start = idx + 1;
            }
        }
        if start < chunk.len() {
            self.line.extend_from_slice(&chunk[start..]);
        }
        events
    }

    /// Flush a trailing unterminated line and any pending event (query streams may
    /// end without a final blank line).
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = Vec::new();
        if !self.line.is_empty() {
            let line = self.line.strip_suffix(b"\r").unwrap_or(&self.line);
            process_sse_line(
                &mut self.data,
                &mut self.event,
                &mut self.retry,
                line,
                &mut events,
            );
            self.line.clear();
        }
        dispatch_event(&mut self.data, &mut self.event, &mut events);
        events
    }

    /// Feed one byte chunk and return every event completed by it, reusing the
    /// parser-owned event slots, data buffers and event-name strings.
    ///
    /// The returned slice is valid until the next call on this parser.
    pub fn push_reusing(&mut self, chunk: &[u8]) -> &[SseEvent] {
        recycle_events(&mut self.reuse);
        let mut start = 0;
        for (idx, &byte) in chunk.iter().enumerate() {
            if byte == b'\n' {
                let slice = &chunk[start..idx];
                if self.line.is_empty() {
                    let line = slice.strip_suffix(b"\r").unwrap_or(slice);
                    process_sse_line_reusing(
                        &mut self.data,
                        &mut self.event,
                        &mut self.retry,
                        line,
                        &mut self.reuse,
                    );
                } else {
                    self.line.extend_from_slice(slice);
                    let line = self.line.strip_suffix(b"\r").unwrap_or(&self.line);
                    process_sse_line_reusing(
                        &mut self.data,
                        &mut self.event,
                        &mut self.retry,
                        line,
                        &mut self.reuse,
                    );
                    self.line.clear();
                }
                start = idx + 1;
            }
        }
        if start < chunk.len() {
            self.line.extend_from_slice(&chunk[start..]);
        }
        &self.reuse.events
    }

    /// Flush a trailing unterminated line and any pending event, reusing the
    /// parser-owned buffers.
    ///
    /// The returned slice is valid until the next call on this parser.
    pub fn finish_reusing(&mut self) -> &[SseEvent] {
        recycle_events(&mut self.reuse);
        if !self.line.is_empty() {
            let line = self.line.strip_suffix(b"\r").unwrap_or(&self.line);
            process_sse_line_reusing(
                &mut self.data,
                &mut self.event,
                &mut self.retry,
                line,
                &mut self.reuse,
            );
            self.line.clear();
        }
        dispatch_event_reusing(&mut self.data, &mut self.event, &mut self.reuse);
        &self.reuse.events
    }

    /// Last `retry:` value seen, in milliseconds.
    #[must_use]
    pub fn retry(&self) -> Option<u64> {
        self.retry
    }
}

fn process_sse_line(
    data: &mut String,
    event: &mut Option<String>,
    retry: &mut Option<u64>,
    line: &[u8],
    events: &mut Vec<SseEvent>,
) {
    if line.is_empty() {
        dispatch_event(data, event, events);
        return;
    }
    if line.first() == Some(&b':') {
        return;
    }
    let line = String::from_utf8_lossy(line);
    let (field, value) = match line.split_once(':') {
        Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
        // A line without a colon is a field with an empty value. Unknown
        // fields (including malformed ones) are ignored.
        None => (line.as_ref(), ""),
    };
    match field {
        "data" => {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value);
        }
        "event" => *event = Some(value.to_string()),
        "retry" => *retry = value.parse().ok(),
        _ => {}
    }
}

fn process_sse_line_reusing(
    data: &mut String,
    event: &mut Option<String>,
    retry: &mut Option<u64>,
    line: &[u8],
    reuse: &mut ReuseState,
) {
    if line.is_empty() {
        dispatch_event_reusing(data, event, reuse);
        return;
    }
    if line.first() == Some(&b':') {
        return;
    }
    let line = String::from_utf8_lossy(line);
    let (field, value) = match line.split_once(':') {
        Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
        None => (line.as_ref(), ""),
    };
    match field {
        "data" => {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value);
        }
        "event" => {
            let mut name = match event.take() {
                Some(name) => name,
                None => reuse.spare_event.take().unwrap_or_default(),
            };
            name.clear();
            name.push_str(value);
            *event = Some(name);
        }
        "retry" => *retry = value.parse().ok(),
        _ => {}
    }
}

fn dispatch_event(data: &mut String, event: &mut Option<String>, events: &mut Vec<SseEvent>) {
    if data.is_empty() && event.is_none() {
        data.clear();
        return;
    }
    events.push(SseEvent {
        event: event.take(),
        data: std::mem::take(data),
    });
}

fn recycle_events(reuse: &mut ReuseState) {
    reuse.recycled.append(&mut reuse.events);
}

fn dispatch_event_reusing(data: &mut String, event: &mut Option<String>, reuse: &mut ReuseState) {
    if data.is_empty() && event.is_none() {
        data.clear();
        return;
    }
    let mut slot = reuse.recycled.pop().unwrap_or_default();
    // Swap the accumulated data into the output slot and keep the recycled
    // buffer (cleared, capacity retained) as the next accumulation buffer.
    std::mem::swap(&mut slot.data, data);
    data.clear();
    if let Some(mut old) = slot.event.take() {
        old.clear();
        let keep_new = reuse
            .spare_event
            .as_ref()
            .is_none_or(|spare| old.capacity() > spare.capacity());
        if keep_new {
            reuse.spare_event = Some(old);
        }
    }
    slot.event = event.take();
    reuse.events.push(slot);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_data_and_comments() {
        let mut parser = SseParser::new();
        let events = parser.push(
            b": keepalive\n\n\
              event: content_block_delta\n\
              data: first\n\
              data: second\n\n",
        );
        assert_eq!(
            events,
            vec![SseEvent {
                event: Some("content_block_delta".to_string()),
                data: "first\nsecond".to_string(),
            }]
        );
    }

    #[test]
    fn done_and_malformed_lines() {
        let mut parser = SseParser::new();
        let events = parser.push(
            b"data: {\"a\":1}\n\n\
              data: [DONE]\n\n\
              data:{\"b\":2}\n\n\
              this line is malformed\n\n",
        );
        assert_eq!(
            events,
            vec![
                SseEvent {
                    event: None,
                    data: "{\"a\":1}".to_string(),
                },
                SseEvent {
                    event: None,
                    data: "[DONE]".to_string(),
                },
                SseEvent {
                    event: None,
                    data: "{\"b\":2}".to_string(),
                },
            ]
        );
    }

    #[test]
    fn crlf_and_split_chunks() {
        let mut parser = SseParser::new();
        let mut events = parser.push(b"data: hel");
        events.extend(parser.push(b"lo\r\n\r\n"));
        assert_eq!(
            events,
            vec![SseEvent {
                event: None,
                data: "hello".to_string(),
            }]
        );
    }

    #[test]
    fn finish_dispatches_without_blank_line() {
        let mut parser = SseParser::new();
        assert!(parser.push(b"data: tail").is_empty());
        assert_eq!(
            parser.finish(),
            vec![SseEvent {
                event: None,
                data: "tail".to_string(),
            }]
        );
    }

    #[test]
    fn reusing_matches_legacy_across_chunk_splits_and_field_variants() {
        let chunks: [&[u8]; 7] = [
            b": keepalive\n\n",
            b"event: content_block_delta\r\ndata: first\r\n",
            b"data: second\n\n",
            b"data:{\"b\":2}\n\n",
            b"this line is malformed\n\n",
            b"event: ping\nretry: 2500\ndata: tail",
            b"\n\n",
        ];
        let mut legacy = SseParser::new();
        let mut reusing = SseParser::new();
        let mut expected = Vec::new();
        let mut actual = Vec::new();
        for chunk in chunks {
            expected.extend(legacy.push(chunk));
            actual.extend_from_slice(reusing.push_reusing(chunk));
        }
        expected.extend(legacy.finish());
        actual.extend_from_slice(reusing.finish_reusing());
        assert_eq!(actual, expected);
        assert_eq!(reusing.retry(), Some(2_500));
        assert_eq!(legacy.retry(), reusing.retry());
        assert_eq!(actual.len(), 3);
    }

    #[test]
    fn reusing_finish_without_blank_line_matches_legacy() {
        let mut legacy = SseParser::new();
        let mut reusing = SseParser::new();
        assert!(legacy.push(b"data: tail").is_empty());
        assert!(reusing.push_reusing(b"data: tail").is_empty());
        let expected = legacy.finish();
        let actual = reusing.finish_reusing();
        assert_eq!(actual, expected.as_slice());
        assert_eq!(
            actual,
            &[SseEvent {
                event: None,
                data: "tail".to_string(),
            }]
        );
    }

    #[test]
    fn reusing_retains_data_and_event_name_buffers() {
        let mut parser = SseParser::new();
        let big = "x".repeat(4_096);
        let chunk = format!("event: delta\ndata: {big}\n\n");
        let first = parser.push_reusing(chunk.as_bytes()).to_vec();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].data.len(), big.len());
        assert_eq!(first[0].event.as_deref(), Some("delta"));

        let second = parser.push_reusing(b"data: small\n\n");
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].data, "small");
        assert!(second[0].event.is_none());
        assert!(
            parser.data.capacity() >= big.len(),
            "data capacity reused: {}",
            parser.data.capacity()
        );
        assert!(
            parser
                .reuse
                .spare_event
                .as_ref()
                .is_some_and(|name| name.capacity() >= "delta".len()),
            "event-name capacity reused"
        );
    }

    #[test]
    fn reusing_handles_empty_chunks_and_blank_lines_without_spurious_events() {
        let mut parser = SseParser::new();
        assert!(parser.push_reusing(b"").is_empty());
        assert!(parser.push_reusing(b"\n\n").is_empty());
        assert!(parser.push_reusing(b": comment\r\n\r\n").is_empty());
        assert!(parser.push_reusing(b"retry: 10\n\n").is_empty());
        assert_eq!(parser.retry(), Some(10));
        assert!(parser.finish_reusing().is_empty());
    }
}
