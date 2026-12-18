//! Slash-command handling for session execution flags (`/complex`, `/basic`,
//! `/heavy`, `/foreman`, `/roottools`).

use escape_config::{
    ComplexFlagPatch, DEFAULT_COMPLEX_LEVEL, ForemanFlagPatch, HeavyFlagPatch, MAX_COMPLEX_LEVEL,
    RootToolsMode, SessionFlagsPatch,
};
use serde_json::Value;

use super::super::flags::{describe_flags, persist_session_flags, resolve_session_flags};
use crate::AppState;
use crate::error::ErrorResponse;

pub(super) enum ParsedFlagSlash<'a> {
    Mode {
        mode: &'static str,
        depth_override: Option<u32>,
        remainder: &'a str,
    },
    Heavy {
        action: &'a str,
        remainder: &'a str,
    },
    Foreman {
        action: &'a str,
        remainder: &'a str,
    },
    RootTools {
        action: &'a str,
        remainder: &'a str,
    },
}

/// Splits an optional `1..=10` depth prefix off a subagent-mode argument list.
pub(super) fn split_depth_prefix(text: &str) -> Option<(u32, &str)> {
    let start = text.find(|character: char| !character.is_whitespace())?;
    let rest = &text[start..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let depth = rest[..end]
        .parse::<u32>()
        .ok()
        .filter(|depth| (1..=10).contains(depth))?;
    Some((depth, rest[end..].trim()))
}

fn split_first_word(text: &str) -> Option<(&str, &str)> {
    let start = text.find(|c: char| !c.is_whitespace())?;
    let rest = &text[start..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some((&rest[..end], rest[end..].trim()))
}

fn parse_foreman_slash(rest: &str) -> Option<ParsedFlagSlash<'_>> {
    if rest.is_empty() {
        return Some(ParsedFlagSlash::Foreman {
            action: "on",
            remainder: "",
        });
    }
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    if let Some((word, after)) = split_first_word(rest) {
        let lower = word.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "on" | "enable" | "true" | "off" | "disable" | "false" | "auto" | "reset"
        ) {
            let action = match lower.as_str() {
                "off" | "disable" | "false" => "off",
                "auto" | "reset" => "auto",
                _ => "on",
            };
            return Some(ParsedFlagSlash::Foreman {
                action,
                remainder: after,
            });
        }
    }
    Some(ParsedFlagSlash::Foreman {
        action: "on",
        remainder: rest.trim(),
    })
}

fn parse_root_tools_slash(rest: &str) -> Option<ParsedFlagSlash<'_>> {
    if rest.is_empty() {
        return Some(ParsedFlagSlash::RootTools {
            action: "auto",
            remainder: "",
        });
    }
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let (word, after) = split_first_word(rest)?;
    let action = match word.to_ascii_lowercase().as_str() {
        "full" | "all" => "full",
        "readonly" | "read-only" | "read_only" => "readonly",
        "orchestrator" | "pure" => "orchestrator",
        "auto" | "reset" => "auto",
        _ => return None,
    };
    Some(ParsedFlagSlash::RootTools {
        action,
        remainder: after,
    })
}

pub(super) fn parse_flag_slash_command(raw: &str) -> Option<ParsedFlagSlash<'_>> {
    let trimmed = raw.trim();
    for (prefix, mode) in [("/complex", "complex"), ("/basic", "basic")] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if rest.is_empty() {
                return Some(ParsedFlagSlash::Mode {
                    mode,
                    depth_override: None,
                    remainder: "",
                });
            }
            if rest.starts_with(char::is_whitespace) {
                if mode == "complex"
                    && let Some((word, after)) = split_first_word(rest)
                    && matches!(
                        word.to_ascii_lowercase().as_str(),
                        "off" | "disable" | "false" | "0"
                    )
                {
                    return Some(ParsedFlagSlash::Mode {
                        mode: "basic",
                        depth_override: None,
                        remainder: after,
                    });
                }
                if let Some((depth, remainder)) = split_depth_prefix(rest) {
                    return Some(ParsedFlagSlash::Mode {
                        mode,
                        depth_override: Some(depth),
                        remainder,
                    });
                }
                return Some(ParsedFlagSlash::Mode {
                    mode,
                    depth_override: None,
                    remainder: rest.trim(),
                });
            }
        }
    }
    if let Some(rest) = trimmed.strip_prefix("/heavy") {
        if rest.is_empty() {
            return Some(ParsedFlagSlash::Heavy {
                action: "on",
                remainder: "",
            });
        }
        if rest.starts_with(char::is_whitespace) {
            if let Some((word, after)) = split_first_word(rest) {
                let lower = word.to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "on" | "off"
                        | "enable"
                        | "disable"
                        | "primary"
                        | "main"
                        | "both"
                        | "subagent"
                        | "subagent-only"
                ) {
                    let normalized = match lower.as_str() {
                        "disable" | "off" => "off",
                        "main" | "both" | "primary" => "primary",
                        "subagent" | "subagent-only" => "subagent",
                        _ => "on",
                    };
                    return Some(ParsedFlagSlash::Heavy {
                        action: normalized,
                        remainder: after,
                    });
                }
            }
            return Some(ParsedFlagSlash::Heavy {
                action: "on",
                remainder: rest.trim(),
            });
        }
    }
    if let Some(rest) = trimmed.strip_prefix("/foreman") {
        return parse_foreman_slash(rest);
    }
    if let Some(rest) = trimmed.strip_prefix("/roottools") {
        return parse_root_tools_slash(rest);
    }
    None
}

fn complex_level_and_depth(arg: u32) -> (u8, Option<u32>) {
    match arg {
        0 => (0, None),
        1..=4 => (u8::try_from(arg).unwrap_or(MAX_COMPLEX_LEVEL), None),
        depth => (MAX_COMPLEX_LEVEL, Some(depth)),
    }
}

pub(super) async fn apply_subagent_mode(
    state: &AppState,
    session_id: &str,
    mode: &str,
    custom_depth: Option<u32>,
) -> Result<(), ErrorResponse> {
    let (session, mut flags) = resolve_session_flags(state, session_id).await?;
    let enabled = mode == "complex";
    let patch = if enabled {
        let (level, max_depth) = match custom_depth {
            Some(arg) => complex_level_and_depth(arg),
            None => (DEFAULT_COMPLEX_LEVEL, None),
        };
        SessionFlagsPatch {
            complex: Some(ComplexFlagPatch {
                enabled: Some(level > 0),
                level: Some(level),
                max_depth: Some(max_depth),
            }),
            ..SessionFlagsPatch::default()
        }
    } else {
        SessionFlagsPatch {
            complex: Some(ComplexFlagPatch {
                enabled: Some(false),
                level: Some(0),
                max_depth: Some(custom_depth),
            }),
            ..SessionFlagsPatch::default()
        }
    };
    flags.apply_patch(&patch);
    let max_depth = flags.complex.effective_max_depth();
    let notice = if enabled {
        format!(
            "Subagent mode switched to /complex (level {} / {max_depth}-level orchestrator: max_depth = {max_depth}; root agent delegates via subagent and coordinator agents).",
            flags.complex.level
        )
    } else {
        format!(
            "Subagent mode switched to /basic (single-level subagents: max_depth = {max_depth})."
        )
    };
    persist_session_flags(
        state,
        session_id,
        &session,
        flags,
        notice,
        format!("Instructions updated: subagentMode ({mode})"),
    )
    .await?;
    Ok(())
}

pub(super) async fn apply_heavy_flag(
    state: &AppState,
    session_id: &str,
    action: &str,
) -> Result<(), ErrorResponse> {
    let (session, mut flags) = resolve_session_flags(state, session_id).await?;
    let heavy_patch = match action {
        "off" => HeavyFlagPatch {
            enabled: Some(false),
            primary: Some(false),
        },
        "primary" => HeavyFlagPatch {
            enabled: Some(true),
            primary: Some(true),
        },
        "subagent" => HeavyFlagPatch {
            enabled: Some(true),
            primary: Some(false),
        },
        _ => HeavyFlagPatch {
            enabled: Some(true),
            primary: None,
        },
    };
    flags.apply_patch(&SessionFlagsPatch {
        heavy: Some(heavy_patch),
        ..SessionFlagsPatch::default()
    });
    let notice = describe_flags(flags);
    persist_session_flags(
        state,
        session_id,
        &session,
        flags,
        notice,
        format!("Instructions updated: heavy flag ({action})"),
    )
    .await?;
    Ok(())
}

pub(super) async fn apply_foreman_flag(
    state: &AppState,
    session_id: &str,
    action: &str,
) -> Result<(), ErrorResponse> {
    let (session, mut flags) = resolve_session_flags(state, session_id).await?;
    let enabled = match action {
        "off" => Some(false),
        "auto" => None,
        _ => Some(true),
    };
    flags.apply_patch(&SessionFlagsPatch {
        foreman: Some(ForemanFlagPatch {
            enabled: Some(enabled),
        }),
        ..SessionFlagsPatch::default()
    });
    let notice = describe_flags(flags);
    persist_session_flags(
        state,
        session_id,
        &session,
        flags,
        notice,
        format!("Instructions updated: foreman flag ({action})"),
    )
    .await?;
    Ok(())
}

pub(super) async fn apply_root_tools_flag(
    state: &AppState,
    session_id: &str,
    action: &str,
) -> Result<(), ErrorResponse> {
    let (session, mut flags) = resolve_session_flags(state, session_id).await?;
    let root_tools = match action {
        "auto" => None,
        other => RootToolsMode::parse_str(other),
    };
    flags.apply_patch(&SessionFlagsPatch {
        root_tools: Some(root_tools),
        ..SessionFlagsPatch::default()
    });
    let notice = describe_flags(flags);
    persist_session_flags(
        state,
        session_id,
        &session,
        flags,
        notice,
        format!("Instructions updated: rootTools flag ({action})"),
    )
    .await?;
    Ok(())
}

fn command_override_action(
    name: &str,
    raw_args: &str,
) -> Option<(ParsedFlagSlash<'static>, String)> {
    if name.eq_ignore_ascii_case("heavy") {
        let synthetic_input = format!("/heavy {raw_args}");
        if let Some(ParsedFlagSlash::Heavy { action, remainder }) =
            parse_flag_slash_command(&synthetic_input)
        {
            let static_action = match action {
                "off" => "off",
                "primary" => "primary",
                "subagent" => "subagent",
                _ => "on",
            };
            return Some((
                ParsedFlagSlash::Heavy {
                    action: static_action,
                    remainder: "",
                },
                remainder.to_owned(),
            ));
        }
    }
    if name.eq_ignore_ascii_case("foreman") {
        let synthetic_input = format!("/foreman {raw_args}");
        if let Some(ParsedFlagSlash::Foreman { action, remainder }) =
            parse_flag_slash_command(&synthetic_input)
        {
            let static_action = match action {
                "off" => "off",
                "auto" => "auto",
                _ => "on",
            };
            return Some((
                ParsedFlagSlash::Foreman {
                    action: static_action,
                    remainder: "",
                },
                remainder.to_owned(),
            ));
        }
    }
    if name.eq_ignore_ascii_case("roottools") {
        let synthetic_input = format!("/roottools {raw_args}");
        if let Some(ParsedFlagSlash::RootTools { action, remainder }) =
            parse_flag_slash_command(&synthetic_input)
        {
            let static_action = match action {
                "full" => "full",
                "readonly" => "readonly",
                "orchestrator" => "orchestrator",
                _ => "auto",
            };
            return Some((
                ParsedFlagSlash::RootTools {
                    action: static_action,
                    remainder: "",
                },
                remainder.to_owned(),
            ));
        }
    }
    None
}

pub(super) fn command_flag_action(
    name: &str,
    raw_args: &str,
) -> Option<(ParsedFlagSlash<'static>, String)> {
    if name.eq_ignore_ascii_case("complex") {
        if let Some((word, after)) = split_first_word(raw_args)
            && matches!(
                word.to_ascii_lowercase().as_str(),
                "off" | "disable" | "false" | "0"
            )
        {
            return Some((
                ParsedFlagSlash::Mode {
                    mode: "basic",
                    depth_override: None,
                    remainder: "",
                },
                after.to_owned(),
            ));
        }
        if let Some((depth, remainder)) = split_depth_prefix(raw_args) {
            return Some((
                ParsedFlagSlash::Mode {
                    mode: "complex",
                    depth_override: Some(depth),
                    remainder: "",
                },
                remainder.to_owned(),
            ));
        }
        return Some((
            ParsedFlagSlash::Mode {
                mode: "complex",
                depth_override: None,
                remainder: "",
            },
            raw_args.trim().to_owned(),
        ));
    }
    if name.eq_ignore_ascii_case("basic") {
        if let Some((depth, remainder)) = split_depth_prefix(raw_args) {
            return Some((
                ParsedFlagSlash::Mode {
                    mode: "basic",
                    depth_override: Some(depth),
                    remainder: "",
                },
                remainder.to_owned(),
            ));
        }
        return Some((
            ParsedFlagSlash::Mode {
                mode: "basic",
                depth_override: None,
                remainder: "",
            },
            raw_args.trim().to_owned(),
        ));
    }
    let _ = Value::Null;
    command_override_action(name, raw_args)
}
