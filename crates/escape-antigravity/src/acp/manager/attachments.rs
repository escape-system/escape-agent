//! Attachment validation and conversion into ACP [`ContentBlock`] entries.

use super::super::error::{AcpError, Result};
use super::super::protocol::{AgentCapabilities, ContentBlock, EmbeddedResource};
use super::types::PromptAttachment;

const MAX_PROMPT_IMAGE_BYTES: usize = 8 * 1024 * 1024;
/// Keeps total base64-encoded prompt media safely inside `MAX_FRAME_BYTES` (16 MiB).
const MAX_PROMPT_TOTAL_BYTES: usize = 11 * 1024 * 1024;
const MAX_PROMPT_TEXT_FILE_BYTES: usize = 1024 * 1024;
const MAX_PROMPT_AUDIO_BYTES: usize = 10 * 1024 * 1024;
const MAX_PROMPT_JSON_OVERHEAD_MARGIN: usize = 128 * 1024;

/// Converts text + multimodal attachments into ACP [`ContentBlock`] entries,
/// normalizing and validating payloads via [`escape_llm::normalize_base64_media`],
/// rejecting SVGs, and enforcing image (8 MiB), text-resource (1 MiB),
/// audio (10 MiB), total binary (11 MiB), and JSON-RPC frame caps.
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
    let estimated_frame_bytes = serde_json::to_vec(&blocks).map_or(usize::MAX, |buf| buf.len());
    let max_frame_payload =
        super::super::protocol::MAX_FRAME_BYTES.saturating_sub(MAX_PROMPT_JSON_OVERHEAD_MARGIN);
    if estimated_frame_bytes > max_frame_payload {
        return Err(AcpError::InvalidParams(format!(
            "prompt payload ({estimated_frame_bytes} bytes) exceeds ACP frame budget ({max_frame_payload} bytes)"
        )));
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

fn decoded_base64_len(clean_standard_b64: &str) -> usize {
    let len = clean_standard_b64.len();
    if len == 0 {
        return 0;
    }
    let padding = clean_standard_b64
        .bytes()
        .rev()
        .take(2)
        .filter(|&b| b == b'=')
        .count();
    ((len / 4) * 3).saturating_sub(padding)
}

fn convert_binary_attachment(
    caps: &AgentCapabilities,
    att: &PromptAttachment,
    declared: Option<&str>,
    b64: &str,
    total_bytes: &mut usize,
) -> Result<Option<ContentBlock>> {
    let cleaned_declared = escape_llm::clean_mime(declared.unwrap_or(""));
    if escape_llm::is_svg_mime(&cleaned_declared, att.file_name.as_deref()) {
        return Err(AcpError::InvalidParams(
            "SVG attachments must not be sent as raster image blocks".to_owned(),
        ));
    }
    // Reject oversized base64 strings before allocating decoded bytes in RAM,
    // allowing modest slack for line-wrapped base64 and `data:` prefixes.
    let max_b64_len = (MAX_PROMPT_AUDIO_BYTES / 3 + 1) * 4 + 4;
    let max_raw_len = max_b64_len + (max_b64_len / 16) + 256;
    if b64.len() > max_raw_len {
        return Err(AcpError::InvalidParams(format!(
            "attachment exceeds maximum binary limit ({MAX_PROMPT_AUDIO_BYTES} bytes)"
        )));
    }
    let declared_for_norm = if cleaned_declared.is_empty() {
        "application/octet-stream"
    } else {
        cleaned_declared.as_str()
    };
    let (normalized_mime, clean_b64) =
        escape_llm::normalize_base64_media(declared_for_norm, b64, att.file_name.as_deref())
            .map_err(|e| AcpError::InvalidParams(format!("invalid attachment: {e}")))?;
    let byte_len = decoded_base64_len(&clean_b64);
    if normalized_mime.starts_with("image/") && caps.prompt_capabilities.image {
        if byte_len > MAX_PROMPT_IMAGE_BYTES {
            return Err(AcpError::InvalidParams(format!(
                "image attachment exceeds {MAX_PROMPT_IMAGE_BYTES} byte limit"
            )));
        }
        if total_bytes.saturating_add(byte_len) > MAX_PROMPT_TOTAL_BYTES {
            return Err(AcpError::InvalidParams(format!(
                "prompt attachments exceed {MAX_PROMPT_TOTAL_BYTES} byte total limit"
            )));
        }
        *total_bytes += byte_len;
        return Ok(Some(ContentBlock::Image {
            mime_type: normalized_mime,
            data: clean_b64,
            uri: att.path.as_deref().map(path_to_file_uri),
        }));
    }
    if normalized_mime.starts_with("audio/") && caps.prompt_capabilities.audio {
        if byte_len > MAX_PROMPT_AUDIO_BYTES {
            return Err(AcpError::InvalidParams(format!(
                "audio attachment exceeds {MAX_PROMPT_AUDIO_BYTES} byte limit"
            )));
        }
        if total_bytes.saturating_add(byte_len) > MAX_PROMPT_TOTAL_BYTES {
            return Err(AcpError::InvalidParams(format!(
                "prompt attachments exceed {MAX_PROMPT_TOTAL_BYTES} byte total limit"
            )));
        }
        *total_bytes += byte_len;
        return Ok(Some(ContentBlock::Audio {
            mime_type: normalized_mime,
            data: clean_b64,
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};

    #[test]
    fn prepare_prompt_blocks_sniffs_image_bytes_and_rejects_svg() {
        let mut caps = AgentCapabilities::default();
        caps.prompt_capabilities.image = true;
        let jpeg_b64 = STANDARD.encode([0xFF, 0xD8, 0xFF, 0xE0]);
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

        let svg_b64 = STANDARD.encode(b"<svg xmlns=\"x\"/>");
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

    #[test]
    fn prepare_prompt_blocks_normalizes_whitespace_url_safe_and_data_url_images() {
        let mut caps = AgentCapabilities::default();
        caps.prompt_capabilities.image = true;
        let png_bytes = b"\x89PNG\r\n\x1a\nhello\xfb\xff";
        let expected_b64 = STANDARD.encode(png_bytes);
        let url_safe_no_pad = URL_SAFE_NO_PAD.encode(png_bytes);
        let wrapped = format!(
            "DATA:image/jpeg;base64, data:image/png;BASE64,  {}\r\n\t{}  ",
            &url_safe_no_pad[..6],
            &url_safe_no_pad[6..]
        );

        let blocks = prepare_prompt_blocks(
            &caps,
            "check",
            &[PromptAttachment {
                mime_type: Some("APPLICATION/OCTET-STREAM; charset=binary".to_owned()),
                file_name: Some("shot.bin".to_owned()),
                path: None,
                base64_data: Some(wrapped),
                text_utf8: None,
            }],
        )
        .expect("normalized image block");
        assert_eq!(blocks.len(), 2);
        match &blocks[1] {
            ContentBlock::Image {
                mime_type, data, ..
            } => {
                assert_eq!(mime_type, "image/png");
                assert_eq!(data, &expected_b64);
            }
            other => panic!("expected image block, got {other:?}"),
        }
    }

    #[test]
    fn prepare_prompt_blocks_rejects_empty_invalid_non_base64_and_disguised_svg() {
        let mut caps = AgentCapabilities::default();
        caps.prompt_capabilities.image = true;
        let png_b64 = STANDARD.encode(b"\x89PNG\r\n\x1a\nvalid");
        let svg_b64 = STANDARD.encode(b"  <svg xmlns=\"http://www.w3.org/2000/svg\"/>");
        let nested_svg = format!("DATA:image/png;base64,data:image/svg+xml;base64,{png_b64}");
        let cases = [
            (Some("image/png"), Some("a.png"), ""),
            (Some("image/png"), Some("a.png"), "   \r\n\t "),
            (Some("image/png"), Some("a.png"), "data:image/png;base64,  "),
            (Some("image/png"), Some("a.png"), "data:image/png,raw-bytes"),
            (Some("image/png"), Some("a.png"), "not!valid@base64"),
            (Some("image/png"), Some("a.png"), svg_b64.as_str()),
            (Some("image/png"), Some("icon.svg"), png_b64.as_str()),
            (Some("image/png"), Some("a.png"), nested_svg.as_str()),
        ];

        for (mime, file_name, payload) in cases {
            let res = prepare_prompt_blocks(
                &caps,
                "bad",
                &[PromptAttachment {
                    mime_type: mime.map(str::to_owned),
                    file_name: file_name.map(str::to_owned),
                    path: None,
                    base64_data: Some(payload.to_owned()),
                    text_utf8: None,
                }],
            );
            assert!(res.is_err(), "expected error for payload {payload:?}");
        }
    }

    #[test]
    fn prepare_prompt_blocks_handles_case_insensitive_audio_mime_and_params() {
        let mut caps = AgentCapabilities::default();
        caps.prompt_capabilities.audio = true;
        let raw_audio = b"ID3\x03\x00\x00\xfb\xffaudio";
        let expected_b64 = STANDARD.encode(raw_audio);
        let url_safe = URL_SAFE_NO_PAD.encode(raw_audio);
        let wrapped = format!("  {}\n\t{} ", &url_safe[..5], &url_safe[5..]);

        let blocks = prepare_prompt_blocks(
            &caps,
            "listen",
            &[
                PromptAttachment {
                    mime_type: Some("AUDIO/MPEG; codecs=mp3".to_owned()),
                    file_name: Some("clip.mp3".to_owned()),
                    path: None,
                    base64_data: Some(wrapped.clone()),
                    text_utf8: None,
                },
                PromptAttachment {
                    mime_type: None,
                    file_name: None,
                    path: None,
                    base64_data: Some(format!("DATA:AUDIO/WAV;BASE64, {wrapped}")),
                    text_utf8: None,
                },
            ],
        )
        .expect("audio blocks");
        assert_eq!(blocks.len(), 3);
        match &blocks[1] {
            ContentBlock::Audio { mime_type, data } => {
                assert_eq!(mime_type, "audio/mpeg");
                assert_eq!(data, &expected_b64);
            }
            other => panic!("expected audio block, got {other:?}"),
        }
        match &blocks[2] {
            ContentBlock::Audio { mime_type, data } => {
                assert_eq!(mime_type, "audio/wav");
                assert_eq!(data, &expected_b64);
            }
            other => panic!("expected audio block, got {other:?}"),
        }
    }

    #[test]
    fn prepare_prompt_blocks_rejects_total_payload_above_frame_budget() {
        let mut caps = AgentCapabilities::default();
        caps.prompt_capabilities.image = true;
        // Two 6 MiB PNGs are each <= 8 MiB single limit, but 12 MiB > 11 MiB total.
        let mut raw = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
        raw.resize(6 * 1024 * 1024, 0x41);
        let b64 = STANDARD.encode(&raw);
        let err = prepare_prompt_blocks(
            &caps,
            "compare",
            &[
                PromptAttachment {
                    mime_type: Some("image/png".to_owned()),
                    file_name: Some("a.png".to_owned()),
                    path: None,
                    base64_data: Some(b64.clone()),
                    text_utf8: None,
                },
                PromptAttachment {
                    mime_type: Some("image/png".to_owned()),
                    file_name: Some("b.png".to_owned()),
                    path: None,
                    base64_data: Some(b64),
                    text_utf8: None,
                },
            ],
        )
        .unwrap_err();
        assert!(err.to_string().contains("byte total limit"), "{err}");
    }
}
