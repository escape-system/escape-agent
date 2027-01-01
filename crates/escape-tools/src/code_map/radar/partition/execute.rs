
/// Variant of [`partition_task`] honoring an explicit [`PrecisionMode`].
pub async fn partition_task_with_precision(
    ctx: &ToolContext,
    target_path: &Path,
    task: &str,
    partitions: usize,
    budget_tokens: usize,
    precision: PrecisionMode,
) -> Result<PartitionedTask, ToolError> {
    let binary = require_ripwire_binary(ctx, "pack_task").await?;
    partition_task_with_binary(
        &binary,
        ctx,
        target_path,
        task,
        partitions,
        budget_tokens,
        precision,
    )
    .await
}

async fn partition_task_with_binary(
    binary: &Path,
    ctx: &ToolContext,
    target_path: &Path,
    task: &str,
    partitions: usize,
    budget_tokens: usize,
    precision: PrecisionMode,
) -> Result<PartitionedTask, ToolError> {
    let count = partitions.clamp(2, 16);
    let root = tree_root_for(ctx, target_path);
    let canonical = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let condensed = condense_partition_task(task);
    let key = PartitionCacheKey {
        root: canonical,
        task: condensed.clone(),
        partitions: count,
    };
    let cancel = ctx.cancel.clone().unwrap_or_default();

    loop {
        if cancel.is_cancelled() {
            return Err(ToolError::new("Tool execution cancelled"));
        }
        if let Some(cached) = get_cached_partition(&key) {
            return Ok(cached);
        }

        let maybe_follower = {
            let mut map = in_flight_partitions()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = map.get(&key) {
                Ok(Arc::clone(existing))
            } else {
                let slot = Arc::new(InFlightPartition::new());
                map.insert(key.clone(), Arc::clone(&slot));
                Err(slot)
            }
        };

        match maybe_follower {
            Ok(slot) => {
                // Register waiter BEFORE checking outcome so no notification can be missed.
                let notified = slot.notify.notified();
                if let Some(outcome) = slot.take_outcome() {
                    match outcome {
                        FlightOutcome::Ready(res) => return res,
                        FlightOutcome::LeaderCancelled => continue,
                    }
                }
                tokio::select! {
                    () = cancel.cancelled() => {
                        return Err(ToolError::new("Tool execution cancelled"));
                    }
                    () = notified => {}
                }
                if let Some(FlightOutcome::Ready(res)) = slot.take_outcome() {
                    return res;
                }
            }
            Err(slot) => {
                let guard = InFlightLeaderGuard {
                    key: key.clone(),
                    slot,
                    disarmed: false,
                };
                let result = execute_partition_rpc(
                    binary,
                    &root,
                    &condensed,
                    count,
                    budget_tokens.max(300),
                    precision,
                    &cancel,
                )
                .await;
                match result {
                    Ok(parsed) => {
                        put_cached_partition(key, parsed.clone());
                        guard.complete(FlightOutcome::Ready(Ok(parsed.clone())));
                        return Ok(parsed);
                    }
                    Err(err) if cancel.is_cancelled() => {
                        guard.complete(FlightOutcome::LeaderCancelled);
                        return Err(err);
                    }
                    Err(err) => {
                        guard.complete(FlightOutcome::Ready(Err(err.clone())));
                        return Err(err);
                    }
                }
            }
        }
    }
}

async fn execute_partition_rpc(
    binary: &Path,
    root: &Path,
    condensed_task: &str,
    count: usize,
    budget: usize,
    precision: PrecisionMode,
    cancel: &CancellationToken,
) -> Result<PartitionedTask, ToolError> {
    let scip = scip_for_mode(root, precision);
    let warm_timeout = configured_ripwire_timeout();
    let cold_timeout = configured_ripwire_cold_timeout();

    match call_mcp_tool_with_timeouts(
        binary,
        root,
        scip.as_deref(),
        cancel,
        warm_timeout,
        cold_timeout,
        "explore",
        &json!({
            "path": root,
            "task": condensed_task,
            "partition": count,
            "budget_tokens": budget,
        }),
    )
    .await
    {
        Ok(out) => {
            let cleaned = compact_ripwire_cli_output(&out.text);
            parse_ripwire_partitions(&cleaned, count).ok_or_else(|| {
                ripwire_failure_error(
                    "pack_task",
                    Some("ripwire explore did not return partition bundles".to_owned()),
                    trimmed_stderr(&out.stderr),
                )
            })
        }
        Err(McpCallError::Timeout { timeout, cold }) => {
            Err(timeout_error_with_phase("pack_task", timeout, cold))
        }
        Err(McpCallError::Cancelled) => Err(ToolError::new("Tool execution cancelled")),
        Err(McpCallError::CliOnly { stderr } | McpCallError::Io { stderr, .. }) => {
            execute_partition_cli_fallback(
                binary,
                root,
                scip.as_deref(),
                condensed_task,
                count,
                budget,
                cold_timeout,
                cancel,
                &stderr,
            )
            .await
        }
        Err(McpCallError::Tool { message, stderr }) => Err(ripwire_failure_error(
            "pack_task",
            Some(format!("ripwire explore failed: {message}")),
            trimmed_stderr(&stderr),
        )),
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_partition_cli_fallback(
    binary: &Path,
    root: &Path,
    scip_path: Option<&Path>,
    condensed_task: &str,
    count: usize,
    budget: usize,
    timeout: Duration,
    cancel: &CancellationToken,
    mcp_stderr: &[u8],
) -> Result<PartitionedTask, ToolError> {
    let mut args = vec![OsString::from(root.as_os_str())];
    for exclude in discover_asset_bundle_excludes(root) {
        args.push(OsString::from(format!("--exclude={exclude}")));
    }
    if let Some(scip) = scip_path {
        args.push(OsString::from(format!("--scip={}", scip.display())));
    }
    args.push(OsString::from(format!("--pack-task={condensed_task}")));
    args.push(OsString::from(format!("--partition={count}")));
    args.push(OsString::from(format!("--token-budget={budget}")));

    match run_ripwire_args_with_timeout_cancellable(binary, &args, &[], timeout, Some(cancel)).await
    {
        Ok(run) => {
            let cleaned = compact_ripwire_cli_output(&run.stdout);
            parse_ripwire_partitions(&cleaned, count).ok_or_else(|| {
                ripwire_failure_error(
                    "pack_task",
                    Some(
                        "ripwire --pack-task --partition did not return partition bundles"
                            .to_owned(),
                    ),
                    trimmed_stderr(&run.stderr).or_else(|| trimmed_stderr(mcp_stderr)),
                )
            })
        }
        Err(RipwireFailure::Timeout { timeout }) => {
            Err(timeout_error_with_phase("pack_task", timeout, true))
        }
        Err(RipwireFailure::Spawn { message }) => {
            if cancel.is_cancelled() {
                Err(ToolError::new("Tool execution cancelled"))
            } else {
                Err(ripwire_failure_error(
                    "pack_task",
                    Some(message),
                    trimmed_stderr(mcp_stderr),
                ))
            }
        }
        Err(RipwireFailure::Exit { code, stderr }) => Err(ripwire_failure_error(
            "pack_task",
            Some(format!(
                "ripwire --pack-task --partition exited with status {}",
                code.map_or_else(|| "signal".to_owned(), |c| c.to_string())
            )),
            trimmed_stderr(&stderr).or_else(|| trimmed_stderr(mcp_stderr)),
        )),
    }
}

fn parse_ripwire_partitions(xml: &str, requested: usize) -> Option<PartitionedTask> {
    let mut shared_core = String::new();
    let mut slices = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel_start) = xml[cursor..].find("<bundle ") {
        let start = cursor + rel_start;
        let Some(rel_tag_end) = xml[start..].find('>') else {
            break;
        };
        let open_tag = &xml[start..=(start + rel_tag_end)];
        let after_open = start + rel_tag_end + 1;
        let Some(rel_close) = xml[after_open..].find("</bundle>") else {
            break;
        };
        let inner = &xml[after_open..after_open + rel_close];
        cursor = after_open + rel_close + "</bundle>".len();

        let role = extract_xml_attr(open_tag, "role").unwrap_or("");
        if role == "core" {
            shared_core = inner.trim().to_string();
        } else if role == "partition" {
            let idx = extract_xml_attr(open_tag, "i")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(slices.len());
            let (files, symbols) = extract_bundle_files_and_symbols(inner);
            slices.push(PartitionSlice {
                index: idx,
                files,
                symbols,
                text: inner.trim().to_string(),
            });
        }
    }

    if slices.is_empty() {
        // On small repositories `ripwire 0.6.8` emits a valid `<ctx-partitions`
        // envelope with `partitions="0"` and places every discovered symbol in
        // `<bundle role="core">`. Split those ripwire-returned entries cleanly
        // so parallel callers still receive disjoint slices without a native
        // fallback index.
        if xml.contains("<ctx-partitions") && !shared_core.is_empty() {
            slices = split_core_bundle(&shared_core, requested);
        } else {
            return None;
        }
    }
    slices.sort_by_key(|s| s.index);
    if slices.len() > requested {
        slices.truncate(requested);
    }
    Some(PartitionedTask {
        shared_core,
        slices,
        raw_text: xml.to_string(),
        engine: "ripwire".to_string(),
    })
}

fn split_core_bundle(shared_core: &str, requested: usize) -> Vec<PartitionSlice> {
    let (files, symbols) = extract_bundle_files_and_symbols(shared_core);
    let count = requested.max(1);
    let mut bucket_files: Vec<Vec<String>> = vec![Vec::new(); count];
    let mut bucket_symbols: Vec<Vec<String>> = vec![Vec::new(); count];
    for (i, file) in files.iter().enumerate() {
        bucket_files[i % count].push(file.clone());
    }
    for (i, sym) in symbols.iter().enumerate() {
        bucket_symbols[i % count].push(sym.clone());
    }
    let core_snippet = shared_core.trim();
    (0..count)
        .map(|index| {
            let assigned_files = std::mem::take(&mut bucket_files[index]);
            let assigned_symbols = std::mem::take(&mut bucket_symbols[index]);
            let text = if assigned_files.is_empty() && assigned_symbols.is_empty() {
                core_snippet.to_string()
            } else {
                format!(
                    "files: {}\nsymbols: {}",
                    if assigned_files.is_empty() {
                        "(shared)".to_string()
                    } else {
                        assigned_files.join(", ")
                    },
                    if assigned_symbols.is_empty() {
                        "(none)".to_string()
                    } else {
                        assigned_symbols.join(", ")
                    }
                )
            };
            PartitionSlice {
                index,
                files: assigned_files,
                symbols: assigned_symbols,
                text,
            }
        })
        .collect()
}

fn extract_bundle_files_and_symbols(inner: &str) -> (Vec<String>, Vec<String>) {
    let mut files = BTreeSet::new();
    let mut symbols = Vec::new();
    let mut seen_syms = BTreeSet::new();
    for tag_name in ["<d ", "<f ", "<c "] {
        let mut rest = inner;
        while let Some(pos) = rest.find(tag_name) {
            rest = &rest[pos..];
            let Some(end) = rest.find('>') else {
                break;
            };
            let tag = &rest[..=end];
            rest = &rest[end + 1..];
            if let Some(p) = extract_xml_attr(tag, "p") {
                let file = p.rsplit_once(':').map_or(p, |(f, _)| f);
                if !file.is_empty() {
                    files.insert(file.to_string());
                }
            }
            if let Some(n) = extract_xml_attr(tag, "n")
                && seen_syms.insert(n.to_string())
            {
                symbols.push(n.to_string());
            }
        }
    }
    (files.into_iter().collect(), symbols)
}
