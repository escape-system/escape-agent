fn schema_sections() -> Vec<ConfigSectionSchema> {
    let sections = vec![
        sec(
            "core",
            "Core & Defaults",
            "Primary model, default agent, shell, and runtime identity.",
            10,
        ),
        sec(
            "permissions",
            "Permissions & Safety",
            "Default tool permission mode, shell search policy, and ordered rules.",
            20,
        ),
        sec(
            "tools",
            "Tools & Search",
            "Gitignored/hidden visibility, read defaults, truncation, and sandbox knobs.",
            30,
        ),
        sec(
            "flags",
            "Execution Flags",
            "Complex orchestration level and Heavy whole-file defaults.",
            40,
        ),
        sec(
            "subagents",
            "Subagents",
            "Default worker model, spawn depth, concurrency, and timeout.",
            50,
        ),
        sec(
            "observer",
            "Observer",
            "Automated health judge, digest models, and nudge thresholds.",
            60,
        ),
        sec(
            "goal",
            "Goals",
            "Goal completion verification limits and stall caps.",
            70,
        ),
        sec(
            "lanes",
            "Job Lanes",
            "Concurrent execution limits per conveyor lane.",
            80,
        ),
        sec(
            "compaction",
            "Compaction",
            "Automatic context compaction thresholds and token budgets.",
            90,
        ),
        sec(
            "step_budget",
            "Step Budget",
            "Dynamic step limit extensions for long-running sessions.",
            100,
        ),
        sec(
            "runtime",
            "Runtime & IO",
            "Events persistence, file watcher ignores, media resizing, LSP, and MCP.",
            110,
        ),
    ];

    sections
}
