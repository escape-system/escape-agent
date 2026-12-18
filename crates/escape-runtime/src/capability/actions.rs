//! Tool-name normalization and permission-category mapping.

pub(crate) fn normalize_tool_name(name: &str) -> &str {
    match name {
        "bash" => "shell",
        "code_map" => "code_intel",
        other => other,
    }
}

/// Maps a runtime tool name to the coarse permission rule category (`edit`, `subagent`, `read`, `job`, ...).
#[must_use]
pub fn tool_action(name: &str) -> &str {
    match normalize_tool_name(name) {
        "write" | "edit" | "patch" | "symbol_edit" => "edit",
        "subagent" => "subagent",
        "talk" | "session_write" | "roster" | "digest" => "read",
        "goal_set" | "goal_update" | "goal_complete" | "goal_status" => "goal",
        "skill" | "skill_lint" => "skill",
        "skill_write" => "skill:write",
        "box_list" | "box_read" | "box_search" => "box:read",
        "box_write" | "box_edit" | "box_meta" | "box_delete" => "box:write",
        "compact_context" => "compaction",
        "job" | "lane" => "job",
        other => other,
    }
}
