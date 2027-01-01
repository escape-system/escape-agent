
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
