//! OS-backed randomness helpers reusing `getrandom` 0.2 (already pulled in by `ring`).

/// Fill `dest` with cryptographically secure random bytes from the OS.
pub fn fill_bytes(dest: &mut [u8]) {
    getrandom::getrandom(dest).expect("OS CSPRNG unavailable");
}

/// Generate a random `[u8; N]` array from the OS CSPRNG.
#[must_use]
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    fill_bytes(&mut buf);
    buf
}

/// Generate a random `u64`.
#[must_use]
pub fn random_u64() -> u64 {
    u64::from_le_bytes(random_bytes::<8>())
}

/// Generate a uniform `f64` in `[0.0, 1.0)`.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn random_f64() -> f64 {
    const SCALE: f64 = 1.0 / ((1u64 << 53) as f64);
    ((random_u64() >> 11) as f64) * SCALE
}

/// Generate a uniform `u64` in `0..=max` using rejection sampling.
#[must_use]
pub fn random_range_inclusive_u64(max: u64) -> u64 {
    if max == 0 {
        return 0;
    }
    let Some(bound) = max.checked_add(1) else {
        return random_u64();
    };
    let zone = u64::MAX - (u64::MAX % bound);
    loop {
        let candidate = random_u64();
        if candidate < zone {
            return candidate % bound;
        }
    }
}

/// Generate a uniform `usize` in `0..len` (panics if `len == 0`).
#[must_use]
pub fn random_index(len: usize) -> usize {
    assert!(len > 0, "random_index requires len > 0");
    let picked = random_range_inclusive_u64((len as u64) - 1);
    usize::try_from(picked).expect("index fits in usize")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_helpers_produce_valid_ranges() {
        let first: [u8; 16] = random_bytes();
        let second: [u8; 16] = random_bytes();
        assert_ne!(first, second);
        for _ in 0..32 {
            let unit = random_f64();
            assert!((0.0..1.0).contains(&unit), "{unit}");
            let idx = random_index(62);
            assert!(idx < 62, "{idx}");
            let bounded = random_range_inclusive_u64(10);
            assert!(bounded <= 10, "{bounded}");
        }
        assert_eq!(random_range_inclusive_u64(0), 0);
    }
}
