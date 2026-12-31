import { describe, expect, test } from "bun:test"
import type { JsonValue, SessionMessageAssistantTool } from "@escape/client/promise"
import {
  CANONICAL_TOOL_ICONS,
  CANONICAL_TOOL_KINDS,
  CANONICAL_TOOL_TITLE_KEYS,
  VENDOR_TOOL_ALIASES,
  canonicalToolIcon,
  canonicalToolName,
  canonicalToolTitleKey,
  classifyCanonicalTool,
  isExecCanonicalTool,
  isFileChangeCanonicalTool,
  isReadCanonicalTool,
  isSearchCanonicalTool,
  isShellCanonicalTool,
  normalizeCanonicalToolInput,
  normalizeCanonicalToolMetadata,
  type CanonicalToolKind,
  type KnownCanonicalToolKind,
} from "./canonical-tool"
import {
  currentContentDefaultOpen,
  currentToolFailed,
  currentToolGroupedRead,
  currentToolHasLoadedFiles,
  currentToolInput,
  currentToolMetadata,
} from "../message/current-tool-state"
import { timelineCategory } from "../timeline/detail"
import { ToolRegistry } from "./tool-renderer"

function makeCompletedTool(
  name: string,
  input: Record<string, JsonValue>,
  metadata?: Record<string, JsonValue>,
): SessionMessageAssistantTool {
  return {
    id: `call_${name}`,
    type: "tool",
    name,
    state: {
      status: "completed",
      input,
      content: [{ type: "text", text: "ok" }],
      ...(metadata ? { metadata } : {}),
    },
    time: { created: 1_000, completed: 1_100 },
  }
}

describe("canonical-tool taxonomy", () => {
  test("every known canonical tool kind has aliases, title key, and icon", () => {
    const knownKinds = CANONICAL_TOOL_KINDS.filter((kind): kind is KnownCanonicalToolKind => kind !== "other")
    for (const kind of knownKinds) {
      expect(VENDOR_TOOL_ALIASES[kind].length).toBeGreaterThan(0)
      expect(CANONICAL_TOOL_TITLE_KEYS[kind].startsWith("ui.")).toBe(true)
      expect(CANONICAL_TOOL_ICONS[kind].length).toBeGreaterThan(0)
      expect(canonicalToolTitleKey(kind)).toBe(CANONICAL_TOOL_TITLE_KEYS[kind])
      expect(canonicalToolIcon(kind)).toBe(CANONICAL_TOOL_ICONS[kind])
    }
    expect(canonicalToolTitleKey("other")).toBeUndefined()
    expect(canonicalToolIcon("other")).toBe("mcp")
  })

  test("classifies all vendor aliases across agy, Claude, Codex, Gemini, Copilot, Kiro, Goose, and OpenCode", () => {
    const cases: readonly (readonly [string, CanonicalToolKind])[] = [
      // agy
      ["run_command", "shell"],
      ["command_status", "shell"],
      ["send_command_input", "shell"],
      ["view_file", "read"],
      ["view_file_outline", "read"],
      ["view_code_item", "read"],
      ["write_to_file", "write"],
      ["replace_file_content", "edit"],
      ["multi_replace_file_content", "edit"],
      ["list_dir", "list"],
      ["find_by_name", "glob"],
      ["grep_search", "grep"],
      ["read_url_content", "webfetch"],
      ["search_web", "websearch"],
      ["invoke_subagent", "subagent"],
      // Claude Code
      ["Bash", "shell"],
      ["Read", "read"],
      ["Write", "write"],
      ["Edit", "edit"],
      ["MultiEdit", "edit"],
      ["NotebookEdit", "edit"],
      ["LS", "list"],
      ["Glob", "glob"],
      ["Grep", "grep"],
      ["WebFetch", "webfetch"],
      ["WebSearch", "websearch"],
      ["Task", "subagent"],
      ["TodoWrite", "todowrite"],
      ["AskUserQuestion", "question"],
      ["ask_user_question", "question"],
      // Codex
      ["shell_command", "shell"],
      ["apply_patch", "patch"],
      ["update_plan", "todowrite"],
      ["spawn_agent", "subagent"],
      ["request_user_input", "question"],
      // Gemini CLI
      ["run_shell_command", "shell"],
      ["read_file", "read"],
      ["write_file", "write"],
      ["glob_files", "glob"],
      ["search_content", "grep"],
      ["web_fetch", "webfetch"],
      ["web_search", "websearch"],
      // Copilot
      ["read_terminal", "shell"],
      ["manage_terminal", "shell"],
      ["create_file", "write"],
      ["apply_diff", "edit"],
      ["manage_todo_list", "todowrite"],
      ["list_files", "list"],
      // Kiro
      ["fs_read", "read"],
      ["fs_read_text_file", "read"],
      ["fs_write", "write"],
      ["fs_write_text_file", "write"],
      ["execute_command", "shell"],
      ["str_replace_based_edit_tool", "edit"],
      // Goose
      ["client_view_file", "read"],
      ["client_write_file", "write"],
      ["client_edit_file", "edit"],
      ["terminal", "shell"],
      ["text_search", "grep"],
      ["fetch_url", "webfetch"],
      // Dash normalization & prefixes
      ["run-command", "shell"],
      ["view-file", "read"],
      ["interaction_form", "question"],
      ["interaction-confirm", "question"],
      // Native Escape Agent tools
      ["code_map", "code_intel"],
      ["code_intel", "code_intel"],
      ["symbol_edit", "symbol_edit"],
      ["lsp", "lsp"],
      ["load_skill", "skill"],
      ["use_skill", "skill"],
      ["code_execution", "execute"],
      ["run_code", "execute"],
      ["browser", "webfetch"],
    ]

    for (const [raw, expected] of cases) {
      expect(classifyCanonicalTool(raw)).toBe(expected)
      expect(canonicalToolName(raw)).toBe(expected)
    }

    // ACP coarse kind fallback
    expect(classifyCanonicalTool("opaque_vendor_op", "execute")).toBe("shell")
    expect(classifyCanonicalTool("opaque_vendor_op", "read")).toBe("read")
    expect(classifyCanonicalTool("opaque_vendor_op", "delete")).toBe("edit")
    expect(classifyCanonicalTool("opaque_vendor_op", "move")).toBe("edit")
    expect(classifyCanonicalTool("opaque_vendor_op", "search")).toBe("grep")
    expect(classifyCanonicalTool("opaque_vendor_op", "fetch")).toBe("webfetch")
    expect(classifyCanonicalTool("opaque_vendor_op", "think")).toBe("other")
  })

  test("preserves unknown MCP tool names verbatim", () => {
    expect(classifyCanonicalTool("mcp__github__create_pr")).toBe("other")
    expect(canonicalToolName("mcp__github__create_pr")).toBe("mcp__github__create_pr")
    expect(canonicalToolName("my_custom_mcp_tool")).toBe("my_custom_mcp_tool")
  })

  test("classification predicates cover vendor aliases", () => {
    expect(isShellCanonicalTool("run_command")).toBe(true)
    expect(isShellCanonicalTool("Bash")).toBe(true)
    expect(isShellCanonicalTool("execute")).toBe(false)
    expect(isExecCanonicalTool("execute")).toBe(true)
    expect(isExecCanonicalTool("run_command")).toBe(true)
    expect(isReadCanonicalTool("view_file")).toBe(true)
    expect(isReadCanonicalTool("Read")).toBe(true)
    expect(isFileChangeCanonicalTool("replace_file_content")).toBe(true)
    expect(isFileChangeCanonicalTool("write_to_file")).toBe(true)
    expect(isFileChangeCanonicalTool("apply_patch")).toBe(true)
    expect(isFileChangeCanonicalTool("view_file")).toBe(false)
    expect(isSearchCanonicalTool("list_dir")).toBe(true)
    expect(isSearchCanonicalTool("find_by_name")).toBe(true)
    expect(isSearchCanonicalTool("grep_search")).toBe(true)
  })
})

describe("canonical-tool input and metadata normalization", () => {
  test("normalizes shell, read, write, edit, search, web, and subagent inputs without dropping extra keys", () => {
    const shell = normalizeCanonicalToolInput("run_command", {
      CommandLine: "cargo test",
      toolSummary: "Run workspace tests",
      Cwd: "/repo",
      WaitMsBeforeAsync: 5000,
    })
    expect(shell).toEqual({
      CommandLine: "cargo test",
      toolSummary: "Run workspace tests",
      Cwd: "/repo",
      WaitMsBeforeAsync: 5000,
      command: "cargo test",
      description: "Run workspace tests",
      workdir: "/repo",
    })

    const read = normalizeCanonicalToolInput("view_file", {
      AbsolutePath: "/repo/src/lib.rs",
      StartLine: 10,
      EndLine: 25,
      customFlag: true,
    })
    expect(read.path).toBe("/repo/src/lib.rs")
    expect(read.offset).toBe(10)
    expect(read.limit).toBe(16)
    expect(read.customFlag).toBe(true)

    const write = normalizeCanonicalToolInput("write_to_file", {
      TargetFile: "/repo/new.rs",
      CodeContent: "fn main() {}\n",
      Overwrite: true,
    })
    expect(write.path).toBe("/repo/new.rs")
    expect(write.content).toBe("fn main() {}\n")
    expect(write.Overwrite).toBe(true)

    const edit = normalizeCanonicalToolInput("replace_file_content", {
      file_path: "/repo/edit.rs",
      old_string: "before",
      new_string: "after",
    })
    expect(edit.path).toBe("/repo/edit.rs")
    expect(edit.oldString).toBe("before")
    expect(edit.newString).toBe("after")

    const chunkEdit = normalizeCanonicalToolInput("multi_replace_file_content", {
      TargetFile: "/repo/chunks.rs",
      ReplacementChunks: [{ TargetContent: "chunk_old", ReplacementContent: "chunk_new" }],
    })
    expect(chunkEdit.path).toBe("/repo/chunks.rs")
    expect(chunkEdit.oldString).toBe("chunk_old")
    expect(chunkEdit.newString).toBe("chunk_new")

    const grep = normalizeCanonicalToolInput("grep_search", {
      SearchPath: "/repo/src",
      Query: "canonicalTool",
      Includes: ["*.ts", "*.tsx"],
    })
    expect(grep.path).toBe("/repo/src")
    expect(grep.pattern).toBe("canonicalTool")
    expect(grep.include).toBe("*.ts,*.tsx")

    const fetch = normalizeCanonicalToolInput("read_url_content", { Url: "https://example.com" })
    expect(fetch.url).toBe("https://example.com")

    const agent = normalizeCanonicalToolInput("invoke_subagent", {
      Role: "Code Researcher",
      TypeName: "research",
      Prompt: "Inspect files",
    })
    expect(agent.description).toBe("Code Researcher")
    expect(agent.agent).toBe("research")
    expect(agent.prompt).toBe("Inspect files")

    const custom = { foo: "bar" }
    expect(normalizeCanonicalToolInput("custom_mcp_tool", custom)).toBe(custom)
  })

  test("normalizes shell exitCode / exit_code / returnCode / return_code to exit", () => {
    expect(normalizeCanonicalToolMetadata("run_command", { exitCode: 1 })).toEqual({ exitCode: 1, exit: 1 })
    expect(normalizeCanonicalToolMetadata("Bash", { exit_code: 2 })).toEqual({ exit_code: 2, exit: 2 })
    expect(normalizeCanonicalToolMetadata("terminal", { returnCode: 3 })).toEqual({ returnCode: 3, exit: 3 })
    expect(normalizeCanonicalToolMetadata("shell_command", { return_code: 4 })).toEqual({
      return_code: 4,
      exit: 4,
    })
    // Existing exit wins.
    expect(normalizeCanonicalToolMetadata("shell", { exit: 0, exitCode: 9 })).toEqual({ exit: 0, exitCode: 9 })
  })
})

describe("current-tool-state and ToolRegistry integration", () => {
  test("groups historical view_file and Read calls as grouped reads and keeps images separate", () => {
    const viewFile = makeCompletedTool("view_file", { AbsolutePath: "/repo/src/index.ts", StartLine: 1, EndLine: 20 })
    const claudeRead = makeCompletedTool("Read", { file_path: "/repo/src/app.ts" })
    const imageRead = makeCompletedTool("view_file", { AbsolutePath: "/repo/assets/logo.png" })
    const loadedRead = makeCompletedTool("Read", { file_path: "/repo/AGENTS.md" }, { loaded: ["/repo/AGENTS.md"] })

    expect(currentToolInput(viewFile).path).toBe("/repo/src/index.ts")
    expect(currentToolInput(claudeRead).path).toBe("/repo/src/app.ts")
    expect(currentToolGroupedRead(viewFile)).toBe(true)
    expect(currentToolGroupedRead(claudeRead)).toBe(true)
    expect(currentToolGroupedRead(imageRead)).toBe(false)
    expect(currentToolHasLoadedFiles(loadedRead)).toBe(true)
    expect(currentToolGroupedRead(loadedRead)).toBe(false)
  })

  test("detects failed historical run_command via normalized exitCode metadata", () => {
    const failedRun = makeCompletedTool("run_command", { CommandLine: "false" }, { exitCode: 1 })
    const okRun = makeCompletedTool("run_command", { CommandLine: "true" }, { exitCode: 0 })

    expect(currentToolMetadata(failedRun).exit).toBe(1)
    expect(currentToolFailed(failedRun)).toBe(true)
    expect(currentToolFailed(okRun)).toBe(false)
    expect(currentContentDefaultOpen(failedRun, true, false)).toBe(true)
    expect(currentContentDefaultOpen(makeCompletedTool("replace_file_content", {}), false, true)).toBe(true)
    expect(currentContentDefaultOpen(makeCompletedTool("apply_patch", {}), false, false)).toBe(false)
  })

  test("timelineCategory classifies historical vendor tools consistently", () => {
    expect(timelineCategory(makeCompletedTool("run_command", {}))).toBe("shell")
    expect(timelineCategory(makeCompletedTool("replace_file_content", {}))).toBe("edit")
    expect(timelineCategory(makeCompletedTool("write_to_file", {}))).toBe("edit")
    expect(timelineCategory(makeCompletedTool("invoke_subagent", {}))).toBe("subagents")
    expect(timelineCategory(makeCompletedTool("view_file", {}))).toBe("tools")
  })

  test("ToolRegistry.render resolves vendor aliases and registered Escape Agent tools", () => {
    const shellRenderer = ToolRegistry.render("shell")
    expect(shellRenderer).toBeDefined()
    expect(ToolRegistry.render("run_command")).toBe(shellRenderer)
    expect(ToolRegistry.render("Bash")).toBe(shellRenderer)
    expect(ToolRegistry.render("view_file")).toBe(ToolRegistry.render("read"))
    expect(ToolRegistry.render("replace_file_content")).toBe(ToolRegistry.render("edit"))
    expect(ToolRegistry.render("write_to_file")).toBe(ToolRegistry.render("write"))
    expect(ToolRegistry.render("code_map")).toBe(ToolRegistry.render("code_intel"))
    expect(ToolRegistry.render("code_intel")).toBeDefined()
    expect(ToolRegistry.render("symbol_edit")).toBeDefined()
    expect(ToolRegistry.render("todowrite")).toBeDefined()
    expect(ToolRegistry.render("update_plan")).toBe(ToolRegistry.render("todowrite"))
    expect(ToolRegistry.render("lsp")).toBeDefined()
    expect(ToolRegistry.render("unknown_custom_mcp")).toBeUndefined()
  })
})
