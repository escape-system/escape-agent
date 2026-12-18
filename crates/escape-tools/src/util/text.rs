use std::cmp::Ordering as CmpOrdering;

pub const BOM: char = '\u{feff}';

/// Split a leading UTF-8 BOM from decoded text.
pub fn split_bom(text: &str) -> (bool, &str) {
    let stripped = text.trim_start_matches(BOM);
    (stripped.len() != text.len(), stripped)
}

pub fn join_bom(text: &str, bom: bool) -> String {
    let (_, body) = split_bom(text);
    if bom {
        let mut out = String::with_capacity(body.len() + 3);
        out.push(BOM);
        out.push_str(body);
        out
    } else {
        body.to_string()
    }
}

pub fn has_bom(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xEF, 0xBB, 0xBF])
}

/// Decode bytes lossily, returning the BOM flag and BOM-free text.
pub fn decode_bytes(bytes: &[u8]) -> (bool, String) {
    let decoded = String::from_utf8_lossy(bytes).into_owned();
    let (bom, text) = split_bom(&decoded);
    (bom, text.to_string())
}

/// Map a character to its ASCII-ish equivalent for the Unicode matching tier.
pub fn normalize_char(value: char) -> char {
    match value {
        '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' => '\'',
        '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{201f}' => '"',
        '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
        | '\u{2212}' => '-',
        '\u{00a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
        other => other,
    }
}

pub fn normalize_text(value: &str) -> String {
    value.chars().map(normalize_char).collect()
}

/// Dominant line ending in `text`, or `fallback` when unclear.
pub fn line_ending(text: &str, fallback: &str) -> String {
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count() - crlf;
    match crlf.cmp(&lf) {
        CmpOrdering::Equal => fallback.to_string(),
        CmpOrdering::Greater => "\r\n".to_string(),
        CmpOrdering::Less => "\n".to_string(),
    }
}

/// Split like `String.split(/\r?\n/)`: the trailing `\r` of CRLF is removed
/// and no line is dropped.
fn split_optional_cr(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            let mut end = index;
            if end > start && bytes[end - 1] == b'\r' {
                end -= 1;
            }
            out.push(&text[start..end]);
            start = index + 1;
        }
    }
    out.push(&text[start..]);
    out
}

fn line_endings(text: &str) -> Vec<&'static str> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            if index > 0 && bytes[index - 1] == b'\r' {
                out.push("\r\n");
            } else {
                out.push("\n");
            }
        }
    }
    out
}

fn alignment_key(line: &str) -> String {
    normalize_text(line.trim_end())
}

/// Join `replacement`'s lines with the line endings of the matched region.
/// Lines kept from the region reuse their ending; changed lines reuse the
/// ending of the line they replace; extra lines use `fallback`.
pub fn with_region_endings(region: &str, replacement: &str, fallback: &str) -> String {
    let before: Vec<String> = split_optional_cr(region)
        .iter()
        .map(|line| alignment_key(line))
        .collect();
    let endings = line_endings(region);
    let after: Vec<&str> = replacement.split('\n').collect();
    let after_keys: Vec<String> = after.iter().map(|line| alignment_key(line)).collect();
    let source = align_lines(&before, &after_keys);
    let mut out = String::new();
    for (index, line) in after.iter().enumerate() {
        out.push_str(line);
        if index + 1 < after.len() {
            let ending = source
                .get(index)
                .copied()
                .flatten()
                .and_then(|at| endings.get(at).copied())
                .unwrap_or(fallback);
            out.push_str(ending);
        }
    }
    out
}

/// Hard cap on the LCS matrix cells (matching `crate::diff::MAX_DIFF_CELLS`) to
/// avoid quadratic memory blowup on massive files.
const MAX_ALIGN_CELLS: usize = 4_000_000;

/// Longest-common-subsequence alignment. For each `after` line returns the
/// `before` line it keeps or, between kept lines, the line it replaces.
fn align_lines(before: &[String], after: &[String]) -> Vec<Option<usize>> {
    let width = after.len() + 1;
    let Some(cells) = before.len().saturating_add(1).checked_mul(width) else {
        return (0..after.len())
            .map(|j| (j < before.len()).then_some(j))
            .collect();
    };
    if cells > MAX_ALIGN_CELLS {
        return (0..after.len())
            .map(|j| (j < before.len()).then_some(j))
            .collect();
    }
    let mut table = vec![0u32; cells];
    for i in (0..before.len()).rev() {
        for j in (0..after.len()).rev() {
            table[i * width + j] = if before[i] == after[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let mut result = vec![None; after.len()];
    let mut gap_before: Vec<usize> = Vec::new();
    let mut gap_after: Vec<usize> = Vec::new();
    let flush = |result: &mut Vec<Option<usize>>,
                 gap_before: &mut Vec<usize>,
                 gap_after: &mut Vec<usize>| {
        for (index, at) in gap_after.iter().enumerate() {
            result[*at] = gap_before.get(index).copied();
        }
        gap_before.clear();
        gap_after.clear();
    };
    let (mut i, mut j) = (0usize, 0usize);
    while i < before.len() && j < after.len() {
        if before[i] == after[j] {
            flush(&mut result, &mut gap_before, &mut gap_after);
            result[j] = Some(i);
            i += 1;
            j += 1;
        } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
            gap_before.push(i);
            i += 1;
        } else {
            gap_after.push(j);
            j += 1;
        }
    }
    while i < before.len() {
        gap_before.push(i);
        i += 1;
    }
    while j < after.len() {
        gap_after.push(j);
        j += 1;
    }
    flush(&mut result, &mut gap_before, &mut gap_after);
    result
}
