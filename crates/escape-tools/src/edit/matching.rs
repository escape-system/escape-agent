use crate::util;

#[derive(Debug, Clone, Copy)]
pub(super) struct Span {
    pub(super) start: usize,
    pub(super) end: usize,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Line<'a> {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) content_end: usize,
    pub(super) text: &'a str,
    pub(super) newline: bool,
}

pub(super) fn find_occurrences(haystack: &str, needle: &str) -> Vec<Span> {
    if needle.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut offset = 0;
    while offset + needle.len() <= haystack.len() {
        match haystack[offset..].find(needle) {
            Some(found) => {
                let start = offset + found;
                let end = start + needle.len();
                spans.push(Span { start, end });
                offset = end;
            }
            None => break,
        }
    }
    spans
}

/// LF view of `source` plus a map from view byte offsets back to source byte
/// offsets (CRLF collapses to LF).
pub(super) fn lf_view(source: &str) -> (String, Vec<usize>) {
    let bytes = source.as_bytes();
    let mut view = String::with_capacity(source.len());
    let mut map = Vec::with_capacity(source.len() + 1);
    let mut index = 0;
    while index < bytes.len() {
        map.push(index);
        if bytes[index] == b'\r' && index + 1 < bytes.len() && bytes[index + 1] == b'\n' {
            view.push('\n');
            index += 2;
            continue;
        }
        let character = source[index..].chars().next().expect("valid char boundary");
        let length = character.len_utf8();
        for _ in 1..length {
            map.push(index);
        }
        view.push(character);
        index += length;
    }
    map.push(source.len());
    (view, map)
}

pub(super) fn to_source(span: Span, map: &[usize]) -> Span {
    Span {
        start: map[span.start],
        end: map[span.end],
    }
}

pub(super) fn find_unicode(view: &str, needle: &str) -> Vec<Span> {
    let needle: Vec<char> = needle.chars().map(util::normalize_char).collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let chars: Vec<char> = view.chars().collect();
    let normalized: Vec<char> = chars.iter().copied().map(util::normalize_char).collect();
    let mut offsets: Vec<usize> = view.char_indices().map(|(offset, _)| offset).collect();
    offsets.push(view.len());

    let mut spans = Vec::new();
    let length = needle.len();
    let mut index = 0;
    while index + length <= normalized.len() {
        if normalized[index..index + length] == needle[..] {
            spans.push(Span {
                start: offsets[index],
                end: offsets[index + length],
            });
            index += length;
        } else {
            index += 1;
        }
    }
    spans
}

pub(super) fn split_view_lines(view: &str) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    let mut start = 0;
    let bytes = view.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            lines.push(Line {
                start,
                end: index + 1,
                content_end: index,
                text: &view[start..index],
                newline: true,
            });
            start = index + 1;
        }
    }
    if start < view.len() {
        lines.push(Line {
            start,
            end: view.len(),
            content_end: view.len(),
            text: &view[start..],
            newline: false,
        });
    }
    lines
}

pub(super) fn find_line_occurrences(view: &str, search: &str) -> Vec<Span> {
    let trailing_newline = search.ends_with('\n');
    let mut expected: Vec<&str> = search.split('\n').collect();
    if trailing_newline {
        expected.pop();
    }
    let lines = split_view_lines(view);
    let mut spans: Vec<Span> = Vec::new();

    for (index, _) in lines.iter().enumerate() {
        if index + expected.len() > lines.len() {
            break;
        }
        let actual = &lines[index..index + expected.len()];
        let matches = actual.iter().zip(expected.iter()).all(|(line, wanted)| {
            util::normalize_text(line.text.trim_end()) == util::normalize_text(wanted.trim_end())
        });
        if !matches {
            continue;
        }
        let last = actual.last().expect("non-empty expected");
        if trailing_newline && !last.newline {
            continue;
        }
        let span = Span {
            start: lines[index].start,
            end: if trailing_newline {
                last.end
            } else {
                last.content_end
            },
        };
        if spans
            .iter()
            .any(|existing| existing.end > span.start && existing.start < span.end)
        {
            continue;
        }
        spans.push(span);
    }
    spans
}

fn leading_whitespace(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() && (bytes[idx] == b' ' || bytes[idx] == b'\t') {
        idx += 1;
    }
    &line[..idx]
}

pub(super) fn find_unique_indented_occurrence(
    view: &str,
    search: &str,
    normalized_new: &str,
) -> Option<(Span, String)> {
    let trailing_newline = search.ends_with('\n');
    let mut expected: Vec<&str> = search.split('\n').collect();
    if trailing_newline {
        expected.pop();
    }
    let non_empty_count = expected.iter().filter(|l| !l.trim().is_empty()).count();
    if non_empty_count == 0 {
        return None;
    }
    if expected.len() == 1 && expected[0].trim().len() < 12 {
        return None;
    }

    let lines = split_view_lines(view);
    let mut matches: Vec<(Span, usize)> = Vec::new();

    for index in 0..lines.len() {
        if index + expected.len() > lines.len() {
            break;
        }
        let actual = &lines[index..index + expected.len()];
        let ok = actual.iter().zip(expected.iter()).all(|(line, wanted)| {
            util::normalize_text(line.text.trim()) == util::normalize_text(wanted.trim())
        });
        if !ok {
            continue;
        }
        let last = actual.last()?;
        if trailing_newline && !last.newline {
            continue;
        }
        let span = Span {
            start: lines[index].start,
            end: if trailing_newline {
                last.end
            } else {
                last.content_end
            },
        };
        if matches
            .iter()
            .any(|(existing, _)| existing.end > span.start && existing.start < span.end)
        {
            continue;
        }
        matches.push((span, index));
        if matches.len() > 1 {
            return None;
        }
    }

    let (span, match_index) = matches.into_iter().next()?;
    let actual = &lines[match_index..match_index + expected.len()];

    let (first_actual, first_wanted) = actual
        .iter()
        .zip(expected.iter())
        .find(|(_, wanted)| !wanted.trim().is_empty())?;
    let actual_indent = leading_whitespace(first_actual.text);
    let wanted_indent = leading_whitespace(first_wanted);

    if actual_indent == wanted_indent {
        return Some((span, normalized_new.to_string()));
    }

    // Only re-indent when all non-empty wanted lines share `wanted_indent` as a prefix.
    let consistent_prefix = expected
        .iter()
        .filter(|l| !l.trim().is_empty())
        .all(|l| l.starts_with(wanted_indent));
    if !consistent_prefix {
        return Some((span, normalized_new.to_string()));
    }

    let new_trailing_newline = normalized_new.ends_with('\n');
    let mut new_lines: Vec<&str> = normalized_new.split('\n').collect();
    if new_trailing_newline {
        new_lines.pop();
    }
    let mut reindented = Vec::with_capacity(new_lines.len());
    for line in new_lines {
        if line.trim().is_empty() {
            reindented.push(line.to_string());
        } else if let Some(stripped) = line.strip_prefix(wanted_indent) {
            reindented.push(format!("{actual_indent}{stripped}"));
        } else {
            reindented.push(line.to_string());
        }
    }
    let mut out = reindented.join("\n");
    if new_trailing_newline {
        out.push('\n');
    }
    Some((span, out))
}
