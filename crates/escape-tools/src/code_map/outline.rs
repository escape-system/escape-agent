//! `outline` operation backed by `ripwire --pack-signatures`.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::json;

use super::CodeMapTool;
use super::files::relative_to;
use super::graph_ops::{
    extract_xml_attr, require_ripwire_binary, ripwire_failure_error, timeout_error,
};
use super::ripwire::{
    RipwireFailure, compact_ripwire_cli_output, run_ripwire_args, trimmed_stderr,
};
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    pub(super) async fn execute_outline(
        ctx: &ToolContext,
        target_path: &Path,
        limit: usize,
    ) -> Result<ToolResult, ToolError> {
        let binary = require_ripwire_binary(ctx, "outline").await?;
        let args = vec![
            OsString::from(target_path.as_os_str()),
            OsString::from("--pack-signatures"),
        ];
        let cancel = ctx.cancel.clone().unwrap_or_default();
        let res = tokio::select! {
            () = cancel.cancelled() => return Err(ToolError::new("Tool execution cancelled")),
            out = run_ripwire_args(&binary, &args) => out,
        };
        let run = match res {
            Ok(out) => out,
            Err(RipwireFailure::Timeout { timeout }) => {
                return Err(timeout_error("outline", timeout));
            }
            Err(RipwireFailure::Spawn { message }) => {
                return Err(ripwire_failure_error("outline", Some(message), None));
            }
            Err(RipwireFailure::Exit { code, stderr }) => {
                return Err(ripwire_failure_error(
                    "outline",
                    Some(format!(
                        "ripwire --pack-signatures exited with status {}",
                        code.map_or_else(|| "signal".to_owned(), |c| c.to_string())
                    )),
                    trimmed_stderr(&stderr),
                ));
            }
        };

        let compacted = compact_ripwire_cli_output(&run.stdout);
        if compacted.trim().is_empty() {
            return Err(ripwire_failure_error(
                "outline",
                Some("ripwire --pack-signatures returned empty output".to_owned()),
                trimmed_stderr(&run.stderr),
            ));
        }

        let mut metadata = json!({
            "operation": "outline",
            "engine": "ripwire",
            "transport": "cli",
        });
        if let Some(err) = trimmed_stderr(&run.stderr) {
            metadata["ripwire_stderr"] = json!(err);
        }

        if let Some((out, total, truncated)) =
            format_pack_signatures_outline(ctx, target_path, &compacted, limit)
        {
            metadata["symbols"] = json!(total);
            metadata["truncated"] = json!(truncated);
            return Ok(ToolResult::text(out).with_metadata(metadata));
        }

        Ok(ToolResult::text(compacted).with_metadata(metadata))
    }
}

fn format_pack_signatures_outline(
    ctx: &ToolContext,
    target_path: &Path,
    xml: &str,
    limit: usize,
) -> Option<(String, usize, bool)> {
    let sigs_start = xml.find("<sigs>")?;
    let sigs_end = xml[sigs_start..].find("</sigs>")?;
    let body = &xml[sigs_start + "<sigs>".len()..sigs_start + sigs_end];

    let mut rows: Vec<(String, String, String)> = Vec::new();
    let mut rest = body;
    while let Some(f_pos) = rest.find("<f ") {
        rest = &rest[f_pos..];
        let f_open_end = rest.find('>')?;
        let f_tag = &rest[..=f_open_end];
        let raw_file = extract_xml_attr(f_tag, "p").unwrap_or("");
        let display_file = if Path::new(raw_file).is_absolute() {
            relative_to(&ctx.directory, Path::new(raw_file))
        } else if target_path.is_dir() {
            relative_to(&ctx.directory, &target_path.join(raw_file))
        } else {
            relative_to(&ctx.directory, target_path)
        };
        let after_f = &rest[f_open_end + 1..];
        let f_close = after_f.find("</f>")?;
        let f_inner = &after_f[..f_close];
        rest = &after_f[f_close + "</f>".len()..];

        let mut d_rest = f_inner;
        while let Some(d_pos) = d_rest.find("<d ") {
            d_rest = &d_rest[d_pos..];
            let Some(d_open_end) = d_rest.find('>') else {
                break;
            };
            let d_tag = &d_rest[..=d_open_end];
            let line = extract_xml_attr(d_tag, "l").unwrap_or("1").to_owned();
            let after_d = &d_rest[d_open_end + 1..];
            let Some(d_close) = after_d.find("</d>") else {
                break;
            };
            let sig = xml_unescape(after_d[..d_close].trim());
            rows.push((display_file.clone(), line, sig));
            d_rest = &after_d[d_close + "</d>".len()..];
        }
    }

    let total = rows.len();
    let target_label = relative_to(&ctx.directory, target_path);
    let mut out = format!("Outline for {target_label} ({total} symbols):\n");
    for (file, line, sig) in rows.iter().take(limit) {
        if target_path.is_file() {
            let _ = writeln!(out, "  L{line:<4} {sig}");
        } else {
            let _ = writeln!(out, "  {file}:{line:<4} {sig}");
        }
    }
    let truncated = total > limit;
    if truncated {
        let _ = writeln!(out, "  [showing {limit} of {total} symbols; truncated]");
    }
    Some((out, total, truncated))
}

fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pack_signatures_xml_with_limit_and_unescape() {
        let dir = Path::new("/repo");
        let ctx = ToolContext {
            session_id: "ses_test".to_owned(),
            directory: dir.to_path_buf(),
            cwd: dir.to_path_buf(),
            cancel: None,
            whole_read: false,
        };
        let xml = r#"<ctx><r/><sigs><f p="/repo/src/lib.rs"><d l="1" n="alpha">pub fn alpha(&amp;self)</d><d l="5" n="beta">pub fn beta() -&gt; i32</d><d l="9" n="gamma">fn gamma()</d></f></sigs></ctx>"#;
        let (out, total, truncated) =
            format_pack_signatures_outline(&ctx, Path::new("/repo/src/lib.rs"), xml, 2)
                .expect("parsed outline");
        assert_eq!(total, 3);
        assert!(truncated);
        assert!(out.contains("pub fn alpha(&self)"), "{out}");
        assert!(out.contains("pub fn beta() -> i32"), "{out}");
        assert!(!out.contains("gamma"), "{out}");
        assert!(out.contains("showing 2 of 3 symbols"), "{out}");
    }
}
