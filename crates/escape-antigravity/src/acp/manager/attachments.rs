//! Attachment validation and conversion into ACP [`ContentBlock`] entries.

use base64::Engine as _;

use super::super::error::{AcpError, Result};
use super::super::protocol::{AgentCapabilities, ContentBlock, EmbeddedResource};
use super::types::PromptAttachment;

const MAX_PROMPT_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const MAX_PROMPT_TOTAL_BYTES: usize = 50 * 1024 * 1024;
const MAX_PROMPT_TEXT_FILE_BYTES: usize = 1024 * 1024;
const MAX_PROMPT_AUDIO_BYTES: usize = 20 * 1024 * 1024;

/// Converts text + multimodal attachments into ACP [`ContentBlock`] entries,
/// validating image magic bytes via [`escape_llm::resolve_image_mime`], rejecting SVGs,
/// and enforcing image (10 MiB), text-resource (1 MiB), audio (20 MiB), and total (50 MiB) caps.
pub fn prepare_prompt_blocks(
    caps: &AgentCapabilities,
    text: &str,
    attachments: &[PromptAttachment],
) -> Result<Vec<ContentBlock>> {
    let mut blocks = Vec::with_capacity(attachments.len() + 1);
    if !text.is_empty() || attachments.is_empty() {
        blocks.push(ContentBlock::text(text));
    }
    let mut total_bytes: usize = 0;

    for att in attachments {
        let block = convert_single_attachment(caps, att, &mut total_bytes)?;
        blocks.push(block);
    }
    Ok(blocks)
}

fn path_to_file_uri(raw: &str) -> String {
    if let Ok(u) = url::Url::from_file_path(std::path::Path::new(raw)) {
        return u.into();
    }
    let mut encoded = String::from("file://");
    for byte in raw.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                encoded.push(char::from(*byte));
            }
            other => {
                use std::fmt::Write as _;
                let _ = write!(encoded, "%{other:02X}");
            }
        }
    }
    encoded
}

fn convert_single_attachment(
    caps: &AgentCapabilities,
    att: &PromptAttachment,
    total_bytes: &mut usize,
) -> Result<ContentBlock> {
    let declared = att.mime_type.as_deref();
    if let Some(b64) = att.base64_data.as_deref()
        && let Some(block) = convert_binary_attachment(caps, att, declared, b64, total_bytes)?
    {
        return Ok(block);
    }

    if let Some(text) = att.text_utf8.as_deref()
        && caps.prompt_capabilities.embedded_context
    {
        if text.len() > MAX_PROMPT_TEXT_FILE_BYTES {
            return Err(AcpError::InvalidParams(format!(
                "text attachment exceeds {MAX_PROMPT_TEXT_FILE_BYTES} byte limit"
            )));
        }
        if total_bytes.saturating_add(text.len()) > MAX_PROMPT_TOTAL_BYTES {
            return Err(AcpError::InvalidParams(format!(
                "prompt attachments exceed {MAX_PROMPT_TOTAL_BYTES} byte total limit"
            )));
        }
        *total_bytes += text.len();
        let uri = att
            .path
            .as_deref()
            .map_or_else(|| "attachment://inline.txt".to_owned(), path_to_file_uri);
        return Ok(ContentBlock::Resource {
            resource: EmbeddedResource {
                uri,
                mime_type: declared.map(str::to_owned),
                text: Some(text.to_owned()),
                blob: None,
            },
        });
    }

    if declared.is_some_and(|m| m.eq_ignore_ascii_case("application/pdf"))
        && let Some(path) = att.path.as_deref()
    {
        return Ok(ContentBlock::ResourceLink {
            uri: path_to_file_uri(path),
            name: att
                .file_name
                .clone()
                .unwrap_or_else(|| "document.pdf".to_owned()),
            mime_type: Some("application/pdf".to_owned()),
            title: None,
            description: None,
            size: None,
        });
    }

    let desc = att
        .path
        .as_deref()
        .or(att.file_name.as_deref())
        .unwrap_or("attachment");
    Ok(ContentBlock::text(format!("[Attached file: {desc}]")))
}

fn convert_binary_attachment(
    caps: &AgentCapabilities,
    att: &PromptAttachment,
    declared: Option<&str>,
    b64: &str,
    total_bytes: &mut usize,
) -> Result<Option<ContentBlock>> {
    if escape_llm::is_svg_mime(declared.unwrap_or(""), att.file_name.as_deref()) {
        return Err(AcpError::InvalidParams(
            "SVG attachments must not be sent as raster image blocks".to_owned(),
        ));
    }
    // Reject oversized base64 strings before allocating decoded bytes in RAM.
    let max_b64_len = (MAX_PROMPT_AUDIO_BYTES / 3 + 1) * 4 + 4;
    if b64.len() > max_b64_len {
        return Err(AcpError::InvalidParams(format!(
            "attachment exceeds maximum binary limit ({MAX_PROMPT_AUDIO_BYTES} bytes)"
        )));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| AcpError::InvalidParams(format!("invalid base64 attachment: {e}")))?;
    if let Some(resolved_image) = escape_llm::resolve_image_mime(
        declared.unwrap_or("application/octet-stream"),
        b64,
        att.file_name.as_deref(),
    ) && caps.prompt_capabilities.image
    {
        if bytes.len() > MAX_PROMPT_IMAGE_BYTES {
            return Err(AcpError::InvalidParams(format!(
                "image attachment exceeds {MAX_PROMPT_IMAGE_BYTES} byte limit"
            )));
        }
        if total_bytes.saturating_add(bytes.len()) > MAX_PROMPT_TOTAL_BYTES {
            return Err(AcpError::InvalidParams(format!(
                "prompt attachments exceed {MAX_PROMPT_TOTAL_BYTES} byte total limit"
            )));
        }
        *total_bytes += bytes.len();
        return Ok(Some(ContentBlock::Image {
            mime_type: resolved_image,
            data: b64.to_owned(),
            uri: att.path.as_deref().map(path_to_file_uri),
        }));
    }
    if declared.is_some_and(|m| m.starts_with("audio/")) && caps.prompt_capabilities.audio {
        if bytes.len() > MAX_PROMPT_AUDIO_BYTES {
            return Err(AcpError::InvalidParams(format!(
                "audio attachment exceeds {MAX_PROMPT_AUDIO_BYTES} byte limit"
            )));
        }
        if total_bytes.saturating_add(bytes.len()) > MAX_PROMPT_TOTAL_BYTES {
            return Err(AcpError::InvalidParams(format!(
                "prompt attachments exceed {MAX_PROMPT_TOTAL_BYTES} byte total limit"
            )));
        }
        *total_bytes += bytes.len();
        return Ok(Some(ContentBlock::Audio {
            mime_type: declared.unwrap_or("audio/mpeg").to_owned(),
            data: b64.to_owned(),
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_prompt_blocks_sniffs_image_bytes_and_rejects_svg() {
        let mut caps = AgentCapabilities::default();
        caps.prompt_capabilities.image = true;
        let jpeg_b64 = base64::engine::general_purpose::STANDARD.encode([0xFF, 0xD8, 0xFF, 0xE0]);
        let blocks = prepare_prompt_blocks(
            &caps,
            "inspect this",
            &[PromptAttachment {
                mime_type: Some("image/png".to_owned()),
                file_name: Some("photo.png".to_owned()),
                path: None,
                base64_data: Some(jpeg_b64),
                text_utf8: None,
            }],
        )
        .expect("blocks");
        assert_eq!(blocks.len(), 2);
        match &blocks[1] {
            ContentBlock::Image { mime_type, .. } => assert_eq!(mime_type, "image/jpeg"),
            other => panic!("expected image block, got {other:?}"),
        }

        let svg_b64 = base64::engine::general_purpose::STANDARD.encode(b"<svg xmlns=\"x\"/>");
        let svg_res = prepare_prompt_blocks(
            &caps,
            "bad",
            &[PromptAttachment {
                mime_type: Some("image/svg+xml".to_owned()),
                file_name: Some("icon.svg".to_owned()),
                path: None,
                base64_data: Some(svg_b64),
                text_utf8: None,
            }],
        );
        assert!(svg_res.is_err());
    }
}
