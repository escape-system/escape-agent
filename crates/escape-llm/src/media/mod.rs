//! Media MIME normalization and magic-byte image sniffing.
//!
//! Browsers and filesystems occasionally label images using filename extensions
//! or generic types (`application/octet-stream`, `video/mp2t` for `.ts` source
//! files) or disagree with the encoded header (`.png` holding JPEG bytes).
//! LLM providers such as Anthropic Messages reject requests when the declared
//! `media_type` disagrees with the decoded image signature or when an SVG is
//! submitted as a raster image block.

include!("part_01.rs");
include!("part_02.rs");
