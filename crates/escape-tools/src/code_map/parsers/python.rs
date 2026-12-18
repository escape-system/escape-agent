//! Python `def`/`class` scanning, including indentation-based method detection.

use super::{clean_signature, extract_ident};
use crate::code_map::{Symbol, SymbolKind, Visibility};

pub(super) fn parse_python_symbols(content: &str) -> Vec<Symbol> {
    let mut symbols = Vec::new();
    // Stack of enclosing block `(indent, is_class)`.
    let mut scopes: Vec<(usize, bool)> = Vec::new();

    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        if !trimmed.starts_with('@') {
            while scopes
                .last()
                .is_some_and(|&(scope_indent, _)| indent <= scope_indent)
            {
                scopes.pop();
            }
        }
        if trimmed.starts_with("def ") || trimmed.starts_with("async def ") {
            let after = trimmed
                .trim_start_matches("async ")
                .trim_start_matches("def ")
                .trim();
            let name = extract_ident(after);
            let is_method = scopes.last().is_some_and(|&(_, is_class)| is_class);
            let vis = if name.starts_with('_') {
                Visibility::Private
            } else {
                Visibility::Public
            };
            symbols.push(Symbol {
                name,
                kind: if is_method {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                },
                signature: clean_signature(trimmed),
                line: idx + 1,
                doc: None,
                visibility: vis,
            });
            scopes.push((indent, false));
        } else if let Some(after) = trimmed.strip_prefix("class ") {
            let name = extract_ident(after);
            let vis = if name.starts_with('_') {
                Visibility::Private
            } else {
                Visibility::Public
            };
            symbols.push(Symbol {
                name,
                kind: SymbolKind::Class,
                signature: clean_signature(trimmed),
                line: idx + 1,
                doc: None,
                visibility: vis,
            });
            scopes.push((indent, true));
        }
    }

    symbols
}
