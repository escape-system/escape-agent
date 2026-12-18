use std::io;
use std::path::{Path, PathBuf};

use grep_regex::RegexMatcherBuilder;
use grep_searcher::sinks::UTF8;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};

use super::{
    FileCount, Hit, MAX_LINE_CHARS, OutputMode, SearchError, SearchOptions, SearchOutcome,
};
use crate::util;

struct ContextContentSink<'a> {
    display: &'a str,
    offset: usize,
    limit: usize,
    after: usize,
    last_kept_line: Option<u64>,
    total_seen: &'a mut usize,
    kept_matches: &'a mut usize,
    truncated: &'a mut bool,
    hits: &'a mut Vec<Hit>,
    pending_before: Vec<(u64, String)>,
    need_break: bool,
}

impl Sink for ContextContentSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        let idx = *self.total_seen;
        let line_no = mat.line_number().unwrap_or(0);
        if idx >= self.offset && *self.kept_matches >= self.limit {
            *self.truncated = true;
            if let Some(last) = self.last_kept_line
                && self.after > 0
                && line_no <= last.saturating_add(self.after as u64)
            {
                let text =
                    clamp_line(String::from_utf8_lossy(mat.bytes()).trim_end_matches(['\n', '\r']));
                self.hits.push(Hit {
                    path: self.display.to_string(),
                    line: line_no,
                    text,
                    is_context: true,
                    break_before: false,
                });
                return Ok(line_no < last.saturating_add(self.after as u64));
            }
            return Ok(false);
        }
        *self.total_seen += 1;
        if idx < self.offset {
            self.pending_before.clear();
            return Ok(true);
        }
        *self.kept_matches += 1;
        self.last_kept_line = Some(line_no);
        let text = clamp_line(String::from_utf8_lossy(mat.bytes()).trim_end_matches(['\n', '\r']));
        let mut break_flag = self.need_break && !self.hits.is_empty();
        self.need_break = false;
        for (ctx_line, ctx_text) in self.pending_before.drain(..) {
            self.hits.push(Hit {
                path: self.display.to_string(),
                line: ctx_line,
                text: ctx_text,
                is_context: true,
                break_before: std::mem::take(&mut break_flag),
            });
        }
        self.hits.push(Hit {
            path: self.display.to_string(),
            line: line_no,
            text,
            is_context: false,
            break_before: break_flag,
        });
        Ok(true)
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        ctx: &SinkContext<'_>,
    ) -> Result<bool, Self::Error> {
        let line_no = ctx.line_number().unwrap_or(0);
        let text = clamp_line(String::from_utf8_lossy(ctx.bytes()).trim_end_matches(['\n', '\r']));
        match ctx.kind() {
            grep_searcher::SinkContextKind::Before => {
                if !*self.truncated {
                    self.pending_before.push((line_no, text));
                }
            }
            grep_searcher::SinkContextKind::After => {
                if *self.truncated
                    && let Some(last) = self.last_kept_line
                    && line_no > last.saturating_add(self.after as u64)
                {
                    return Ok(false);
                }
                if *self.total_seen > self.offset && *self.kept_matches > 0 {
                    let break_flag = self.need_break && !self.hits.is_empty();
                    self.need_break = false;
                    self.hits.push(Hit {
                        path: self.display.to_string(),
                        line: line_no,
                        text,
                        is_context: true,
                        break_before: break_flag,
                    });
                }
            }
            grep_searcher::SinkContextKind::Other => {}
        }
        Ok(true)
    }

    fn context_break(&mut self, _searcher: &Searcher) -> Result<bool, Self::Error> {
        self.pending_before.clear();
        if *self.kept_matches > 0 {
            self.need_break = true;
        }
        Ok(true)
    }
}

pub(super) fn search_in(
    root: &Path,
    is_file: bool,
    directory: &Path,
    options: &SearchOptions<'_>,
) -> Result<SearchOutcome, SearchError> {
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(!options.case_sensitive)
        .fixed_strings(options.literal)
        .build(options.pattern)
        .map_err(|error| SearchError::InvalidPattern(error.to_string()))?;
    let include = options
        .include
        .map(util::PathGlob::new)
        .transpose()
        .map_err(SearchError::InvalidPattern)?;
    let exclude = options
        .exclude
        .map(util::PathGlob::new)
        .transpose()
        .map_err(SearchError::InvalidPattern)?;

    let files = collect_files(
        root,
        is_file,
        include.as_ref(),
        exclude.as_ref(),
        options.no_ignore,
    );

    match options.output_mode {
        OutputMode::FilesWithMatches => Ok(search_files_mode(
            &matcher,
            &files,
            directory,
            options.offset,
            options.limit,
        )),
        OutputMode::Count => Ok(search_count_mode(
            &matcher,
            &files,
            directory,
            options.offset,
            options.limit,
        )),
        OutputMode::Content => Ok(search_content_mode(&matcher, &files, directory, options)),
    }
}

fn search_files_mode(
    matcher: &grep_regex::RegexMatcher,
    files: &[(PathBuf, String)],
    directory: &Path,
    offset: usize,
    limit: usize,
) -> SearchOutcome {
    let mut matched_files = Vec::new();
    let mut seen_files = 0usize;
    let mut truncated = false;
    for (path, _) in files {
        let mut found = false;
        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .build();
        let _ = searcher.search_path(
            matcher,
            path,
            UTF8(|_, _| {
                found = true;
                Ok(false)
            }),
        );
        if found {
            if seen_files >= offset {
                if matched_files.len() >= limit {
                    truncated = true;
                    break;
                }
                matched_files.push(util::relative_display(directory, path));
            }
            seen_files += 1;
        }
    }
    SearchOutcome::Files {
        files: matched_files,
        truncated,
    }
}

fn search_count_mode(
    matcher: &grep_regex::RegexMatcher,
    files: &[(PathBuf, String)],
    directory: &Path,
    offset: usize,
    limit: usize,
) -> SearchOutcome {
    let mut counts = Vec::new();
    let mut total_matches = 0usize;
    let mut seen_files = 0usize;
    let mut truncated = false;
    for (path, _) in files {
        let mut count = 0usize;
        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .build();
        let _ = searcher.search_path(
            matcher,
            path,
            UTF8(|_, _| {
                count += 1;
                Ok(true)
            }),
        );
        if count > 0 {
            if seen_files >= offset {
                if counts.len() >= limit {
                    truncated = true;
                    break;
                }
                total_matches += count;
                counts.push(FileCount {
                    path: util::relative_display(directory, path),
                    count,
                });
            }
            seen_files += 1;
        }
    }
    SearchOutcome::Counts {
        files: counts,
        total_matches,
        truncated,
    }
}

fn search_content_mode(
    matcher: &grep_regex::RegexMatcher,
    files: &[(PathBuf, String)],
    directory: &Path,
    options: &SearchOptions<'_>,
) -> SearchOutcome {
    let mut hits = Vec::new();
    let mut total_seen = 0usize;
    let mut kept_matches = 0usize;
    let mut truncated = false;
    for (path, _) in files {
        if truncated {
            break;
        }
        let display = util::relative_display(directory, path);
        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .line_number(true)
            .before_context(options.before)
            .after_context(options.after)
            .build();
        let mut sink = ContextContentSink {
            display: &display,
            offset: options.offset,
            limit: options.limit,
            after: options.after,
            last_kept_line: None,
            total_seen: &mut total_seen,
            kept_matches: &mut kept_matches,
            truncated: &mut truncated,
            hits: &mut hits,
            pending_before: Vec::new(),
            need_break: false,
        };
        let _ = searcher.search_path(matcher, path, &mut sink);
    }
    SearchOutcome::Content {
        hits,
        match_count: kept_matches,
        truncated,
    }
}

fn collect_files(
    root: &Path,
    is_file: bool,
    include: Option<&util::PathGlob>,
    exclude: Option<&util::PathGlob>,
    no_ignore: bool,
) -> Vec<(PathBuf, String)> {
    if is_file {
        if crate::sandbox::is_protected_secret_path(root) {
            return Vec::new();
        }
        let relative = util::slash(root.file_name().map_or(root, Path::new));
        if include.is_some_and(|inc| !inc.is_match(&relative))
            || exclude.is_some_and(|exc| exc.is_match(&relative))
        {
            return Vec::new();
        }
        return vec![(root.to_path_buf(), relative)];
    }
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .standard_filters(!no_ignore)
        .hidden(!crate::search_defaults::include_hidden())
        .follow_links(false)
        .filter_entry(|entry| entry.file_name() != std::ffi::OsStr::new(".git"));
    let mut files = Vec::new();
    for entry in builder.build() {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        if crate::sandbox::is_protected_secret_path(entry.path()) {
            continue;
        }
        let relative = util::slash(entry.path().strip_prefix(root).unwrap_or(entry.path()));
        if include.is_some_and(|inc| !inc.is_match(&relative)) {
            continue;
        }
        if exclude.is_some_and(|exc| exc.is_match(&relative)) {
            continue;
        }
        files.push((entry.path().to_path_buf(), relative));
    }
    files.sort_by(|left, right| left.1.cmp(&right.1));
    files
}

fn clamp_line(line: &str) -> String {
    if line.chars().count() > MAX_LINE_CHARS {
        let head: String = line.chars().take(MAX_LINE_CHARS).collect();
        format!("{head}...")
    } else {
        line.to_string()
    }
}
