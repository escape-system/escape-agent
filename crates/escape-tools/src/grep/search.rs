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

impl Sink for MatchFlagSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, _mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        if self.cancel.is_some_and(CancellationToken::is_cancelled) {
            return Ok(false);
        }
        self.found = true;
        Ok(false)
    }
}

struct MatchCountSink<'a> {
    count: usize,
    cancel: Option<&'a CancellationToken>,
}

impl Sink for MatchCountSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, _mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        if self.cancel.is_some_and(CancellationToken::is_cancelled) {
            return Ok(false);
        }
        self.count += 1;
        Ok(true)
    }
}

fn search_single_file(
    matcher: &grep_regex::RegexMatcher,
    path: &Path,
    directory: &Path,
    include: Option<&util::PathGlob>,
    exclude: Option<&util::PathGlob>,
    options: &SearchOptions<'_>,
) -> Result<SearchOutcome, SearchError> {
    if crate::sandbox::is_protected_secret_path(path) {
        return Ok(empty_outcome(options.output_mode));
    }
    if let Some(max_bytes) = options.max_filesize
        && std::fs::metadata(path).is_ok_and(|meta| meta.len() > max_bytes)
    {
        return Ok(empty_outcome(options.output_mode));
    }
    let relative = util::slash(path.file_name().map_or(path, Path::new));
    if include.is_some_and(|inc| !inc.is_match(&relative))
        || exclude.is_some_and(|exc| exc.is_match(&relative))
    {
        return Ok(empty_outcome(options.output_mode));
    }

    let display = util::relative_display(directory, path);
    match options.output_mode {
        OutputMode::FilesWithMatches => {
            let mut searcher = build_searcher(0, 0, false);
            let mut sink = MatchFlagSink {
                found: false,
                cancel: options.cancel,
            };
            let _ = searcher.search_path(matcher, path, &mut sink);
            let files = if sink.found && options.offset == 0 {
                vec![display]
            } else {
                Vec::new()
            };
            Ok(SearchOutcome::Files {
                files,
                truncated: false,
            })
        }
        OutputMode::Count => {
            let cancel = options.cancel;
            let mut searcher = build_searcher(0, 0, false);
            let mut sink = MatchCountSink { count: 0, cancel };
            let _ = searcher.search_path(matcher, path, &mut sink);
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err(SearchError::Cancelled);
            }
            if sink.count > 0 && options.offset == 0 {
                Ok(SearchOutcome::Counts {
                    files: vec![FileCount {
                        path: display,
                        count: sink.count,
                    }],
                    total_matches: sink.count,
                    truncated: false,
                })
            } else {
                Ok(empty_outcome(OutputMode::Count))
            }
        }
        OutputMode::Content => {
            let mut hits = Vec::new();
            let mut total_seen = 0usize;
            let mut kept_matches = 0usize;
            let mut truncated = false;
            let mut searcher = build_searcher(options.before, options.after, true);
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
                cancel: options.cancel,
            };
            let _ = searcher.search_path(matcher, path, &mut sink);
            if options.cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err(SearchError::Cancelled);
            }
            Ok(SearchOutcome::Content {
                hits,
                match_count: kept_matches,
                truncated,
            })
        }
    }
}

fn empty_outcome(mode: OutputMode) -> SearchOutcome {
    match mode {
        OutputMode::Content => SearchOutcome::Content {
            hits: Vec::new(),
            match_count: 0,
            truncated: false,
        },
        OutputMode::FilesWithMatches => SearchOutcome::Files {
            files: Vec::new(),
            truncated: false,
        },
        OutputMode::Count => SearchOutcome::Counts {
            files: Vec::new(),
            total_matches: 0,
            truncated: false,
        },
    }
}

fn search_files_parallel(
    matcher: &grep_regex::RegexMatcher,
    root: &Path,
    directory: &Path,
    include: Option<&util::PathGlob>,
    exclude: Option<&util::PathGlob>,
    options: &SearchOptions<'_>,
    need_total: usize,
) -> SearchOutcome {
    let collector = Mutex::new(PrefixCollector::<String>::new(need_total));
    let collector_ref = &collector;
    let cancel = options.cancel;
    build_walker(root, options).build_parallel().run(|| {
        let mut searcher = build_searcher(0, 0, false);
        Box::new(move |entry| {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return WalkState::Quit;
            }
            let Ok(entry) = entry else {
                return WalkState::Continue;
            };
            let Some(relative) = should_search_entry(&entry, root, include, exclude) else {
                return WalkState::Continue;
            };
            if collector_ref
                .lock()
                .is_ok_and(|state| state.is_past_cutoff(&relative))
            {
                return WalkState::Continue;
            }
            let mut sink = MatchFlagSink {
                found: false,
                cancel,
            };
            let _ = searcher.search_path(matcher, entry.path(), &mut sink);
            if sink.found
                && let Ok(mut state) = collector_ref.lock()
            {
                state.insert(relative, 1, util::relative_display(directory, entry.path()));
            }
            WalkState::Continue
        })
    });

    let Ok(state) = collector.into_inner() else {
        return empty_outcome(OutputMode::FilesWithMatches);
    };
    let mut matched_files = Vec::new();
    let mut truncated = state.saw_overflow;
    for (seen_files, (_, (_, display))) in state.entries.into_iter().enumerate() {
        if seen_files >= options.offset {
            if matched_files.len() >= options.limit {
                truncated = true;
                break;
            }
            matched_files.push(display);
        }
    }
    SearchOutcome::Files {
        files: matched_files,
        truncated,
    }
}

fn search_count_parallel(
    matcher: &grep_regex::RegexMatcher,
    root: &Path,
    directory: &Path,
    include: Option<&util::PathGlob>,
    exclude: Option<&util::PathGlob>,
    options: &SearchOptions<'_>,
    need_total: usize,
) -> SearchOutcome {
    let collector = Mutex::new(PrefixCollector::<FileCount>::new(need_total));
    let collector_ref = &collector;
    let cancel = options.cancel;
    build_walker(root, options).build_parallel().run(|| {
        let mut searcher = build_searcher(0, 0, false);
        Box::new(move |entry| {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return WalkState::Quit;
            }
            let Ok(entry) = entry else {
                return WalkState::Continue;
            };
            let Some(relative) = should_search_entry(&entry, root, include, exclude) else {
                return WalkState::Continue;
            };
            if collector_ref
                .lock()
                .is_ok_and(|state| state.is_past_cutoff(&relative))
            {
                return WalkState::Continue;
            }
            let mut sink = MatchCountSink { count: 0, cancel };
            let _ = searcher.search_path(matcher, entry.path(), &mut sink);
            if sink.count > 0
                && let Ok(mut state) = collector_ref.lock()
            {
                state.insert(
                    relative,
                    1,
                    FileCount {
                        path: util::relative_display(directory, entry.path()),
                        count: sink.count,
                    },
                );
            }
            WalkState::Continue
        })
    });

    let Ok(state) = collector.into_inner() else {
        return empty_outcome(OutputMode::Count);
    };
    let mut counts = Vec::new();
    let mut total_matches = 0usize;
    let mut truncated = state.saw_overflow;
    for (seen_files, (_, (_, file_count))) in state.entries.into_iter().enumerate() {
        if seen_files >= options.offset {
            if counts.len() >= options.limit {
                truncated = true;
                break;
            }
            total_matches += file_count.count;
            counts.push(file_count);
        }
    }
    SearchOutcome::Counts {
        files: counts,
        total_matches,
        truncated,
    }
}

fn search_content_parallel(
    matcher: &grep_regex::RegexMatcher,
    root: &Path,
    directory: &Path,
    include: Option<&util::PathGlob>,
    exclude: Option<&util::PathGlob>,
    options: &SearchOptions<'_>,
    need_total: usize,
) -> SearchOutcome {
    let collector = Mutex::new(PrefixCollector::<FileContentResult>::new(need_total));
    let collector_ref = &collector;
    let cancel = options.cancel;
    let after = options.after;
    build_walker(root, options).build_parallel().run(|| {
        let mut searcher = build_searcher(options.before, after, true);
        Box::new(move |entry| {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return WalkState::Quit;
            }
            let Ok(entry) = entry else {
                return WalkState::Continue;
            };
            let Some(relative) = should_search_entry(&entry, root, include, exclude) else {
                return WalkState::Continue;
            };
            if collector_ref
                .lock()
                .is_ok_and(|state| state.is_past_cutoff(&relative))
            {
                return WalkState::Continue;
            }
            let mut sink = FileContentSink {
                max_matches: need_total,
                after,
                last_kept_line: None,
                match_count: 0,
                file_truncated: false,
                hits: Vec::new(),
                pending_before: Vec::new(),
                need_break: false,
                cancel,
            };
            let _ = searcher.search_path(matcher, entry.path(), &mut sink);
            if sink.match_count > 0
                && let Ok(mut state) = collector_ref.lock()
            {
                state.insert(
                    relative,
                    sink.match_count,
                    FileContentResult {
                        display: util::relative_display(directory, entry.path()),
                        hits: sink.hits,
                        file_truncated: sink.file_truncated,
                    },
                );
            }
            WalkState::Continue
        })
    });

    let Ok(state) = collector.into_inner() else {
        return empty_outcome(OutputMode::Content);
    };
    let mut hits = Vec::new();
    let mut global_seen = 0usize;
    let mut kept_matches = 0usize;
    let mut truncated = state.saw_overflow;
    let end_exclusive = options.offset.saturating_add(options.limit);

    for (_, (_, file)) in state.entries {
        if kept_matches >= options.limit {
            truncated = true;
            break;
        }
        let base_offset = global_seen;
        let mut last_kept_line: Option<u64> = None;
        let mut file_hit_truncated = false;
        let mut emitted_in_file = false;
        for raw in file.hits {
            let global_owner = base_offset.saturating_add(raw.owner_match);
            if raw.is_context {
                if global_owner < options.offset {
                    continue;
                }
                if file_hit_truncated {
                    if let Some(last) = last_kept_line
                        && options.after > 0
                        && raw.line <= last.saturating_add(options.after as u64)
                    {
                        hits.push(Hit {
                            path: file.display.clone(),
                            line: raw.line,
                            text: raw.text,
                            is_context: true,
                            break_before: emitted_in_file && raw.break_before,
                        });
                        emitted_in_file = true;
                    }
                    continue;
                }
                if global_owner < end_exclusive {
                    hits.push(Hit {
                        path: file.display.clone(),
                        line: raw.line,
                        text: raw.text,
                        is_context: true,
                        break_before: emitted_in_file && raw.break_before,
                    });
                    emitted_in_file = true;
                }
            } else {
                let idx = global_seen;
                if idx >= options.offset && kept_matches >= options.limit {
                    file_hit_truncated = true;
                    truncated = true;
                    if let Some(last) = last_kept_line
                        && options.after > 0
                        && raw.line <= last.saturating_add(options.after as u64)
                    {
                        hits.push(Hit {
                            path: file.display.clone(),
                            line: raw.line,
                            text: raw.text,
                            is_context: true,
                            break_before: false,
                        });
                        emitted_in_file = true;
                    }
                    continue;
                }
                global_seen += 1;
                if idx >= options.offset {
                    kept_matches += 1;
                    last_kept_line = Some(raw.line);
                    hits.push(Hit {
                        path: file.display.clone(),
                        line: raw.line,
                        text: raw.text,
                        is_context: false,
                        break_before: emitted_in_file && raw.break_before,
                    });
                    emitted_in_file = true;
                }
            }
        }
        if file.file_truncated && kept_matches >= options.limit {
            truncated = true;
        }
    }
    SearchOutcome::Content {
        hits,
        match_count: kept_matches,
        truncated,
    }
}

fn clamp_bytes(raw: &[u8]) -> String {
    let trimmed = raw.strip_suffix(b"\n").unwrap_or(raw);
    let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
    clamp_line(&String::from_utf8_lossy(trimmed))
}

fn clamp_line(line: &str) -> String {
    if line.len() > MAX_LINE_CHARS && line.chars().count() > MAX_LINE_CHARS {
        let head: String = line.chars().take(MAX_LINE_CHARS).collect();
        format!("{head}...")
    } else {
        line.to_string()
    }
}
