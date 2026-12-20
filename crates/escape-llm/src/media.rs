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

/// Error returned when a `data:` URL lacks the required `;base64,` marker.
const INVALID_DATA_URL_ERR: &str = "invalid data URL: expected ;base64,";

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

/// Strip one or more leading `data:...;base64,` prefixes case-insensitively.
///
/// Returns `(stripped_payload, last_non_empty_mime, saw_svg_mime)`. Fails when a
/// `data:` prefix is malformed (missing `,` or missing `;base64`).
fn strip_data_url_prefixes(raw: &str) -> Result<(&str, Option<String>, bool), String> {
    let mut current = raw.trim();
    let mut url_mime = None;
    let mut saw_svg = false;
    loop {
        if current.len() >= 5 && current[..5].eq_ignore_ascii_case("data:") {
            let Some((prefix, rest)) = current.split_once(',') else {
                return Err(INVALID_DATA_URL_ERR.to_owned());
            };
            let meta = prefix[5..].trim();
            if meta.len() < 7 || !meta[meta.len() - 7..].eq_ignore_ascii_case(";base64") {
                return Err(INVALID_DATA_URL_ERR.to_owned());
            }
            let candidate_mime = clean_mime(&meta[..meta.len() - 7]);
            if is_svg_mime(&candidate_mime, None) {
                saw_svg = true;
            }
            if !candidate_mime.is_empty() {
                url_mime = Some(candidate_mime);
            }
            current = rest.trim();
        } else {
            break;
        }
    }
    Ok((current, url_mime, saw_svg))
}

fn compact_base64(raw: &str) -> String {
    raw.chars().filter(|ch| !ch.is_ascii_whitespace()).collect()
}

fn decode_base64_full(compact: &str) -> Result<Vec<u8>, String> {
    STANDARD
        .decode(compact)
        .or_else(|_| STANDARD_NO_PAD.decode(compact))
        .or_else(|_| URL_SAFE.decode(compact))
        .or_else(|_| URL_SAFE_NO_PAD.decode(compact))
        .map_err(|err| format!("invalid base64 media payload: {err}"))
}

fn sniff_media_mime(bytes: &[u8]) -> Option<&'static str> {
    if let Some(img) = sniff_image_mime(bytes) {
        return Some(img);
    }
    if bytes.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    None
}

fn mime_from_extension(filename: Option<&str>) -> Option<&'static str> {
    let ext = std::path::Path::new(filename?.trim())
        .extension()?
        .to_str()?
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "pdf" => Some("application/pdf"),
        "txt" => Some("text/plain"),
        "md" | "markdown" => Some("text/markdown"),
        "json" => Some("application/json"),
        "csv" => Some("text/csv"),
        _ => None,
    }
}

/// Normalize a raw base64 media payload (or single/nested `data:...;base64,` URL)
/// into `(canonical_mime, clean_standard_base64)`.
///
/// - Trims surrounding whitespace and repeatedly strips `data:...;base64,`
///   prefixes case-insensitively, rejecting malformed `data:` URLs.
/// - Removes all ASCII whitespace (`\r`, `\n`, `' '`, `\t`) from the payload.
/// - Rejects empty payloads and invalid base64 (re-encoding URL-safe or unpadded
///   base64 into canonical padded standard base64).
/// - Inspects the **full** decoded bytes for SVG/HTML/XML payloads (including
///   raster-header + `<svg>` polyglots hidden anywhere in the payload) when a
///   raster image is expected or SVG MIME/filename is declared.
/// - Sniffs magic bytes (`png`/`jpeg`/`gif`/`webp`/`pdf`) to determine the
///   authoritative MIME, falling back to cleaned declared MIME, `data:` URL MIME,
///   or filename extension only for valid non-empty base64 bytes.
pub fn normalize_base64_media(
    declared_mime: &str,
    raw_data: &str,
    filename: Option<&str>,
) -> Result<(String, String), String> {
    let (stripped, url_mime, saw_svg_in_url) = strip_data_url_prefixes(raw_data)?;
    if saw_svg_in_url || is_svg_mime(declared_mime, filename) {
        return Err("SVG media payloads are not supported as raster images".to_owned());
    }
    let compact = compact_base64(stripped);
    if compact.is_empty() {
        return Err("empty media payload".to_owned());
    }
    let decoded = decode_base64_full(&compact)?;
    if decoded.is_empty() {
        return Err("empty media payload".to_owned());
    }

    let cleaned_declared = clean_mime(declared_mime);
    let effective_declared = if !is_generic_mime(&cleaned_declared) {
        cleaned_declared.as_str()
    } else if let Some(ref mime) = url_mime {
        mime.as_str()
    } else {
        cleaned_declared.as_str()
    };

    if is_svg_mime(effective_declared, filename) {
        return Err("SVG media payloads are not supported as raster images".to_owned());
    }

    let sniffed = sniff_media_mime(&decoded);
    let expects_raster = effective_declared.starts_with("image/")
        || is_generic_mime(effective_declared)
        || sniffed.is_some_and(|mime| mime.starts_with("image/"));
    if expects_raster && looks_like_svg_or_html_payload(&decoded) {
        return Err("SVG/HTML/XML payload rejected as raster image".to_owned());
    }

    let canonical_mime = if let Some(mime) = sniffed {
        mime.to_owned()
    } else if !is_generic_mime(effective_declared) {
        effective_declared.to_owned()
    } else if let Some(ext_mime) = mime_from_extension(filename) {
        ext_mime.to_owned()
    } else if !cleaned_declared.is_empty() {
        cleaned_declared
    } else {
        "application/octet-stream".to_owned()
    };

    Ok((canonical_mime, STANDARD.encode(&decoded)))
}

/// Decodes only the leading prefix of a base64 string (or `data:` URL) and sniffs
/// the image signature without allocating or decoding the full payload.
#[must_use]
pub fn sniff_image_mime_from_base64(encoded: &str) -> Option<&'static str> {
    let (raw, _, _) = strip_data_url_prefixes(encoded).ok()?;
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

fn starts_with_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && haystack[..needle.len()].eq_ignore_ascii_case(needle)
}

fn contains_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn contains_svg_open_tag(haystack: &[u8]) -> bool {
    if haystack.len() < 5 {
        return false;
    }
    haystack.windows(5).any(|window| {
        window[..4].eq_ignore_ascii_case(b"<svg")
            && (window[4].is_ascii_whitespace() || matches!(window[4], b'>' | b'/'))
    })
}

fn looks_like_svg_or_html_payload(bytes: &[u8]) -> bool {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let trimmed = stripped
        .iter()
        .position(|b| !b.is_ascii_whitespace() && *b != 0)
        .map_or(&[][..], |idx| &stripped[idx..]);
    if starts_with_ignore_ascii_case(trimmed, b"<svg")
        || starts_with_ignore_ascii_case(trimmed, b"<?xml")
        || starts_with_ignore_ascii_case(trimmed, b"<!doctype svg")
        || starts_with_ignore_ascii_case(trimmed, b"<!doctype html")
        || starts_with_ignore_ascii_case(trimmed, b"<html")
        || starts_with_ignore_ascii_case(trimmed, b"<script")
    {
        return true;
    }
    contains_svg_open_tag(bytes)
        || contains_ignore_ascii_case(bytes, b"</svg>")
        || contains_ignore_ascii_case(bytes, b"<!doctype svg")
        || contains_ignore_ascii_case(bytes, b"http://www.w3.org/2000/svg")
}

/// Detect base64 payloads carrying inline SVG / XML / HTML or raster-header + `<svg>` polyglots
/// across the full decoded payload (falling back to bounded head/tail inspection only when full
/// decoding fails).
#[must_use]
pub fn looks_like_svg_base64(encoded: &str) -> bool {
    let raw = match strip_data_url_prefixes(encoded) {
        Ok((_, _, true)) => return true,
        Ok((rest, _, false)) => rest,
        Err(_) => {
            if encoded
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("data:")
                && encoded.to_ascii_lowercase().contains("svg")
            {
                return true;
            }
            return false;
        }
    };

    let compact = compact_base64(raw);
    if compact.is_empty() {
        return false;
    }
    if let Ok(decoded) = decode_base64_full(&compact) {
        return looks_like_svg_or_html_payload(&decoded);
    }

    let head = &compact[..compact.len().min(2048)];
    if let Some(decoded) = decode_base64_slice(head)
        && looks_like_svg_or_html_payload(&decoded)
    {
        return true;
    }

    if compact.len() > 2048 {
        let start = compact.len() - 2048;
        let tail = &compact[start..];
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
/// - Rejects empty/whitespace-only or invalid base64 payloads (`None`).
/// - Rejects SVG (`None`), including `.svg` filenames paired with raster MIMEs,
///   base64 `<svg>` payloads, and raster-header + `<svg>` polyglots anywhere in
///   the decoded payload.
/// - Prefers magic bytes when `png`/`jpeg`/`gif`/`webp` is detected, fixing
///   extension/content mismatches that cause Anthropic/Gemini HTTP 400 errors.
/// - Falls back to the cleaned declared `image/*` type if non-SVG valid bytes do
///   not match a known raster header (preserving minimal synthetic payloads).
#[must_use]
pub fn resolve_image_mime(
    declared: &str,
    base64_data: &str,
    filename: Option<&str>,
) -> Option<String> {
    let (canonical, _) = normalize_base64_media(declared, base64_data, filename).ok()?;
    canonical.starts_with("image/").then_some(canonical)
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

    #[test]
    fn normalize_base64_media_handles_valid_prefixes_whitespace_and_rejections() {
        let png_bytes = b"\x89PNG\r\n\x1a\nvalid-png-body";
        let png_b64 = STANDARD.encode(png_bytes);
        let url_safe_no_pad = URL_SAFE_NO_PAD.encode(png_bytes);

        // Valid PNG with newlines/spaces and URL-safe unpadded variant.
        let with_ws = format!("  \r\n{}\n\t{}  ", &png_b64[..8], &png_b64[8..]);
        assert_eq!(
            normalize_base64_media("image/png", &with_ws, None),
            Ok(("image/png".to_owned(), png_b64.clone()))
        );
        assert_eq!(
            normalize_base64_media("application/octet-stream", &url_safe_no_pad, None),
            Ok(("image/png".to_owned(), png_b64.clone()))
        );

        // Double-encoded and uppercase DATA: prefixes are stripped cleanly.
        let double = format!("DATA:image/jpeg;base64, data:image/png;BASE64, {with_ws}");
        assert_eq!(
            normalize_base64_media("image/jpeg", &double, None),
            Ok(("image/png".to_owned(), png_b64.clone()))
        );

        // Magic bytes override mismatched declared MIME.
        let jpg_b64 = STANDARD.encode(b"\xff\xd8\xff\xe0\x00\x10JFIF");
        assert_eq!(
            normalize_base64_media("image/png", &jpg_b64, Some("photo.png")),
            Ok(("image/jpeg".to_owned(), jpg_b64))
        );

        // Missing `;base64,` or missing comma fails explicitly.
        assert!(
            normalize_base64_media("image/png", "data:image/png,abc", None)
                .unwrap_err()
                .contains(";base64,")
        );
        assert!(
            normalize_base64_media("image/png", "data:image/png;base64", None)
                .unwrap_err()
                .contains(";base64,")
        );

        // Empty / whitespace-only / prefix-only payloads fail explicitly.
        assert_eq!(
            normalize_base64_media("image/png", "", None),
            Err("empty media payload".to_owned())
        );
        assert_eq!(
            normalize_base64_media("image/png", "   \r\n\t ", None),
            Err("empty media payload".to_owned())
        );
        assert_eq!(
            normalize_base64_media("image/png", "data:image/png;base64,   ", None),
            Err("empty media payload".to_owned())
        );

        // Invalid base64 rejected.
        assert!(normalize_base64_media("image/png", "not!valid@b64", None).is_err());

        // SVG hidden strictly in the middle (outside old head/tail 2048-char windows).
        let mut mid_polyglot = b"\x89PNG\r\n\x1a\n".to_vec();
        mid_polyglot.resize(4096, b'A');
        mid_polyglot.extend_from_slice(b"<svg/>");
        mid_polyglot.resize(8192, b'B');
        let mid_b64 = STANDARD.encode(&mid_polyglot);
        assert!(normalize_base64_media("image/png", &mid_b64, Some("x.png")).is_err());
        assert_eq!(
            resolve_image_mime("image/png", &mid_b64, Some("x.png")),
            None
        );

        // Double-encoded inner SVG data URL is rejected even when outer declares PNG.
        let nested_svg = format!("data:image/png;base64,data:image/svg+xml;base64,{png_b64}");
        assert!(normalize_base64_media("image/png", &nested_svg, None).is_err());
    }

    #[test]
    fn resolve_image_mime_rejects_empty_and_whitespace_payloads() {
        assert_eq!(resolve_image_mime("image/png", "", Some("a.png")), None);
        assert_eq!(
            resolve_image_mime("image/png", "  \r\n\t ", Some("a.png")),
            None
        );
        assert_eq!(
            resolve_image_mime("image/png", "data:image/png;base64,  ", Some("a.png")),
            None
        );
        assert_eq!(resolve_image_mime("image/png", "!!!", Some("a.png")), None);
    }
}
