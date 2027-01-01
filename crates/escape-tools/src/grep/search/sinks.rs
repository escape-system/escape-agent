use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::Mutex;

use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use ignore::WalkState;
use tokio_util::sync::CancellationToken;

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
    cancel: Option<&'a CancellationToken>,
}

impl ContextContentSink<'_> {
    fn is_cancelled(&self) -> bool {
        self.cancel.is_some_and(CancellationToken::is_cancelled)
    }
}

impl Sink for ContextContentSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        if self.is_cancelled() {
            return Ok(false);
        }
        let idx = *self.total_seen;
        let line_no = mat.line_number().unwrap_or(0);
        if idx >= self.offset && *self.kept_matches >= self.limit {
            *self.truncated = true;
            if let Some(last) = self.last_kept_line
                && self.after > 0
                && line_no <= last.saturating_add(self.after as u64)
            {
                self.hits.push(Hit {
                    path: self.display.to_string(),
                    line: line_no,
                    text: clamp_bytes(mat.bytes()),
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
        let text = clamp_bytes(mat.bytes());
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
        if self.is_cancelled() {
            return Ok(false);
        }
        let line_no = ctx.line_number().unwrap_or(0);
        match ctx.kind() {
            grep_searcher::SinkContextKind::Before => {
                // Skip allocating String for before-context lines discarded by `offset`.
                if !*self.truncated && *self.total_seen >= self.offset {
                    self.pending_before
                        .push((line_no, clamp_bytes(ctx.bytes())));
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
                        text: clamp_bytes(ctx.bytes()),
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

struct RawHit {
    line: u64,
    text: String,
    is_context: bool,
    break_before: bool,
    owner_match: usize,
}

struct FileContentResult {
    display: String,
    hits: Vec<RawHit>,
    file_truncated: bool,
}

struct FileContentSink<'a> {
    max_matches: usize,
    after: usize,
    last_kept_line: Option<u64>,
    match_count: usize,
    file_truncated: bool,
    hits: Vec<RawHit>,
    pending_before: Vec<(u64, String)>,
    need_break: bool,
    cancel: Option<&'a CancellationToken>,
}

impl FileContentSink<'_> {
    fn is_cancelled(&self) -> bool {
        self.cancel.is_some_and(CancellationToken::is_cancelled)
    }
}

impl Sink for FileContentSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        if self.is_cancelled() {
            return Ok(false);
        }
        let idx = self.match_count;
        let line_no = mat.line_number().unwrap_or(0);
        if idx >= self.max_matches {
            self.file_truncated = true;
            if let Some(last) = self.last_kept_line
                && self.after > 0
                && line_no <= last.saturating_add(self.after as u64)
            {
                self.hits.push(RawHit {
                    line: line_no,
                    text: clamp_bytes(mat.bytes()),
                    is_context: true,
                    break_before: false,
                    owner_match: idx.saturating_sub(1),
                });
                return Ok(line_no < last.saturating_add(self.after as u64));
            }
            return Ok(false);
        }
        self.match_count += 1;
        self.last_kept_line = Some(line_no);
        let mut break_flag = self.need_break && !self.hits.is_empty();
        self.need_break = false;
        for (ctx_line, ctx_text) in self.pending_before.drain(..) {
            self.hits.push(RawHit {
                line: ctx_line,
                text: ctx_text,
                is_context: true,
                break_before: std::mem::take(&mut break_flag),
                owner_match: idx,
            });
        }
        self.hits.push(RawHit {
            line: line_no,
            text: clamp_bytes(mat.bytes()),
            is_context: false,
            break_before: break_flag,
            owner_match: idx,
        });
        Ok(true)
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        ctx: &SinkContext<'_>,
    ) -> Result<bool, Self::Error> {
        if self.is_cancelled() {
            return Ok(false);
        }
        let line_no = ctx.line_number().unwrap_or(0);
        match ctx.kind() {
            grep_searcher::SinkContextKind::Before => {
                if !self.file_truncated {
                    self.pending_before
                        .push((line_no, clamp_bytes(ctx.bytes())));
                }
            }
            grep_searcher::SinkContextKind::After => {
                if self.file_truncated
                    && let Some(last) = self.last_kept_line
                    && line_no > last.saturating_add(self.after as u64)
                {
                    return Ok(false);
                }
                if self.match_count > 0 {
                    let break_flag = self.need_break && !self.hits.is_empty();
                    self.need_break = false;
                    self.hits.push(RawHit {
                        line: line_no,
                        text: clamp_bytes(ctx.bytes()),
                        is_context: true,
                        break_before: break_flag,
                        owner_match: self.match_count.saturating_sub(1),
                    });
                }
            }
            grep_searcher::SinkContextKind::Other => {}
        }
        Ok(true)
    }

    fn context_break(&mut self, _searcher: &Searcher) -> Result<bool, Self::Error> {
        self.pending_before.clear();
        if self.match_count > 0 {
            self.need_break = true;
        }
        Ok(true)
    }
}

/// Maintains the earliest sorted prefix of matching files whose cumulative
/// weight covers `need_total` (`offset + limit + 1`), pruning files beyond
/// the cutoff so parallel search stays bounded in memory and deterministic.
struct PrefixCollector<T> {
    need_total: usize,
    total_weight: usize,
    cutoff: Option<String>,
    saw_overflow: bool,
    entries: BTreeMap<String, (usize, T)>,
}

impl<T> PrefixCollector<T> {
    fn new(need_total: usize) -> Self {
        Self {
            need_total: need_total.max(1),
            total_weight: 0,
            cutoff: None,
            saw_overflow: false,
            entries: BTreeMap::new(),
        }
    }

    fn is_past_cutoff(&self, key: &str) -> bool {
        self.cutoff.as_deref().is_some_and(|cutoff| key > cutoff)
    }

    fn insert(&mut self, key: String, weight: usize, value: T) {
        if weight == 0 {
            return;
        }
        if self.is_past_cutoff(&key) {
            self.saw_overflow = true;
            return;
        }
        self.total_weight = self.total_weight.saturating_add(weight);
        if let Some((prev_weight, _)) = self.entries.insert(key, (weight, value)) {
            self.total_weight = self.total_weight.saturating_sub(prev_weight);
        }
        while self.total_weight >= self.need_total {
            let Some((_, (last_weight, _))) = self.entries.last_key_value() else {
                break;
            };
            if self.total_weight.saturating_sub(*last_weight) >= self.need_total {
                self.total_weight = self.total_weight.saturating_sub(*last_weight);
                self.entries.pop_last();
                self.saw_overflow = true;
            } else {
                break;
            }
        }
        if self.total_weight >= self.need_total {
            self.cutoff = self.entries.last_key_value().map(|(k, _)| k.clone());
        }
    }
}

pub(super) fn search_in(
    root: &Path,
    is_file: bool,
    directory: &Path,
    options: &SearchOptions<'_>,
) -> Result<SearchOutcome, SearchError> {
    if options.cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(SearchError::Cancelled);
    }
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

    if is_file {
        return search_single_file(
            &matcher,
            root,
            directory,
            include.as_ref(),
            exclude.as_ref(),
            options,
        );
    }

    let need_total = options
        .offset
        .saturating_add(options.limit)
        .saturating_add(1);
    let outcome = match options.output_mode {
        OutputMode::FilesWithMatches => search_files_parallel(
            &matcher,
            root,
            directory,
            include.as_ref(),
            exclude.as_ref(),
            options,
            need_total,
        ),
        OutputMode::Count => search_count_parallel(
            &matcher,
            root,
            directory,
            include.as_ref(),
            exclude.as_ref(),
            options,
            need_total,
        ),
        OutputMode::Content => search_content_parallel(
            &matcher,
            root,
            directory,
            include.as_ref(),
            exclude.as_ref(),
            options,
            need_total,
        ),
    };
    if options.cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(SearchError::Cancelled);
    }
    Ok(outcome)
}

fn build_walker(root: &Path, options: &SearchOptions<'_>) -> ignore::WalkBuilder {
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .threads(util::walk_threads())
        .standard_filters(!options.no_ignore)
        .hidden(!options.hidden)
        .follow_links(false)
        .max_filesize(options.max_filesize)
        .filter_entry(|entry| {
            let name = entry.file_name();
            if name == std::ffi::OsStr::new(".git") {
                return false;
            }
            // Skip spilled tool output scratch dirs unless searched directly.
            if entry.depth() > 0
                && name == std::ffi::OsStr::new("tool-output")
                && entry
                    .path()
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|p| {
                        p == std::ffi::OsStr::new(".escape-agent")
                            || p == std::ffi::OsStr::new(".opencode")
                    })
            {
                return false;
            }
            true
        });
    builder
}

fn build_searcher(before: usize, after: usize, line_number: bool) -> Searcher {
    SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .line_number(line_number)
        .before_context(before)
        .after_context(after)
        .build()
}

fn should_search_entry(
    entry: &ignore::DirEntry,
    root: &Path,
    include: Option<&util::PathGlob>,
    exclude: Option<&util::PathGlob>,
) -> Option<String> {
    if !entry.file_type().is_some_and(|kind| kind.is_file()) {
        return None;
    }
    let path = entry.path();
    if crate::sandbox::is_protected_secret_path(path) {
        return None;
    }
    let relative = util::slash(path.strip_prefix(root).unwrap_or(path));
    if include.is_some_and(|inc| !inc.is_match(&relative)) {
        return None;
    }
    if exclude.is_some_and(|exc| exc.is_match(&relative)) {
        return None;
    }
    Some(relative)
}

struct MatchFlagSink<'a> {
    found: bool,
    cancel: Option<&'a CancellationToken>,
}
