//! TypeScript/JavaScript declarations.

use super::{clean_signature, extract_ident};
use crate::code_map::{Symbol, SymbolKind, Visibility};

pub(super) fn parse_ts_js_symbols(content: &str) -> Vec<Symbol> {
    let mut symbols = Vec::new();

    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
        {
            continue;
        }

        let (is_export, rest) = if let Some(after) = trimmed.strip_prefix("export ") {
            let after = after.trim_start();
            let after = after
                .strip_prefix("default")
                .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
                .map_or(after, str::trim_start);
            (true, after)
        } else {
            (false, trimmed)
        };
        let vis = if is_export {
            Visibility::Public
        } else {
            Visibility::Private
        };

        if let Some(after) = rest.strip_prefix("function ") {
            let name = extract_ident(after);
            symbols.push(Symbol {
                name,
                kind: SymbolKind::Function,
                signature: clean_signature(trimmed),
                line: idx + 1,
                doc: None,
                visibility: vis,
            });
        } else if let Some(after) = rest.strip_prefix("async function ") {
            let name = extract_ident(after);
            symbols.push(Symbol {
                name,
                kind: SymbolKind::Function,
                signature: clean_signature(trimmed),
                line: idx + 1,
                doc: None,
                visibility: vis,
            });
        } else if let Some(after) = rest.strip_prefix("class ") {
            let name = extract_ident(after);
            symbols.push(Symbol {
                name,
                kind: SymbolKind::Class,
                signature: clean_signature(trimmed),
                line: idx + 1,
                doc: None,
                visibility: vis,
            });
        } else if let Some(after) = rest.strip_prefix("interface ") {
            let name = extract_ident(after);
            symbols.push(Symbol {
                name,
                kind: SymbolKind::Interface,
                signature: clean_signature(trimmed),
                line: idx + 1,
                doc: None,
                visibility: vis,
            });
        } else if let Some(after) = rest.strip_prefix("type ") {
            let name = extract_ident(after);
            symbols.push(Symbol {
                name,
                kind: SymbolKind::Type,
                signature: clean_signature(trimmed),
                line: idx + 1,
                doc: None,
                visibility: vis,
            });
        } else if is_export && (rest.starts_with("const ") || rest.starts_with("let ")) {
            let after = rest
                .strip_prefix("const ")
                .or_else(|| rest.strip_prefix("let "))
                .unwrap_or(rest)
                .trim();
            let name = extract_ident(after);
            symbols.push(Symbol {
                name,
                kind: SymbolKind::Function,
                signature: clean_signature(trimmed),
                line: idx + 1,
                doc: None,
                visibility: vis,
            });
        }
    }

    symbols
}
