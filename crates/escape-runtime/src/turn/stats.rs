use escape_types::message::ToolContent;

/// Per-turn counters that remain volatile runtime accounting (tool call count
/// for the step budget). Verification and mutation evidence lives in the
/// durable ledger (`turn::verify::derive`), never in these stats.
#[derive(Debug, Default)]
pub(super) struct TurnStats {
    pub(super) tool_calls: usize,
}

pub(in crate::turn) fn tool_text(content: &[ToolContent]) -> String {
    content
        .iter()
        .map(|part| match part {
            ToolContent::Text { text } => text.clone(),
            ToolContent::File { uri, mime, name } => {
                if uri.starts_with("data:") {
                    let payload_len = uri
                        .split_once(',')
                        .map_or(uri.len(), |(_, rest)| rest.len());
                    let approx_bytes = payload_len * 3 / 4;
                    match name.as_deref().filter(|name| !name.is_empty()) {
                        Some(name) => format!("[file {mime} ({name}): {approx_bytes} bytes]"),
                        None => format!("[file {mime}: {approx_bytes} bytes]"),
                    }
                } else {
                    format!("[file {mime}: {uri}]")
                }
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
