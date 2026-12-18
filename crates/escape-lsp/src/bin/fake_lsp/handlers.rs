//! Request handlers and JSON-RPC frame helpers for `fake-lsp`.

use std::io::Write;

use escape_lsp::rpc::RequestId;
use serde_json::{Value, json};

pub(super) fn handle_navigation(
    out: &mut impl Write,
    id: &RequestId,
    method: &str,
    params: &Value,
) -> bool {
    match method {
        "textDocument/hover" => {
            let (line, character) = position_of(params);
            send(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "contents": {
                            "kind": "markdown",
                            "value": format!("hover {line}:{character}")
                        },
                        "range": range(0, 1, 0, 3)
                    }
                }),
            );
        }
        "textDocument/definition" | "textDocument/implementation" => {
            let uri = text_document_uri(params);
            send(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": [{
                        "uri": uri,
                        "range": range(0, 0, 0, 4)
                    }]
                }),
            );
        }
        "textDocument/references" => {
            let uri = text_document_uri(params);
            send(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": [
                        { "uri": uri, "range": range(0, 0, 0, 2) },
                        { "uri": uri, "range": range(1, 0, 1, 2) }
                    ]
                }),
            );
        }
        "textDocument/documentSymbol" => {
            send(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": [{
                        "name": "fake_symbol",
                        "kind": 12,
                        "range": range(0, 0, 2, 0),
                        "selectionRange": range(0, 3, 0, 8)
                    }]
                }),
            );
        }
        "workspace/symbol" => {
            let query = params
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let symbols: Vec<Value> = (0..60)
                .map(|index| {
                    json!({
                        "name": format!("{query}_{index}"),
                        "kind": 12,
                        "location": {
                            "uri": "file:///workspace/fake.rs",
                            "range": range(index, 0, index, 1)
                        }
                    })
                })
                .collect();
            send(
                out,
                &json!({ "jsonrpc": "2.0", "id": id, "result": symbols }),
            );
        }
        _ => return false,
    }
    true
}

pub(super) fn handle_hierarchy(
    out: &mut impl Write,
    id: &RequestId,
    method: &str,
    params: &Value,
) -> bool {
    match method {
        "textDocument/prepareCallHierarchy" => {
            let uri = text_document_uri(params);
            send(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": [{
                        "name": "fake_fn",
                        "kind": 12,
                        "uri": uri,
                        "range": range(0, 0, 3, 0),
                        "selectionRange": range(0, 3, 0, 10)
                    }]
                }),
            );
        }
        "callHierarchy/incomingCalls" | "callHierarchy/outgoingCalls" => {
            send(
                out,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": [{
                        "from": {
                            "name": "caller",
                            "kind": 12,
                            "uri": "file:///workspace/fake.rs",
                            "range": range(0, 0, 1, 0),
                            "selectionRange": range(0, 3, 0, 9)
                        },
                        "fromRanges": [range(0, 0, 0, 3)]
                    }]
                }),
            );
        }
        _ => return false,
    }
    true
}

pub(super) fn handle_diagnostic(
    out: &mut impl Write,
    id: &RequestId,
    method: &str,
    params: &Value,
) -> bool {
    if method != "textDocument/diagnostic" {
        return false;
    }
    let previous = params.get("previousResultId").and_then(Value::as_str);
    if previous == Some("fake-1") {
        send(
            out,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "kind": "unchanged", "resultId": "fake-1" }
            }),
        );
    } else {
        send(
            out,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "kind": "full",
                    "resultId": "fake-1",
                    "items": sample_diagnostics("pull error")
                }
            }),
        );
    }
    true
}

pub(super) fn sample_diagnostics(message: &str) -> Value {
    json!([
        {
            "range": range(0, 1, 0, 3),
            "severity": 1,
            "code": "E001",
            "source": "fake",
            "message": message
        },
        {
            "range": range(1, 0, 1, 4),
            "severity": 2,
            "code": "W001",
            "source": "fake",
            "message": "fake warning"
        }
    ])
}

fn range(start_line: usize, start_char: usize, end_line: usize, end_char: usize) -> Value {
    json!({
        "start": { "line": start_line, "character": start_char },
        "end": { "line": end_line, "character": end_char }
    })
}

fn position_of(params: &Value) -> (u64, u64) {
    let position = &params["position"];
    (
        position.get("line").and_then(Value::as_u64).unwrap_or(0),
        position
            .get("character")
            .and_then(Value::as_u64)
            .unwrap_or(0),
    )
}

fn text_document_uri(params: &Value) -> Value {
    params
        .get("textDocument")
        .and_then(|document| document.get("uri"))
        .cloned()
        .unwrap_or(Value::Null)
}

pub(super) fn compact(value: &Value) -> String {
    let text = value.to_string();
    if text.len() > 240 {
        let mut end = 240;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &text[..end])
    } else {
        text
    }
}

pub(super) fn send(out: &mut impl Write, message: &Value) {
    if let Ok(frame) = escape_lsp::rpc::encode_message(message) {
        let _ = out.write_all(&frame);
        let _ = out.flush();
    }
}
