use std::fmt::Write as _;
use std::path::Path;

use escape_config::{ConfigService, Effect};
use serde_json::Value;

use crate::instructions::{InstructionSource, SourceKind};

/// The per-request builtin sources: today's date and a compact `<env>` block.
///
/// Slash commands, skills and discovery files are separate sources; the
/// builtins are always present so the prefix never starts empty.
#[must_use]
pub fn builtin_sources(directory: &str) -> Vec<InstructionSource> {
    vec![
        InstructionSource::new(
            SourceKind::Builtins,
            "date",
            format!("Today's date is {} (UTC).", utc_date()),
        ),
        InstructionSource::new(
            SourceKind::Builtins,
            "env",
            format!(
                "<env>\nWorking directory: {directory}\nPlatform: {} ({})\n</env>",
                std::env::consts::OS,
                std::env::consts::ARCH,
            ),
        ),
    ]
}

/// Inputs for one instruction-prefix resolution.
#[derive(Debug, Clone, Copy)]
pub struct InstructionContext<'a> {
    pub config: &'a ConfigService,
    pub agent_id: &'a str,
    pub project_id: &'a str,
    pub session_id: &'a str,
    /// Root session id for the session tree (`session_id` at the root).
    pub root_id: &'a str,
    /// Session depth; cross-session project boxes are indexed only for the
    /// main/root model (`depth == 0`) at epoch start.
    pub depth: u32,
    pub directory: &'a str,
    /// Active goal for the session root, when the store has one.
    pub goal: Option<&'a escape_observer::GoalSnapshot>,
    /// Live in-session context boxes of the session tree, rendered as `oc/boxes`.
    pub boxes: Option<&'a [Value]>,
    /// Live cross-session project boxes, rendered as `oc/project-boxes` for `depth == 0`.
    pub project_boxes: Option<&'a [Value]>,
}

/// Assembled instruction sources in canonical order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstructionAssembly {
    pub sources: Vec<InstructionSource>,
}

/// Instruction sources for this request in canonical order.
pub async fn instruction_sources(context: &InstructionContext<'_>) -> Vec<InstructionSource> {
    assemble_instructions(context).await.sources
}

/// Resolve every cache-stable instruction source.
pub async fn assemble_instructions(context: &InstructionContext<'_>) -> InstructionAssembly {
    let mut sources = discovery_sources(context.config, context.directory);
    sources.extend(builtin_sources(context.directory));
    if let Some(skill) = skill_source(context.config, context.agent_id, context.directory) {
        sources.push(skill);
    }
    if context.depth == 0
        && let Some(project_boxes) = context.project_boxes
    {
        let text = crate::context_box::render_project_box_index(
            context.project_id,
            project_boxes,
            crate::context_box::BOX_INDEX_MAX,
        );
        if !text.trim().is_empty() {
            sources.push(InstructionSource::new(
                SourceKind::ProjectBoxes,
                "oc/project-boxes",
                text,
            ));
        }
    }
    if let Some(goal) = context.goal {
        let text = crate::goal::render_goal(goal);
        if !text.trim().is_empty() {
            sources.push(InstructionSource::new(SourceKind::Goal, "oc/goal", text));
        }
    }
    if let Some(boxes) = context.boxes {
        let text = crate::context_box::render_box_index(
            context.root_id,
            boxes,
            crate::context_box::BOX_INDEX_MAX,
        );
        if !text.trim().is_empty() {
            sources.push(InstructionSource::new(SourceKind::Boxes, "oc/boxes", text));
        }
    }

    sources.sort_by(|left, right| {
        (left.kind, left.key.as_str()).cmp(&(right.kind, right.key.as_str()))
    });
    InstructionAssembly { sources }
}

fn discovery_sources(config: &ConfigService, directory: &str) -> Vec<InstructionSource> {
    // Scope the walk to the session's own directory. The config service was
    // loaded for the *server* directory (crates/escape-cli/src/serve.rs), so using
    // its snapshot here served one repository's `AGENTS.md` to every project.
    config
        .instructions_for(Path::new(directory))
        .iter()
        .map(|file| {
            let text = std::fs::read_to_string(&file.path).unwrap_or_else(|_| file.text.clone());
            InstructionSource::new(
                SourceKind::Discovery,
                format!("discovery:{}", file.path.to_string_lossy()),
                text,
            )
        })
        .collect()
}

pub(crate) fn skill_source(
    config: &ConfigService,
    agent_id: &str,
    directory: &str,
) -> Option<InstructionSource> {
    // Scope the index to the session directory for the same reason discovery
    // files are scoped: the config service was loaded for the *server*
    // directory, so its snapshot advertised another repository's skills to
    // every project.
    let current = config.skills_for(Path::new(directory)).as_ref().clone();
    let mut skills: Vec<_> = current
        .into_iter()
        .filter(|skill| skill.description.is_some())
        .filter(|skill| skill.autoinvoke != Some(false))
        .filter(|skill| config.evaluate(Some(agent_id), "skill", &skill.id) != Effect::Deny)
        .collect();
    skills.sort_by(|left, right| left.id.cmp(&right.id));
    if skills.is_empty() {
        return None;
    }

    let mut text = String::from(
        "Skills provide specialized instructions and workflows for specific tasks.\n\
         Use the skill tool to load a skill when a task matches its description.\n\
         \n\
         <available_skills>",
    );
    for skill in skills {
        let description = skill.description.as_deref().unwrap_or_default();
        let _ = write!(
            text,
            "\n  <skill id=\"{}\" name=\"{}\" description=\"{}\"/>",
            escape_xml(&skill.id),
            escape_xml(&skill.name),
            escape_xml(description),
        );
    }
    text.push_str("\n</available_skills>");
    Some(InstructionSource::new(
        SourceKind::Skills,
        "core/skill-guidance",
        text,
    ))
}

fn escape_xml(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn utc_date() -> String {
    let days = escape_types::now_millis().div_euclid(86_400_000);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}")
}
