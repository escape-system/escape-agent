use std::fmt::Write as _;

/// Formats the synthetic follow-up verification prompt enriched with graph radar
/// intelligence (targeted tests, forgotten co-change partners, quality regressions).
#[must_use]
pub fn build_verification_nudge_with_radar(
    changed_paths: &[String],
    radar: Option<&oc_tools::code_map::EditRadarReport>,
) -> String {
    let mut files_list = String::new();
    for path in changed_paths.iter().take(5) {
        let _ = writeln!(files_list, "- `{path}`");
    }
    if changed_paths.len() > 5 {
        let _ = writeln!(files_list, "- ... (and {} more)", changed_paths.len() - 5);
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

    format!(
        "[System: You edited code in this turn, but the workspace does not have fresh passing verification evidence yet.\n\
         \n\
         Changed code files:\n\
         {files_list}{extra}\n\
         Run the relevant verification command now (e.g. `cargo test`, `cargo check`, `npm test`, `pytest`), read any failure, repair the code, and summarize what passed. If verification is not possible, explain the concrete blocker instead of claiming the work is fully verified.]"
    )
}
