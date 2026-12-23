//! `lsp` and `lsp_diagnostics` tool operations.
//!
//! Input positions are one-based; LSP positions are zero-based. All results
//! are JSON: raw LSP responses for navigation/hover/symbols, and the bounded
//! diagnostics array for the diagnostics operations.

mod format;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::LspError;
use crate::position::user_position_to_offset;
use crate::supervisor::LspSupervisor;
use crate::uri::path_to_uri;

pub use format::{EditDiagnostics, diagnostics, edit_diagnostics, format_errors};

/// Maximum number of workspace symbols returned to the model.
pub const WORKSPACE_SYMBOL_LIMIT: usize = 50;
/// Maximum severity-1 errors appended to edit/write output.
pub const ERROR_TEXT_LIMIT: usize = 20;

/// Supported `lsp` operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspOperation {
    /// `textDocument/definition`
    GoToDefinition,
    /// `textDocument/references`
    FindReferences,
    /// `textDocument/hover`
    Hover,
    /// `textDocument/documentSymbol`
    DocumentSymbol,
    /// `workspace/symbol`
    WorkspaceSymbol,
    /// `textDocument/implementation`
    GoToImplementation,
    /// `textDocument/prepareCallHierarchy`
    PrepareCallHierarchy,
    /// `callHierarchy/incomingCalls`
    IncomingCalls,
    /// `callHierarchy/outgoingCalls`
    OutgoingCalls,
    /// Cached diagnostics (also exposed as `lsp_diagnostics`).
    Diagnostics,
}

impl LspOperation {
    /// Parse the wire operation name. Snake-case aliases are accepted.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let normalized = value.trim();
        match normalized {
            "goToDefinition" | "go_to_definition" | "definition" => Some(Self::GoToDefinition),
            "findReferences" | "find_references" | "references" => Some(Self::FindReferences),
            "hover" => Some(Self::Hover),
            "documentSymbol" | "document_symbol" | "documentSymbols" => Some(Self::DocumentSymbol),
            "workspaceSymbol" | "workspace_symbol" | "workspaceSymbols" => {
                Some(Self::WorkspaceSymbol)
            }
            "goToImplementation" | "go_to_implementation" | "implementation" => {
                Some(Self::GoToImplementation)
            }
            "prepareCallHierarchy" | "prepare_call_hierarchy" => Some(Self::PrepareCallHierarchy),
            "incomingCalls" | "incoming_calls" => Some(Self::IncomingCalls),
            "outgoingCalls" | "outgoing_calls" => Some(Self::OutgoingCalls),
            "diagnostics" => Some(Self::Diagnostics),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::GoToDefinition => "goToDefinition",
            Self::FindReferences => "findReferences",
            Self::Hover => "hover",
            Self::DocumentSymbol => "documentSymbol",
            Self::WorkspaceSymbol => "workspaceSymbol",
            Self::GoToImplementation => "goToImplementation",
            Self::PrepareCallHierarchy => "prepareCallHierarchy",
            Self::IncomingCalls => "incomingCalls",
            Self::OutgoingCalls => "outgoingCalls",
            Self::Diagnostics => "diagnostics",
        }
    }
}

/// Input accepted by the `lsp` tool.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LspToolInput {
    /// Operation name.
    pub operation: String,
    /// Absolute (or workspace-relative) file path.
    #[serde(default)]
    pub file_path: Option<String>,
    /// One-based line.
    #[serde(default)]
    pub line: Option<u32>,
    /// One-based UTF-16 character offset.
    #[serde(default)]
    pub character: Option<u32>,
    /// Optional symbol query for `workspaceSymbol`.
    #[serde(default)]
    pub query: Option<String>,
}

impl LspToolInput {
    /// Parse from a JSON object, normalizing grammar-filled empty optional
    /// strings (`""`) and zero 1-based positions (`0`) into `None`.
    pub fn from_value(value: Value) -> Result<Self, LspError> {
        let mut parsed: Self = serde_json::from_value(value)
            .map_err(|error| LspError::InvalidParams(error.to_string()))?;
        parsed.file_path = parsed
            .file_path
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty());
        parsed.query = parsed
            .query
            .map(|q| q.trim().to_owned())
            .filter(|q| !q.is_empty());
        if parsed.line == Some(0) {
            parsed.line = None;
        }
        if parsed.character == Some(0) {
            parsed.character = None;
        }
        Ok(parsed)
    }
}

/// Run one `lsp` tool operation.
pub async fn execute(supervisor: &LspSupervisor, input: &LspToolInput) -> Result<Value, LspError> {
    let operation = LspOperation::parse(&input.operation)
        .ok_or_else(|| LspError::Unsupported(input.operation.clone()))?;

    if operation == LspOperation::Diagnostics {
        let file = resolve_path(supervisor, &required_file(input)?);
        return Ok(supervisor.diagnostics_json(&file).await);
    }
    if operation == LspOperation::WorkspaceSymbol {
        return workspace_symbol(supervisor, input).await;
    }

    let file = resolve_path(supervisor, &required_file(input)?);
    let line = input.line.unwrap_or(1);
    let character = input.character.unwrap_or(1);
    let client = supervisor.client_for_file(&file).await?;
    client.touch_file(&file, false).await?;
    let canonical = canonical_or_owned(&file);
    let uri = path_to_uri(&canonical);
    let position = client.wire_position(&canonical, line, character).await?;
    let position_json = position.to_json();
    let text_document = json!({ "uri": uri });

    match operation {
        LspOperation::GoToDefinition => {
            client
                .request(
                    "textDocument/definition",
                    json!({ "textDocument": text_document, "position": position_json }),
                )
                .await
        }
        LspOperation::FindReferences => {
            client
                .request(
                    "textDocument/references",
                    json!({
                        "textDocument": text_document,
                        "position": position_json,
                        "context": { "includeDeclaration": true }
                    }),
                )
                .await
        }
        LspOperation::Hover => {
            client
                .request(
                    "textDocument/hover",
                    json!({ "textDocument": text_document, "position": position_json }),
                )
                .await
        }
        LspOperation::DocumentSymbol => {
            client
                .request(
                    "textDocument/documentSymbol",
                    json!({ "textDocument": text_document }),
                )
                .await
        }
        LspOperation::GoToImplementation => {
            client
                .request(
                    "textDocument/implementation",
                    json!({ "textDocument": text_document, "position": position_json }),
                )
                .await
        }
        LspOperation::PrepareCallHierarchy => {
            client
                .request(
                    "textDocument/prepareCallHierarchy",
                    json!({ "textDocument": text_document, "position": position_json }),
                )
                .await
        }
        LspOperation::IncomingCalls | LspOperation::OutgoingCalls => {
            let prepared = client
                .request(
                    "textDocument/prepareCallHierarchy",
                    json!({ "textDocument": text_document, "position": position_json }),
                )
                .await?;
            let Some(item) = prepared.as_array().and_then(|items| items.first()).cloned() else {
                return Ok(json!([]));
            };
            let method = if operation == LspOperation::IncomingCalls {
                "callHierarchy/incomingCalls"
            } else {
                "callHierarchy/outgoingCalls"
            };
            client.request(method, json!({ "item": item })).await
        }
        // Both operations returned early above; keep the match exhaustive without a
        // panic in a library path if that invariant ever changes.
        LspOperation::WorkspaceSymbol | LspOperation::Diagnostics => Err(LspError::InvalidParams(
            format!("operation `{}` is not handled here", input.operation),
        )),
    }
}

async fn workspace_symbol(
    supervisor: &LspSupervisor,
    input: &LspToolInput,
) -> Result<Value, LspError> {
    let (client, query) = match (&input.file_path, &input.query) {
        (_, Some(query)) if !query.trim().is_empty() => (
            match &input.file_path {
                Some(path) => {
                    supervisor
                        .client_for_file(&resolve_path(supervisor, Path::new(path)))
                        .await?
                }
                None => supervisor.client_for_workspace().await?,
            },
            query.trim().to_owned(),
        ),
        (Some(path), _) => {
            let file = resolve_path(supervisor, Path::new(path));
            let text = std::fs::read_to_string(&file).map_err(LspError::Io)?;
            let line = input.line.unwrap_or(1);
            let character = input.character.unwrap_or(1);
            let (_, offset) = user_position_to_offset(&text, line, character);
            let query = format::identifier_at(&text, offset).ok_or_else(|| {
                LspError::InvalidParams(
                    "workspaceSymbol requires `query` or an identifier at the given position"
                        .into(),
                )
            })?;
            (supervisor.client_for_file(&file).await?, query)
        }
        (None, _) => {
            return Err(LspError::InvalidParams(
                "workspaceSymbol requires `query` or `filePath` with `line` and `character`".into(),
            ));
        }
    };

    let result = client
        .request("workspace/symbol", json!({ "query": query }))
        .await?;
    let symbols = result.as_array().cloned().unwrap_or_default();
    let truncated = symbols.len() > WORKSPACE_SYMBOL_LIMIT;
    let symbols: Vec<Value> = symbols.into_iter().take(WORKSPACE_SYMBOL_LIMIT).collect();
    Ok(json!({ "symbols": symbols, "truncated": truncated }))
}

fn required_file(input: &LspToolInput) -> Result<PathBuf, LspError> {
    let operation = match LspOperation::parse(&input.operation) {
        Some(operation) => operation.name(),
        None => input.operation.as_str(),
    };
    input
        .file_path
        .as_deref()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| LspError::InvalidParams(format!("`filePath` is required for {operation}")))
}

fn canonical_or_owned(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn resolve_path(supervisor: &LspSupervisor, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        supervisor.workspace_root().join(path)
    }
}
