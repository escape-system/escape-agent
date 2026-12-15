//! TypeScript/JavaScript declarations.

use super::{clean_signature, extract_ident};
use crate::code_map::{Symbol, SymbolKind, Visibility};

pub(super) fn parse_ts_js_symbols(content: &str) -> Vec<Symbol> {
    let mut symbols = Vec::new();
    let mut class_brace_depth: Option<i32> = None;
    let mut brace_depth: i32 = 0;

    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        let line_delta = ts_brace_delta(trimmed);
        let in_class_body = class_brace_depth.is_some_and(|cd| brace_depth == cd);
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
        {
            brace_depth += line_delta;
            if class_brace_depth.is_some_and(|cd| brace_depth < cd) {
                class_brace_depth = None;
            }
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
        } else if let Some(after) = rest
            .strip_prefix("class ")
            .or_else(|| rest.strip_prefix("abstract class "))
        {
            let name = extract_ident(after);
            symbols.push(Symbol {
                name,
                kind: SymbolKind::Class,
                signature: clean_signature(trimmed),
                line: idx + 1,
                doc: None,
                visibility: vis,
            });
            if line_delta > 0 && class_brace_depth.is_none() {
                class_brace_depth = Some(brace_depth + 1);
            }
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
        } else if in_class_body && let Some((method_name, method_vis)) = parse_ts_method(rest) {
            symbols.push(Symbol {
                name: method_name,
                kind: SymbolKind::Method,
                signature: clean_signature(trimmed),
                line: idx + 1,
                doc: None,
                visibility: method_vis,
            });
        }

        brace_depth += line_delta;
        if class_brace_depth.is_some_and(|cd| brace_depth < cd) {
            class_brace_depth = None;
        }
    }

    symbols
}

fn ts_brace_delta(line: &str) -> i32 {
    let mut delta = 0_i32;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let bytes = line.as_bytes();
    let mut i = 0_usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        if matches!(b, b'"' | b'\'' | b'`') {
            quote = Some(b);
        } else if b == b'{' {
            delta += 1;
        } else if b == b'}' {
            delta -= 1;
        }
        i += 1;
    }
    delta
}

fn parse_ts_method(rest: &str) -> Option<(String, Visibility)> {
    let mut vis = Visibility::Public;
    let mut s = rest.trim_start();
    loop {
        if let Some(after) = s.strip_prefix("public ") {
            s = after.trim_start();
            vis = Visibility::Public;
        } else if let Some(after) = s
            .strip_prefix("private ")
            .or_else(|| s.strip_prefix("protected "))
        {
            s = after.trim_start();
            vis = Visibility::Private;
        } else if let Some(after) = s
            .strip_prefix("static ")
            .or_else(|| s.strip_prefix("async "))
            .or_else(|| s.strip_prefix("readonly "))
            .or_else(|| s.strip_prefix("override "))
            .or_else(|| s.strip_prefix("abstract "))
            .or_else(|| s.strip_prefix("get "))
            .or_else(|| s.strip_prefix("set "))
        {
            s = after.trim_start();
        } else {
            break;
        }
    }
    let name = extract_ident(s);
    if name.is_empty()
        || matches!(
            name.as_str(),
            "constructor" | "if" | "for" | "while" | "switch" | "catch" | "return" | "throw"
        )
    {
        return None;
    }
    let after_name = s[name.len()..].trim_start();
    if after_name.starts_with('(') || after_name.starts_with('<') {
        Some((name, vis))
    } else {
        None
    }
}
