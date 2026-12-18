//! SSE framing, incremental UTF-8 assembly, usage accounting, and finish-reason mapping.

use escape_llm::Usage;
use serde_json::Value;

pub(super) fn append_utf8_chunk(raw_bytes: &mut Vec<u8>, chunk: &[u8], out: &mut String) {
    if raw_bytes.is_empty()
        && let Ok(text) = std::str::from_utf8(chunk)
    {
        out.push_str(text);
        return;
    }
    raw_bytes.extend_from_slice(chunk);
    loop {
        match std::str::from_utf8(raw_bytes) {
            Ok(text) => {
                out.push_str(text);
                raw_bytes.clear();
                break;
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if valid > 0
                    && let Ok(prefix) = std::str::from_utf8(&raw_bytes[..valid])
                {
                    out.push_str(prefix);
                }
                if let Some(invalid_len) = err.error_len() {
                    out.push('\u{FFFD}');
                    raw_bytes.drain(..valid + invalid_len);
                } else {
                    raw_bytes.drain(..valid);
                    break;
                }
            }
        }
    }
}

pub(super) fn pop_next_sse_frame(buffer: &mut String) -> Option<String> {
    let lf = buffer.find("\n\n").map(|pos| (pos, 2usize));
    let crlf = buffer.find("\r\n\r\n").map(|pos| (pos, 4usize));
    let (pos, delim_len) = match (lf, crlf) {
        (Some(a), Some(b)) => {
            if a.0 <= b.0 {
                a
            } else {
                b
            }
        }
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return None,
    };
    let frame = buffer[..pos].to_owned();
    buffer.drain(..pos + delim_len);
    Some(frame)
}

pub(super) fn extract_sse_data(frame: &str) -> Option<String> {
    let mut lines = Vec::new();
    for line in frame.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data:") {
            lines.push(rest.trim_start());
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

pub(super) fn update_usage(usage: &mut Usage, meta: &Value) {
    let prompt = meta.get("promptTokenCount").and_then(Value::as_u64);
    let candidates = meta.get("candidatesTokenCount").and_then(Value::as_u64);
    let thoughts = meta.get("thoughtsTokenCount").and_then(Value::as_u64);
    let total = meta.get("totalTokenCount").and_then(Value::as_u64);
    let cached = meta.get("cachedContentTokenCount").and_then(Value::as_u64);

    if let Some(p) = prompt {
        usage.input_tokens = Some(p);
    }
    if candidates.is_some() || thoughts.is_some() {
        usage.output_tokens = Some(candidates.unwrap_or(0) + thoughts.unwrap_or(0));
    }
    if let Some(t) = thoughts {
        usage.reasoning_tokens = Some(t);
    }
    if let Some(tot) = total {
        usage.total_tokens = Some(tot);
    }
    if let Some(c) = cached {
        usage.cache_read_input_tokens = Some(c);
    }
}

pub(super) fn map_finish_reason(raw: Option<&str>, has_tools: bool) -> String {
    if has_tools {
        return "tool-calls".to_owned();
    }
    match raw {
        Some("MAX_TOKENS") => "length".to_owned(),
        Some("SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" | "BLOCKLIST") => {
            "content-filter".to_owned()
        }
        _ => "stop".to_owned(),
    }
}
