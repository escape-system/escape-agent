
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
