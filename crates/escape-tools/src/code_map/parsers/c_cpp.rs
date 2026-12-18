//! C/C++ structural scanning (`class`, `struct`, `enum`, `namespace`, functions/methods).

use super::{clean_signature, extract_ident};
use crate::code_map::{Symbol, SymbolKind, Visibility};

pub(super) fn parse_c_cpp_symbols(content: &str) -> Vec<Symbol> {
    let mut symbols = Vec::new();
    let mut brace_depth: usize = 0;

    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        let line_no = idx + 1;
        let top_level = brace_depth == 0;

        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('#')
        {
            update_brace_depth(trimmed, &mut brace_depth);
            continue;
        }

        if let Some(after) = trimmed.strip_prefix("class ") {
            push_named(&mut symbols, after, SymbolKind::Class, trimmed, line_no);
        } else if let Some(after) = trimmed.strip_prefix("struct ") {
            push_named(&mut symbols, after, SymbolKind::Struct, trimmed, line_no);
        } else if let Some(after) = trimmed
            .strip_prefix("enum class ")
            .or_else(|| trimmed.strip_prefix("enum struct "))
            .or_else(|| trimmed.strip_prefix("enum "))
        {
            push_named(&mut symbols, after, SymbolKind::Enum, trimmed, line_no);
        } else if let Some(after) = trimmed.strip_prefix("namespace ") {
            push_named(&mut symbols, after, SymbolKind::Module, trimmed, line_no);
        } else if top_level && let Some(fn_name) = extract_c_cpp_function_name(trimmed) {
            let vis = if trimmed.starts_with("static ") {
                Visibility::Private
            } else {
                Visibility::Public
            };
            symbols.push(Symbol {
                name: fn_name,
                kind: SymbolKind::Function,
                signature: clean_signature(trimmed),
                line: line_no,
                doc: None,
                visibility: vis,
            });
        }

        update_brace_depth(trimmed, &mut brace_depth);
    }

    symbols
}

fn push_named(symbols: &mut Vec<Symbol>, after: &str, kind: SymbolKind, raw: &str, line: usize) {
    let name = extract_ident(after);
    if !name.is_empty() {
        symbols.push(Symbol {
            name,
            kind,
            signature: clean_signature(raw),
            line,
            doc: None,
            visibility: Visibility::Public,
        });
    }
}

fn extract_c_cpp_function_name(trimmed: &str) -> Option<String> {
    if trimmed.ends_with(';') || trimmed.starts_with("typedef ") || trimmed.starts_with("using ") {
        return None;
    }
    let open_paren = trimmed.find('(')?;
    let before_paren = trimmed[..open_paren].trim();
    if before_paren.is_empty() || before_paren.contains('=') {
        return None;
    }
    // Check that it ends at a body `{` or function signature close `)` (multi-line `{`).
    let has_body = trimmed.contains('{')
        || trimmed.ends_with(')')
        || trimmed.ends_with("const")
        || trimmed.ends_with("noexcept")
        || trimmed.ends_with("override");
    if !has_body {
        return None;
    }
    let candidate = before_paren
        .split_whitespace()
        .last()?
        .trim_start_matches(['*', '&']);
    let ident_src = candidate.rsplit("::").next().unwrap_or(candidate);
    let name = extract_ident(ident_src);
    if name.is_empty()
        || matches!(
            name.as_str(),
            "if" | "for" | "while" | "switch" | "catch" | "return" | "sizeof" | "alignof"
        )
    {
        return None;
    }
    Some(name)
}

fn update_brace_depth(trimmed: &str, depth: &mut usize) {
    let code = trimmed.split("//").next().unwrap_or(trimmed);
    for ch in code.chars() {
        match ch {
            '{' => *depth += 1,
            '}' => *depth = depth.saturating_sub(1),
            _ => {}
        }
    }
}
