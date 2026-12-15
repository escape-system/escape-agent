//! Canonical built-in agent definitions.

use std::path::Path;

use super::prompts::{
    PROMPT_ARCHITECT, PROMPT_DOCS, PROMPT_ENGINEER, PROMPT_EXPLORE, PROMPT_FOREMAN, PROMPT_HEAVY,
    PROMPT_ORGANIZER, PROMPT_REVIEW, PROMPT_SUMMARY, PROMPT_TITLE, PROMPT_UI,
};
use super::{AgentState, allow, ask, deny, push_shell_search_denies};

/// The thirteen built-in agents in their canonical order.
///
/// `engineer`, `architect`, `review`, `general`, `explore`, `ui`, `docs`,
/// `organizer`, `foreman`, `heavy`, then the hidden system agents `compaction`,
/// `title`, `summary`.
#[must_use]
pub(crate) fn builtins(home: &Path) -> Vec<AgentState> {
    let _ = home;

    let mut engineer = AgentState::new("engineer", "Engineer", "primary");
    engineer.description = Some(
        "The default implementation agent. Plans, implements, tests, and verifies changes across the workspace.".to_owned(),
    );
    engineer.system = Some(PROMPT_ENGINEER.to_owned());
    engineer.permissions.push(allow("question", "*"));

    let mut architect = AgentState::new("architect", "Architect", "primary");
    architect.description = Some(
        "Docs-first design agent. Writes plans and design notes under docs/ and does not edit code.".to_owned(),
    );
    architect.system = Some(PROMPT_ARCHITECT.to_owned());
    architect.permissions.push(allow("question", "*"));
    architect.permissions.push(deny("edit", "*"));
    architect.permissions.push(deny("write", "*"));
    architect.permissions.push(deny("patch", "*"));
    architect.permissions.push(allow("edit", "docs/**"));
    architect.permissions.push(allow("write", "docs/**"));
    architect.permissions.push(allow("patch", "docs/**"));

    let mut review = AgentState::new("review", "Review", "primary");
    review.description = Some(
        "Read-only review agent. Inspects diffs, runs verification gates, and checks invariants without editing files.".to_owned(),
    );
    review.system = Some(PROMPT_REVIEW.to_owned());
    review.permissions.push(allow("question", "*"));
    review.permissions.push(deny("edit", "*"));
    review.permissions.push(deny("write", "*"));
    review.permissions.push(deny("patch", "*"));

    let mut general = AgentState::new("general", "General", "subagent");
    general.description = Some(
        "General-purpose agent for researching complex questions and executing multi-step tasks. Use this agent to execute multiple units of work in parallel.".to_owned(),
    );
    general.permissions.push(deny("question", "*"));

    let mut explore = AgentState::new("explore", "Explore", "subagent");
    explore.description = Some(
        "Fast agent specialized for exploring codebases. Use this when you need to quickly find files by patterns, search code for keywords, or answer questions about the codebase.".to_owned(),
    );
    explore.system = Some(PROMPT_EXPLORE.to_owned());
    explore.permissions.push(deny("*", "*"));
    explore.permissions.push(allow("shell", "*"));
    push_shell_search_denies(&mut explore.permissions);
    explore.permissions.push(allow("grep", "*"));
    explore.permissions.push(allow("glob", "*"));
    explore.permissions.push(allow("webfetch", "*"));
    explore.permissions.push(allow("websearch", "*"));
    explore.permissions.push(allow("read", "*"));
    explore.permissions.push(allow("code_intel", "*"));
    explore.permissions.push(allow("key_health", "*"));
    explore.permissions.push(allow("box:read", "*"));
    explore.permissions.push(allow("skill", "*"));
    explore.permissions.push(ask("read", "*.env"));
    explore.permissions.push(ask("read", "*.env.*"));
    explore.permissions.push(allow("read", "*.env.example"));
    explore.permissions.push(deny("subagent", "*"));
    explore.permissions.push(allow("external_directory", "*"));

    let mut ui = AgentState::new("ui", "UI", "subagent");
    ui.description = Some(
        "Frontend UI agent. Owns ui/** and web/**, keeping pickers and live views synchronized with server state."
            .to_owned(),
    );
    ui.system = Some(PROMPT_UI.to_owned());
    ui.permissions.push(allow("question", "*"));
    ui.permissions.push(deny("edit", "*"));
    ui.permissions.push(deny("write", "*"));
    ui.permissions.push(deny("patch", "*"));
    for resource in ["ui/**", "web/**"] {
        ui.permissions.push(allow("edit", resource));
        ui.permissions.push(allow("write", resource));
        ui.permissions.push(allow("patch", resource));
    }

    let mut docs = AgentState::new("docs", "Docs", "subagent");
    docs.description = Some(
        "Documentation owner. Writes docs/**, README.md and AGENTS.md and never edits code."
            .to_owned(),
    );
    docs.system = Some(PROMPT_DOCS.to_owned());
    docs.permissions.push(allow("question", "*"));
    docs.permissions.push(deny("edit", "*"));
    docs.permissions.push(deny("write", "*"));
    docs.permissions.push(deny("patch", "*"));
    for resource in ["docs/**", "README.md", "AGENTS.md"] {
        docs.permissions.push(allow("edit", resource));
        docs.permissions.push(allow("write", resource));
        docs.permissions.push(allow("patch", resource));
    }

    let mut organizer = AgentState::new("organizer", "Organizer", "subagent");
    organizer.description = Some(
        "Persistent peer broker (`role: coordinator`). Sits beside the main session (`peerID`), inspects `key_health(include_models=true)`, spawns worker and `foreman` subagents directly onto the main session while handling completions/retries/`roster`, and reports one synthesis back."
            .to_owned(),
    );
    organizer.system = Some(PROMPT_ORGANIZER.to_owned());
    for action in [
        "question", "edit", "write", "patch", "shell", "bash", "job", "lane",
    ] {
        organizer.permissions.push(deny(action, "*"));
    }
    for action in ["status", "wait"] {
        organizer.permissions.push(allow("job", action));
        organizer.permissions.push(allow("lane", action));
    }

    let mut foreman = AgentState::new("foreman", "Foreman", "subagent");
    foreman.description = Some(
        "Persistent LLM conveyor-belt supervisor (`role: coordinator`). Manages the `job` belt (status/queue/schedule/hold/release/merge/split/order/cancel/restart), serializes verification gates without modifying source files, and notifies requesters on completion."
            .to_owned(),
    );
    foreman.system = Some(PROMPT_FOREMAN.to_owned());
    foreman.steps = Some(120);
    for action in ["question", "edit", "write", "patch"] {
        foreman.permissions.push(deny(action, "*"));
    }
    foreman.permissions.push(allow("external_directory", "*"));

    let mut heavy = AgentState::new("heavy", "Heavy", "subagent");
    heavy.description = Some(
        "Deep whole-file worker specialist (`whole: true` reads by default, 120-step budget). Dispatched by `organizer` (or for focused single-scope deep analysis/edits); not a substitute for `organizer` on multi-worker tasks."
            .to_owned(),
    );
    heavy.system = Some(PROMPT_HEAVY.to_owned());
    heavy.steps = Some(120);
    heavy.permissions.push(deny("question", "*"));
    heavy.permissions.push(allow("external_directory", "*"));
    push_shell_search_denies(&mut heavy.permissions);

    let mut compaction = AgentState::new("compaction", "Compaction", "primary");
    compaction.hidden = true;
    compaction.permissions.push(deny("*", "*"));

    let mut title = AgentState::new("title", "Title", "primary");
    title.hidden = true;
    title.system = Some(PROMPT_TITLE.to_owned());
    title.permissions.push(deny("*", "*"));

    let mut summary = AgentState::new("summary", "Summary", "primary");
    summary.hidden = true;
    summary.system = Some(PROMPT_SUMMARY.to_owned());
    summary.permissions.push(deny("*", "*"));

    vec![
        engineer, architect, review, general, explore, ui, docs, organizer, foreman, heavy,
        compaction, title, summary,
    ]
}
