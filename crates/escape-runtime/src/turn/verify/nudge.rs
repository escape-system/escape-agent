use std::fmt::Write as _;

/// Formats the synthetic follow-up verification prompt enriched with graph radar
/// intelligence (targeted tests, forgotten co-change partners, quality regressions).
#[allow(dead_code)]
#[must_use]
pub fn build_verification_nudge_with_radar(
    changed_paths: &[String],
    radar: Option<&escape_tools::code_map::EditRadarReport>,
) -> String {
    render_nudge(changed_paths, radar, None, &[], &[], true)
}

/// Formats a verification nudge naming the repository root and any failed
/// verification signatures that block the current snapshot.
#[allow(dead_code)]
#[must_use]
pub fn build_repo_verification_nudge(
    repo_root: &str,
    changed_paths: &[String],
    failed_verifications: &[String],
    radar: Option<&escape_tools::code_map::EditRadarReport>,
) -> String {
    render_nudge(
        changed_paths,
        radar,
        Some(repo_root),
        failed_verifications,
        &[],
        true,
    )
}

/// Formats a verification nudge naming the repository root, hard failures,
/// and degraded verifications (never treated as passed).
#[allow(dead_code)]
#[must_use]
pub fn build_repo_verification_nudge_with_degraded(
    repo_root: &str,
    changed_paths: &[String],
    failed_verifications: &[String],
    degraded_verifications: &[String],
    radar: Option<&escape_tools::code_map::EditRadarReport>,
) -> String {
    build_repo_verification_nudge_for_owner(
        repo_root,
        changed_paths,
        failed_verifications,
        degraded_verifications,
        radar,
        true,
    )
}

/// Formats a verification nudge whose ownership phrasing reflects whether the
/// current session edited the unverified files or another session in its tree did.
#[must_use]
pub fn build_repo_verification_nudge_for_owner(
    repo_root: &str,
    changed_paths: &[String],
    failed_verifications: &[String],
    degraded_verifications: &[String],
    radar: Option<&escape_tools::code_map::EditRadarReport>,
    edited_by_self: bool,
) -> String {
    render_nudge(
        changed_paths,
        radar,
        Some(repo_root),
        failed_verifications,
        degraded_verifications,
        edited_by_self,
    )
}

fn render_nudge(
    changed_paths: &[String],
    radar: Option<&escape_tools::code_map::EditRadarReport>,
    repo_root: Option<&str>,
    failed_verifications: &[String],
    degraded_verifications: &[String],
    edited_by_self: bool,
) -> String {
    let mut files_list = String::new();
    for path in changed_paths.iter().take(5) {
        let _ = writeln!(files_list, "- `{path}`");
    }
    if changed_paths.len() > 5 {
        let _ = writeln!(files_list, "- ... (and {} more)", changed_paths.len() - 5);
    }
    if let Some(root) = repo_root {
        let _ = writeln!(files_list, "\nRepository root: `{root}`");
    }
    if !failed_verifications.is_empty() {
        let _ = writeln!(
            files_list,
            "Blocking failed verification(s): {}",
            failed_verifications.join("; ")
        );
    }
    if !degraded_verifications.is_empty() {
        let _ = writeln!(
            files_list,
            "Degraded verification(s) (not treated as passed; optional verifiers skipped or unavailable): {}",
            degraded_verifications.join("; ")
        );
    }

    let mut extra = String::new();
    if let Some(report) = radar.filter(|r| r.is_actionable()) {
        if !report.suggested_tests.is_empty() {
            let _ = writeln!(
                extra,
                "\nTarget tests to run:\n- {}",
                report.suggested_tests.join("\n- ")
            );
        }
        if !report.forgotten_partners.is_empty() {
            let _ = writeln!(
                extra,
                "\nPotentially forgotten co-change files (verify whether updates are needed):\n- {}",
                report.forgotten_partners.join("\n- ")
            );
        }
        if !report.contract_warnings.is_empty() {
            let _ = writeln!(
                extra,
                "\nContract / invariant warnings:\n- {}",
                report.contract_warnings.join("\n- ")
            );
        }
        if !report.regressions.is_empty() {
            let _ = writeln!(
                extra,
                "\nQuality delta warnings:\n- {}",
                report.regressions.join("\n- ")
            );
        }
    }

    let lead = if edited_by_self {
        "Code files edited by this session do not have fresh passing verification evidence yet."
    } else {
        "Code files edited by another session in this session tree do not have fresh passing verification evidence yet."
    };
    format!(
        "[System: {lead}\n\
         \n\
         Changed code files:\n\
         {files_list}{extra}\n\
         Run the relevant verification command now (e.g. `cargo test`, `cargo check`, `npm test`, `pytest`), read any failure, repair the code, and summarize what passed. If verification is not possible, explain the concrete blocker instead of claiming the work is fully verified.]"
    )
}
