//! Lightweight lowercase hexadecimal encoding and decoding without an external crate.

use std::fmt::Write as _;

/// Encode `bytes` as lowercase hexadecimal text.
#[must_use]
pub fn encode(bytes: impl AsRef<[u8]>) -> String {
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Decode an even-length ASCII hexadecimal string into raw bytes.
pub fn decode(input: &str) -> Result<Vec<u8>, String> {
    let raw = input.as_bytes();
    if !raw.len().is_multiple_of(2) {
        return Err("hex input must have an even length".to_owned());
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    let (pairs, _) = raw.as_chunks::<2>();
    for &[p0, p1] in pairs {
        let hi = nibble(p0).ok_or_else(|| format!("invalid hex byte {:?}", p0 as char))?;
        let lo = nibble(p1).ok_or_else(|| format!("invalid hex byte {:?}", p1 as char))?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_hex() {
        let bytes = [0x00, 0x0f, 0xa5, 0xff, 0x42];
        let encoded = encode(bytes);
        assert_eq!(encoded, "000fa5ff42");
        assert_eq!(decode(&encoded).unwrap(), bytes);
        assert_eq!(decode("0A").unwrap(), vec![0x0a]);
        assert!(decode("abc").is_err());
        assert!(decode("zz").is_err());
    }
}
