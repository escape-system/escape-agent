//! Media MIME normalization and magic-byte image sniffing.
//!
//! Browsers and filesystems occasionally label images using filename extensions
//! or generic types (`application/octet-stream`, `video/mp2t` for `.ts` source
//! files) or disagree with the encoded header (`.png` holding JPEG bytes).
//! LLM providers such as Anthropic Messages reject requests when the declared
//! `media_type` disagrees with the decoded image signature or when an SVG is
//! submitted as a raster image block.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};

/// Maximum decoded header bytes required to sniff supported image formats.
const SNIFF_PREFIX_BYTES: usize = 16;

/// Generic or misleading OS/browser MIME types that should fall back to extension
/// or content inspection.
const GENERIC_MIME_TYPES: &[&str] = &[
    "application/octet-stream",
    "binary/octet-stream",
    "application/unknown",
    // macOS/Windows sometimes map `.ts` (TypeScript) to MPEG transport stream.
    "video/mp2t",
    "video/vnd.dlna.mpeg-tts",
];

/// Strip MIME parameters (e.g. `image/png; charset=utf-8` -> `image/png`) and
/// lowercase ASCII.
#[must_use]
pub fn clean_mime(mime: &str) -> String {
    mime.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// True when the MIME type or filename extension identifies SVG.
#[must_use]
pub fn is_svg_mime(mime: &str, filename: Option<&str>) -> bool {
    let cleaned = clean_mime(mime);
    if cleaned == "image/svg+xml" || cleaned.contains("svg") {
        return true;
    }
    if let Some(name) = filename
        && std::path::Path::new(name.trim())
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("svg") || ext.eq_ignore_ascii_case("svgz"))
    {
        return true;
    }
    false
}

/// True when `mime` is one of the generic/ambiguous OS placeholders.
#[must_use]
pub fn is_generic_mime(mime: &str) -> bool {
    let cleaned = clean_mime(mime);
    cleaned.is_empty() || GENERIC_MIME_TYPES.contains(&cleaned.as_str())
}

/// True when `mime` is one of the universally accepted raster image MIME types
/// (`image/png`, `image/jpeg`, `image/gif`, `image/webp`).
#[must_use]
pub fn is_supported_raster_image_mime(mime: &str) -> bool {
    matches!(
        clean_mime(mime).as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

/// Sniffs `image/png`, `image/jpeg`, `image/gif`, or `image/webp` from raw header bytes.
#[must_use]
pub fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// Decodes only the leading prefix of a base64 string (or `data:` URL) and sniffs
/// the image signature without allocating or decoding the full payload.
#[must_use]
pub fn sniff_image_mime_from_base64(encoded: &str) -> Option<&'static str> {
    let raw = match encoded.split_once(',') {
        Some((prefix, rest)) if prefix.starts_with("data:") => rest,
        _ => encoded,
    };
    let mut compact = String::with_capacity(24);
    for ch in raw.chars() {
        if !ch.is_ascii_whitespace() {
            compact.push(ch);
            if compact.len() >= 24 {
                break;
            }
        }
    }
    if compact.len() < 4 {
        return None;
    }
    // Truncate to a valid 4-byte quantum when >= 16 bytes so padding stays clean.
    let usable_len = compact.len() - (compact.len() % 4);
    let slice = if usable_len >= 4 {
        &compact[..usable_len]
    } else {
        compact.as_str()
    };
    let decoded = STANDARD
        .decode(slice)
        .or_else(|_| STANDARD_NO_PAD.decode(slice))
        .or_else(|_| URL_SAFE.decode(slice))
        .or_else(|_| URL_SAFE_NO_PAD.decode(slice))
        .ok()?;
    let prefix_len = decoded.len().min(SNIFF_PREFIX_BYTES);
    sniff_image_mime(&decoded[..prefix_len])
}

fn decode_base64_slice(slice: &str) -> Option<Vec<u8>> {
    if slice.len() < 4 {
        return None;
    }
    let usable = slice.len() - (slice.len() % 4);
    let aligned = if usable >= 4 { &slice[..usable] } else { slice };
    STANDARD
        .decode(aligned)
        .or_else(|_| STANDARD_NO_PAD.decode(aligned))
        .or_else(|_| URL_SAFE.decode(aligned))
        .or_else(|_| URL_SAFE_NO_PAD.decode(aligned))
        .ok()
}

fn looks_like_svg_or_html_payload(bytes: &[u8]) -> bool {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let trimmed = stripped
        .iter()
        .position(|b| !b.is_ascii_whitespace() && *b != 0)
        .map_or(&[][..], |idx| &stripped[idx..]);
    let prefix: String = trimmed
        .iter()
        .take(512)
        .map(|b| b.to_ascii_lowercase() as char)
        .collect();
    if prefix.starts_with("<svg")
        || prefix.starts_with("<?xml")
        || prefix.starts_with("<!doctype svg")
        || prefix.starts_with("<!doctype html")
        || prefix.starts_with("<html")
        || prefix.starts_with("<script")
    {
        return true;
    }
    let window: String = bytes
        .iter()
        .map(|b| b.to_ascii_lowercase() as char)
        .collect();
    window.contains("<svg ")
        || window.contains("<svg>")
        || window.contains("</svg>")
        || window.contains("<!doctype svg")
        || window.contains("http://www.w3.org/2000/svg")
}

/// Detect base64 payloads carrying inline SVG / XML / HTML or raster-header + `<svg>` polyglots
/// using bounded head and tail inspection windows.
#[must_use]
pub fn looks_like_svg_base64(encoded: &str) -> bool {
    let raw = match encoded.split_once(',') {
        Some((prefix, rest))
            if prefix
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("data:") =>
        {
            if prefix.to_ascii_lowercase().contains("svg") {
                return true;
            }
            rest
        }
        _ => encoded,
    };

    let head: String = raw
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace())
        .take(2048)
        .collect();
    if let Some(decoded) = decode_base64_slice(&head)
        && looks_like_svg_or_html_payload(&decoded)
    {
        return true;
    }

    if raw.len() > 2048 {
        let mut tail_rev: Vec<char> = raw
            .chars()
            .rev()
            .filter(|ch| !ch.is_ascii_whitespace())
            .take(2048)
            .collect();
        tail_rev.reverse();
        let tail: String = tail_rev.into_iter().collect();
        for offset in 0..4 {
            if offset >= tail.len() {
                break;
            }
            if let Some(decoded) = decode_base64_slice(&tail[offset..])
                && looks_like_svg_or_html_payload(&decoded)
            {
                return true;
            }
        }
    }
    false
}

/// Resolve the effective image MIME type from a declared MIME and base64 bytes.
///
/// - Rejects SVG (`None`), including `.svg` filenames paired with raster MIMEs,
///   base64 `<svg>` payloads, and raster-header + `<svg>` polyglots.
/// - Prefers magic bytes when `png`/`jpeg`/`gif`/`webp` is detected, fixing
///   extension/content mismatches that cause Anthropic/Gemini HTTP 400 errors.
/// - Falls back to the cleaned declared `image/*` type if non-SVG bytes do not
///   match a known raster header (preserving minimal synthetic payloads).
#[must_use]
pub fn resolve_image_mime(
    declared: &str,
    base64_data: &str,
    filename: Option<&str>,
) -> Option<String> {
    if is_svg_mime(declared, filename) || looks_like_svg_base64(base64_data) {
        return None;
    }
    let cleaned = clean_mime(declared);
    if !cleaned.starts_with("image/") && !is_generic_mime(declared) {
        return None;
    }
    if let Some(sniffed) = sniff_image_mime_from_base64(base64_data) {
        return Some(sniffed.to_owned());
    }
    if cleaned.starts_with("image/") {
        return Some(cleaned);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_supported_image_signatures() {
        let png = STANDARD.encode(b"\x89PNG\r\n\x1a\nrest-of-image");
        let jpg = STANDARD.encode(b"\xff\xd8\xff\xe0\x00\x10JFIF");
        let gif = STANDARD.encode(b"GIF89a\x01\x00");
        let webp = STANDARD.encode(b"RIFF\x24\x00\x00\x00WEBPVP8 ");

        assert_eq!(sniff_image_mime_from_base64(&png), Some("image/png"));
        assert_eq!(sniff_image_mime_from_base64(&jpg), Some("image/jpeg"));
        assert_eq!(sniff_image_mime_from_base64(&gif), Some("image/gif"));
        assert_eq!(sniff_image_mime_from_base64(&webp), Some("image/webp"));
    }

    #[test]
    fn resolves_mismatched_image_mime_from_magic_bytes_and_rejects_svg() {
        let jpg = STANDARD.encode(b"\xff\xd8\xff\xe0\x00\x10JFIF");
        assert_eq!(
            resolve_image_mime("image/png", &jpg, Some("photo.png")).as_deref(),
            Some("image/jpeg")
        );
        assert_eq!(
            resolve_image_mime(
                "image/svg+xml",
                &STANDARD.encode(b"<svg/>"),
                Some("icon.svg")
            ),
            None
        );
        assert_eq!(
            resolve_image_mime(
                "application/octet-stream",
                &STANDARD.encode(b"<svg/>"),
                Some("icon.svg")
            ),
            None
        );
        // Declared raster MIME with `.svg` extension, `<svg>` body, or raster+SVG polyglot must all be rejected.
        assert_eq!(
            resolve_image_mime("image/png", &jpg, Some("disguised.svg")),
            None
        );
        assert_eq!(
            resolve_image_mime(
                "image/png",
                &STANDARD.encode(
                    b"  <?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"/>"
                ),
                Some("photo.png")
            ),
            None
        );
        let mut polyglot = b"GIF89a\x01\x00\x01\x00\x00\xff\x00".to_vec();
        polyglot.resize(4096, b' ');
        polyglot.extend_from_slice(b"<svg onload=\"alert(1)\"></svg>");
        assert_eq!(
            resolve_image_mime("image/gif", &STANDARD.encode(&polyglot), Some("poly.gif")),
            None
        );
    }
}
