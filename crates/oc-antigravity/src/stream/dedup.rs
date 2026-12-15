//! Cumulative text/reasoning deduplication and revision detection.

/// Minimum overlap length (in characters) required before frames are merged.
const DEDUP_MIN_OVERLAP_CHARS: usize = 12;
/// Upper bound on the overlap scan window (in bytes) for large accumulated strings.
const DEDUP_MAX_SCAN_BYTES: usize = 64 * 1024;

/// Outcome of comparing a cumulative snapshot with the text already emitted on a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DedupDecision<'a> {
    /// Append this strict suffix (may be empty for an identical frame).
    Emit(&'a str),
    /// The frame is a revision of already-emitted text; emit nothing and keep the old text.
    Dropped,
}

pub(super) fn compute_dedup_delta<'a>(accumulated: &str, incoming: &'a str) -> &'a str {
    match dedup_decision(accumulated, incoming) {
        DedupDecision::Emit(delta) => delta,
        DedupDecision::Dropped => "",
    }
}

fn dedup_decision<'a>(accumulated: &str, incoming: &'a str) -> DedupDecision<'a> {
    if accumulated.is_empty() || incoming.is_empty() {
        return DedupDecision::Emit(incoming);
    }
    if let Some(rest) = incoming.strip_prefix(accumulated) {
        return DedupDecision::Emit(rest);
    }
    // Bounded tail of the accumulated text; step back to a valid UTF-8 boundary (MSRV-safe).
    let mut scan_start = accumulated.len().saturating_sub(DEDUP_MAX_SCAN_BYTES);
    while scan_start > 0 && !accumulated.is_char_boundary(scan_start) {
        scan_start -= 1;
    }
    let scan = &accumulated[scan_start..];

    // Longest suffix of the accumulated text that is a prefix of the incoming frame wins,
    // so the smallest safe delta is emitted. One reverse pass counts characters once;
    // work is bounded by the 64 KiB scan window.
    let mut suffix_chars = 0usize;
    for (byte_start, _) in scan.char_indices().rev() {
        suffix_chars += 1;
        if suffix_chars < DEDUP_MIN_OVERLAP_CHARS {
            continue;
        }
        let suffix = &scan[byte_start..];
        if suffix.len() > incoming.len() {
            // Longer suffixes can only get longer as we walk backwards.
            break;
        }
        if let Some(rest) = incoming.strip_prefix(suffix) {
            // If `incoming` equals a proper tail suffix of `accumulated` (`rest.is_empty()`),
            // this can be a repeated incremental line/delta rather than a cumulative snapshot.
            if !rest.is_empty() {
                return DedupDecision::Emit(rest);
            }
        }
    }
    // No >=12-char overlap in the tail. If the snapshot still resembles previously emitted
    // text (a revision or reorder), dropping it avoids re-emitting the whole string. A
    // genuinely new segment has no such resemblance and must still be delivered once.
    if snapshot_revises_emitted(accumulated, incoming) {
        tracing::warn!(
            channel_len = accumulated.len(),
            incoming_len = incoming.len(),
            incoming_hash = snapshot_hash(incoming),
            "dropping unmatched cumulative snapshot that revises already-emitted text"
        );
        return DedupDecision::Dropped;
    }
    DedupDecision::Emit(incoming)
}

/// Detect revisions: a long shared prefix that diverges near the end, or a long shared
/// suffix (frame reordered/prefix trimmed). Both mean the text was already substantially
/// emitted and re-sending the entire snapshot would duplicate it.
fn snapshot_revises_emitted(accumulated: &str, incoming: &str) -> bool {
    let acc_chars = accumulated.chars().count();
    let inc_chars = incoming.chars().count();
    let common_prefix_chars = accumulated
        .chars()
        .zip(incoming.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let common_suffix_chars = accumulated
        .chars()
        .rev()
        .zip(incoming.chars().rev())
        .take_while(|(a, b)| a == b)
        .count();

    // A repeated trailing delta equal to the end of `accumulated` (`accumulated.ends_with(incoming)`)
    // when `accumulated` is strictly longer is an incremental delta repeat, not a snapshot revision.
    if common_prefix_chars == 0 && acc_chars > inc_chars && accumulated.ends_with(incoming) {
        return false;
    }

    let shorter = acc_chars.min(inc_chars);
    // Require a strong char-based signal (>=4/5 of the shorter frame AND >=24 chars for prefix,
    // >=32 chars for pure suffix) so consecutive templated lines or repeated short deltas are not
    // misclassified as revisions.
    let prefix_threshold = (shorter * 4 / 5).max(24);
    let suffix_threshold = (shorter * 4 / 5).max(if common_prefix_chars == 0 { 32 } else { 24 });
    if shorter >= 24
        && (common_prefix_chars >= prefix_threshold || common_suffix_chars >= suffix_threshold)
    {
        return true;
    }

    // A middle-edited or trimmed cumulative snapshot keeps both a >=12-char prefix AND
    // a >=12-char suffix that together cover >=90% of the shorter frame (min 24 chars).
    let combined_threshold = (shorter * 9 / 10).max(24);
    common_prefix_chars >= DEDUP_MIN_OVERLAP_CHARS
        && common_suffix_chars >= DEDUP_MIN_OVERLAP_CHARS
        && common_prefix_chars
            .saturating_add(common_suffix_chars)
            .min(shorter)
            >= combined_threshold
}

fn snapshot_hash(text: &str) -> String {
    // Small, stable, bounded fingerprint for logs; not a security hash.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}
