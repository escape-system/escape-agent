use std::fmt::Write as _;

use escape_observer::GoalSnapshot;

/// Render the cache-stable `<goal>` block shown to the model.
///
/// The block contains no clocks or session ids, so it changes only when the
/// goal row does. Criteria are marked done in order; evidence ids are opaque
/// handles listed once on a separate `Evidence:` line rather than attributed
/// per criterion.
#[must_use]
pub fn render_goal(snapshot: &GoalSnapshot) -> String {
    let mut out = String::with_capacity(256);
    let _ = writeln!(
        out,
        "<goal id=\"{}\" status=\"{}\" round=\"{}\">",
        escape_attr(&snapshot.id),
        snapshot.status.as_str(),
        snapshot.rounds
    );
    let _ = writeln!(out, "Objective: {}", snapshot.objective);
    out.push_str("Criteria:\n");
    if snapshot.criteria.is_empty() {
        out.push_str("1. (none declared)\n");
    } else {
        let done = usize::try_from(snapshot.done).unwrap_or(usize::MAX);
        for (index, criterion) in snapshot.criteria.iter().enumerate() {
            let marker = if index < done { "[done]" } else { "[open]" };
            let _ = writeln!(out, "{}. {} {marker}", index + 1, criterion);
        }
    }
    if !snapshot.evidence.is_empty() {
        let _ = writeln!(out, "Evidence: {}", snapshot.evidence.join(", "));
    }
    let next = snapshot
        .criteria
        .iter()
        .enumerate()
        .find(|(index, _)| *index >= usize::try_from(snapshot.done).unwrap_or(usize::MAX))
        .map(|(_, criterion)| criterion.as_str());
    let next = next.unwrap_or(if snapshot.status.is_terminal() {
        "none"
    } else {
        "awaiting the observer verdict"
    });
    let _ = writeln!(out, "Next: {next}");
    out.push_str("</goal>");
    out
}

fn escape_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
