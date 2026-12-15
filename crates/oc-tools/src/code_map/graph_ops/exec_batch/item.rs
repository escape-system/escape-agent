use serde_json::{Value, json};

use crate::ToolError;

pub(in super::super) struct BatchItem {
    pub(in super::super) verb: String,
    pub(in super::super) arg: String,
}

impl BatchItem {
    /// Only the verbs actually registered in ripwire's `batch` sub-verb table.
    pub(in super::super) fn supports_mcp_batch(&self) -> bool {
        matches!(
            self.verb.as_str(),
            "find_symbol"
                | "symbol"
                | "uses"
                | "references"
                | "find_referencing_symbols"
                | "callees"
                | "impact"
                | "grep"
                | "for"
                | "map"
                | "analyze"
                | "fetch_body"
                | "expand"
                | "path_between"
                | "exemplar"
                | "owners"
                | "mentions"
                | "lego"
                | "cochange"
                | "slice"
                | "edit_check"
        )
    }

    pub(super) fn to_mcp_json(&self, limit: usize) -> Value {
        match self.verb.as_str() {
            "find_symbol" | "symbol" => {
                json!({ "verb": "find_symbol", "symbol": self.arg, "limit": limit })
            }
            "uses" | "references" => {
                json!({ "verb": "uses", "symbol": self.arg, "limit": limit })
            }
            "find_referencing_symbols" => {
                json!({ "verb": "find_referencing_symbols", "symbol": self.arg, "limit": limit })
            }
            "callees" => json!({ "verb": "callees", "symbol": self.arg, "limit": limit }),
            "impact" => json!({ "verb": "impact", "symbol": self.arg, "limit": limit }),
            "grep" => json!({ "verb": "grep", "pattern": self.arg, "limit": limit, "in": "any" }),
            "for" | "map" => json!({ "verb": "for", "task": self.arg, "limit": limit }),
            "analyze" => json!({ "verb": "analyze" }),
            "fetch_body" | "expand" => {
                let handle =
                    resolve_direct_handle(&self.arg, None).unwrap_or_else(|| self.arg.clone());
                json!({ "verb": "fetch_body", "handle": handle })
            }
            "path_between" => {
                let (from, to) = parse_connect_endpoints(&self.arg)
                    .unwrap_or_else(|| (self.arg.clone(), String::new()));
                json!({ "verb": "path_between", "from": from, "to": to })
            }
            "exemplar" => {
                if matches!(
                    self.arg.as_str(),
                    "fn" | "method" | "class" | "struct" | "iface" | "var"
                ) {
                    json!({ "verb": "exemplar", "kind": self.arg })
                } else {
                    json!({ "verb": "exemplar", "task": self.arg })
                }
            }
            "owners" => {
                if self.arg.is_empty() {
                    json!({ "verb": "owners", "limit": limit })
                } else {
                    json!({ "verb": "owners", "symbol": self.arg, "limit": limit })
                }
            }
            "mentions" => json!({ "verb": "mentions", "symbol": self.arg, "limit": limit }),
            "lego" => json!({ "verb": "lego", "type": self.arg, "limit": limit }),
            "cochange" => json!({ "verb": "cochange", "file": self.arg, "limit": limit }),
            "slice" => json!({ "verb": "slice", "symbol": self.arg }),
            "edit_check" => json!({ "verb": "edit_check", "symbol": self.arg, "limit": limit }),
            _ => json!({ "verb": self.verb, "symbol": self.arg }),
        }
    }
}

pub(in super::super) fn parse_batch_item(raw: &str) -> Result<BatchItem, ToolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ToolError::new("Empty sub-query in `batch` `queries`"));
    }
    if let Some((verb, arg)) = trimmed.split_once(':') {
        return Ok(BatchItem {
            verb: verb.trim().to_lowercase(),
            arg: arg.trim().to_string(),
        });
    }
    Ok(BatchItem {
        verb: trimmed.to_lowercase(),
        arg: String::new(),
    })
}

pub(in super::super) fn parse_connect_endpoints(raw: &str) -> Option<(String, String)> {
    let items = parse_connect_endpoints_list(raw);
    if items.len() >= 2 {
        Some((items[0].clone(), items[1].clone()))
    } else {
        None
    }
}

pub(in super::super) fn parse_connect_endpoints_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains("->") || trimmed.contains("..") || trimmed.contains(',') {
        let mut out = Vec::new();
        for chunk in trimmed
            .split("->")
            .flat_map(|s| s.split(".."))
            .flat_map(|s| s.split(','))
        {
            let sym = chunk.trim();
            if !sym.is_empty() && out.len() < 16 {
                out.push(sym.to_string());
            }
        }
        return out;
    }
    trimmed
        .split_whitespace()
        .take(16)
        .map(ToString::to_string)
        .collect()
}

pub(in super::super) fn resolve_direct_handle(
    query: &str,
    rel_scope: Option<&str>,
) -> Option<String> {
    let q = query.trim();
    if q.starts_with("sym#") || q.starts_with('@') {
        return Some(q.to_string());
    }
    if let Some((file_part, rest)) = q.rsplit_once(':')
        && rest.trim().parse::<usize>().is_ok()
    {
        let file = match rel_scope {
            Some(prefix) if !file_part.contains('/') && !prefix.contains('.') => {
                format!("{prefix}/{}", file_part.trim())
            }
            _ => file_part.trim().to_string(),
        };
        return Some(format!("@{file}:{}", rest.trim()));
    }
    None
}
