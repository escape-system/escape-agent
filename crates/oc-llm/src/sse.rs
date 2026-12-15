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

/// Text lines are assembled per byte chunk; complete lines are decoded as UTF-8.
#[derive(Debug, Default)]
pub struct SseParser {
    line: Vec<u8>,
    data: String,
    event: Option<String>,
    retry: Option<u64>,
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
}
