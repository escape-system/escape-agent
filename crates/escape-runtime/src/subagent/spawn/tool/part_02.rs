
async fn check_duplicate_retry_spawn(
    runtime: &Runtime,
    owner: &str,
    description: &str,
) -> Result<(), ToolError> {
    let store = &runtime.inner.config.store;
    let mut children = store.children(owner).await.unwrap_or_default();
    if let Ok(peers) = store.peers(owner).await {
        for peer in peers {
            if !children.iter().any(|c| c.id == peer.id) {
                children.push(peer);
            }
        }
    }
    if let Ok(Some(owner_node)) = store.session_node(owner).await
        && let Ok(rows) = store.session_tree(&owner_node.root_id, 512).await
    {
        for row in rows {
            if row.id == owner || children.iter().any(|c| c.id == row.id) {
                continue;
            }
            let coordinated = if row.coordinator_id.as_deref() == Some(owner) {
                true
            } else {
                row.coordinator_id.is_none()
                    && store
                        .get_session(&row.id)
                        .await
                        .ok()
                        .flatten()
                        .and_then(|s| {
                            s.pointer("/metadata/coordinatorID")
                                .and_then(Value::as_str)
                                .map(|coord| coord == owner)
                        })
                        == Some(true)
            };
            if coordinated {
                children.push(row);
            }
        }
    }
    if children.is_empty() {
        return Ok(());
    }
    let (base_desc, is_retry_label) = normalize_retry_title(description);
    if base_desc.is_empty() {
        return Ok(());
    }
    for child in children.into_iter().rev() {
        if matches!(child.status.as_str(), "archived" | "busy") {
            continue;
        }
        let Ok(Some(session)) = store.get_session(&child.id).await else {
            continue;
        };
        let Some(title) = session
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
        else {
            continue;
        };
        let (child_base, _) = normalize_retry_title(title);
        if child_base.is_empty() {
            continue;
        }
        let is_failed_or_interrupted = matches!(child.status.as_str(), "failed" | "interrupted");
        let exact_match = child_base == base_desc;
        let retry_match =
            is_retry_label && (exact_match || titles_overlap(&child_base, &base_desc));
        if (is_failed_or_interrupted && exact_match) || retry_match {
            let status = child.status;
            return Err(ToolError::new(format!(
                "DuplicateSpawnError: found existing {status} subagent `{}` (\"{title}\") matching \"{description}\". Resume it with `subagent(sessionID=\"{}\", prompt=\"...\", background=true)` to preserve prior context and file reads, or inspect its report via `digest(session_id=\"{}\")`. Pass `force_new: true` only if you intentionally need a blank-slate session.",
                child.id, child.id, child.id
            ))
            .with_metadata(json!({
                "reason": "duplicate_subagent_spawn",
                "resumableSessionID": child.id,
                "status": status,
            })));
        }
    }
    Ok(())
}

fn normalize_retry_title(raw: &str) -> (String, bool) {
    let mut text = raw.trim().to_ascii_lowercase();
    let mut retry_marker = false;
    for suffix in [
        "(retry)",
        "[retry]",
        "- retry",
        ": retry",
        " retry",
        "(resume)",
        "[resume]",
        "(devam)",
        "(tekrar)",
        "yeniden dene",
        "yeniden ilet",
        "raporunu yeniden ilet",
        "resend report",
    ] {
        if let Some(stripped) = text.strip_suffix(suffix) {
            retry_marker = true;
            text = stripped.trim_end().to_owned();
        }
    }
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (normalized, retry_marker)
}

fn titles_overlap(existing: &str, requested: &str) -> bool {
    let prefix = requested
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    if prefix.len() < 4 {
        return false;
    }
    if existing == requested || existing.contains(requested) {
        return true;
    }
    existing.strip_prefix(&prefix).is_some_and(|rest| {
        rest.is_empty()
            || rest
                .chars()
                .next()
                .is_some_and(|ch| !ch.is_ascii_alphanumeric())
    })
}

#[cfg(test)]
mod tests {
    use super::{normalize_retry_title, titles_overlap};

    #[test]
    fn retry_title_normalization_catches_retry_and_resend_variants() {
        let (base, marked) = normalize_retry_title("Faz 0: ince ayar + düzeltmeler (retry)");
        assert!(marked);
        assert_eq!(base, "faz 0: ince ayar + düzeltmeler");

        let (plain, plain_marked) = normalize_retry_title("Faz 0: ince ayar + düzeltmeler");
        assert!(!plain_marked);
        assert_eq!(plain, base);

        let (resend, resend_marked) = normalize_retry_title("Dalga 4 raporunu yeniden ilet");
        assert!(resend_marked);
        assert!(titles_overlap(
            "dalga 4: directx3.0/enb derin analiz",
            &resend
        ));
        assert!(!titles_overlap("dalga 40: unrelated", &resend));
        assert!(!titles_overlap("dalga 3: nextgen effects analiz", &resend));
    }
}
