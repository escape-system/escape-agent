import type { UiI18nOrdinaryKey } from "@escape/ui/context/i18n"
import type { IconProps } from "@escape/ui/icon"

/**
 * Strongly-typed canonical tool family matching `escape_types::canonical_tool::CanonicalToolKind`.
 */
export const CANONICAL_TOOL_KINDS = [
  "read",
  "write",
  "edit",
  "patch",
  "shell",
  "list",
  "glob",
  "grep",
  "webfetch",
  "websearch",
  "subagent",
  "question",
  "skill",
  "todowrite",
  "execute",
  "code_intel",
  "symbol_edit",
  "lsp",
  "other",
] as const

export type CanonicalToolKind = (typeof CANONICAL_TOOL_KINDS)[number]

export type KnownCanonicalToolKind = Exclude<CanonicalToolKind, "other">

/**
 * Declarative alias table mapping external runtime agent tool names (`agy`, Claude Code,
 * Codex, Gemini CLI, GitHub Copilot, Kiro, Goose, OpenCode) to canonical tool families.
 * Lookup is case-insensitive and normalizes `-` to `_`.
 */
export const VENDOR_TOOL_ALIASES = {
  read: [
    "read",
    "read_file",
    "view_file",
    "client_view_file",
    "open_file",
    "cat_file",
    "view_file_outline",
    "view_code_item",
    "read_resource",
    "fs_read",
    "fs_read_text_file",
  ],
  write: [
    "write",
    "write_file",
    "write_to_file",
    "client_write_file",
    "create_file",
    "new_file",
    "fs_write",
    "fs_write_text_file",
  ],
  edit: [
    "edit",
    "edit_file",
    "client_edit_file",
    "replace_file_content",
    "multi_replace_file_content",
    "multi_edit",
    "multiedit",
    "str_replace",
    "str_replace_editor",
    "str_replace_based_edit_tool",
    "apply_diff",
    "modify_file",
    "notebookedit",
    "notebook_edit",
    "delete_file",
    "move_file",
    "rename_file",
  ],
  patch: ["patch", "apply_patch"],
  shell: [
    "shell",
    "bash",
    "sh",
    "zsh",
    "powershell",
    "pwsh",
    "cmd",
    "run_command",
    "execute_command",
    "run_shell_command",
    "shell_command",
    "terminal",
    "command_status",
    "send_command_input",
    "read_terminal",
    "manage_terminal",
  ],
  list: ["list", "ls", "list_dir", "list_directory", "list_files"],
  glob: ["glob", "glob_files", "find_by_name", "find_files", "search_files"],
  grep: ["grep", "grep_search", "search_content", "ripgrep", "rg", "text_search"],
  webfetch: ["webfetch", "web_fetch", "read_url_content", "fetch_url", "http_fetch", "browser"],
  websearch: ["websearch", "web_search", "search_web", "internet_search"],
  subagent: ["subagent", "task", "invoke_subagent", "spawn_agent", "agent", "delegate"],
  question: ["question", "ask_question", "ask_user_question", "askuserquestion", "request_user_input"],
  skill: ["skill", "load_skill", "use_skill"],
  todowrite: ["todowrite", "todo_write", "manage_todo_list", "update_plan"],
  execute: ["execute", "code_execution", "run_code"],
  code_intel: ["code_intel", "code_map"],
  symbol_edit: ["symbol_edit"],
  lsp: ["lsp"],
} as const satisfies Readonly<Record<KnownCanonicalToolKind, readonly string[]>>

const VENDOR_TOOL_PREFIXES: readonly { readonly prefix: string; readonly kind: KnownCanonicalToolKind }[] = [
  { prefix: "interaction_", kind: "question" },
]

const ACP_KIND_ALIASES: Readonly<Record<string, KnownCanonicalToolKind>> = {
  read: "read",
  edit: "edit",
  delete: "edit",
  move: "edit",
  execute: "shell",
  search: "grep",
  fetch: "webfetch",
}

/**
 * Single source of truth for canonical tool display title i18n keys.
 */
export const CANONICAL_TOOL_TITLE_KEYS = {
  read: "ui.tool.read",
  write: "ui.messagePart.title.write",
  edit: "ui.messagePart.title.edit",
  patch: "ui.tool.patch",
  shell: "ui.tool.shell",
  list: "ui.tool.list",
  glob: "ui.tool.glob",
  grep: "ui.tool.grep",
  webfetch: "ui.tool.webfetch",
  websearch: "ui.tool.websearch",
  subagent: "ui.tool.agent.default",
  question: "ui.tool.questions",
  skill: "ui.tool.skill",
  execute: "ui.tool.execute",
  code_intel: "ui.tool.codeIntel",
  symbol_edit: "ui.tool.symbolEdit",
  todowrite: "ui.tool.todowrite",
  lsp: "ui.tool.lsp",
} as const satisfies Readonly<Record<KnownCanonicalToolKind, UiI18nOrdinaryKey>>

/**
 * Single source of truth for canonical tool icons.
 */
export const CANONICAL_TOOL_ICONS = {
  read: "glasses",
  write: "code-lines",
  edit: "code-lines",
  patch: "code-lines",
  shell: "console",
  list: "bullet-list",
  glob: "magnifying-glass-menu",
  grep: "magnifying-glass-menu",
  webfetch: "window-cursor",
  websearch: "window-cursor",
  subagent: "task",
  question: "bubble-5",
  skill: "post-skill",
  todowrite: "checklist",
  execute: "console",
  code_intel: "code-slash",
  symbol_edit: "edit-small-2",
  lsp: "outline-code-brackets",
} as const satisfies Readonly<Record<KnownCanonicalToolKind, IconProps["name"]>>

const VENDOR_ALIAS_INDEX: ReadonlyMap<string, KnownCanonicalToolKind> = (() => {
  const index = new Map<string, KnownCanonicalToolKind>()
  for (const kind of Object.keys(VENDOR_TOOL_ALIASES) as KnownCanonicalToolKind[]) {
    for (const alias of VENDOR_TOOL_ALIASES[kind]) {
      index.set(normalizeToken(alias), kind)
    }
  }
  return index
})()

function normalizeToken(raw: string): string {
  return raw.trim().toLowerCase().replaceAll("-", "_")
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

type InputAliasRule =
  | { readonly kind: "string"; readonly target: string; readonly aliases: readonly string[] }
  | { readonly kind: "number"; readonly target: string; readonly aliases: readonly string[] }
  | {
      readonly kind: "stringOrJoinedArray"
      readonly target: string
      readonly aliases: readonly string[]
      readonly separator: string
    }

const READ_PATH_ALIASES = [
  "AbsolutePath",
  "FilePath",
  "file_path",
  "TargetFile",
  "target_file",
  "filePath",
  "absolute_path",
] as const

const WRITE_PATH_ALIASES = [
  "TargetFile",
  "target_file",
  "AbsolutePath",
  "file_path",
  "filePath",
  "FilePath",
] as const

const INPUT_ALIAS_RULES: Readonly<Partial<Record<KnownCanonicalToolKind, readonly InputAliasRule[]>>> = {
  read: [
    { kind: "string", target: "path", aliases: READ_PATH_ALIASES },
    { kind: "number", target: "offset", aliases: ["StartLine", "start_line"] },
    { kind: "number", target: "limit", aliases: ["Limit"] },
  ],
  write: [
    { kind: "string", target: "path", aliases: WRITE_PATH_ALIASES },
    { kind: "string", target: "content", aliases: ["CodeContent", "code_content", "file_text", "contents", "text"] },
  ],
  edit: [
    { kind: "string", target: "path", aliases: WRITE_PATH_ALIASES },
    { kind: "string", target: "oldString", aliases: ["TargetContent", "target_content", "old_string", "old_str"] },
    {
      kind: "string",
      target: "newString",
      aliases: ["ReplacementContent", "replacement_content", "new_string", "new_str"],
    },
  ],
  shell: [
    { kind: "string", target: "command", aliases: ["CommandLine", "command_line", "cmd", "script"] },
    { kind: "string", target: "description", aliases: ["toolSummary", "tool_summary", "title", "summary"] },
    { kind: "string", target: "workdir", aliases: ["Cwd", "cwd", "workingDirectory"] },
  ],
  list: [
    {
      kind: "string",
      target: "path",
      aliases: ["DirectoryPath", "directory_path", "SearchDirectory", "directory", "dir"],
    },
  ],
  glob: [
    { kind: "string", target: "pattern", aliases: ["Pattern", "glob", "Query", "query"] },
    {
      kind: "string",
      target: "path",
      aliases: ["SearchDirectory", "search_directory", "search_path", "DirectoryPath", "directory"],
    },
  ],
  grep: [
    { kind: "string", target: "pattern", aliases: ["Query", "query", "Pattern", "regex", "search"] },
    {
      kind: "string",
      target: "path",
      aliases: ["SearchPath", "search_path", "SearchDirectory", "DirectoryPath", "directory"],
    },
    { kind: "stringOrJoinedArray", target: "include", aliases: ["Includes", "includes"], separator: "," },
  ],
  webfetch: [{ kind: "string", target: "url", aliases: ["Url", "uri"] }],
  websearch: [{ kind: "string", target: "query", aliases: ["Query", "search", "pattern"] }],
  subagent: [
    { kind: "string", target: "description", aliases: ["Role", "role", "toolSummary", "title"] },
    { kind: "string", target: "agent", aliases: ["TypeName", "type_name", "subagent_type"] },
    { kind: "string", target: "prompt", aliases: ["Prompt"] },
  ],
  skill: [{ kind: "string", target: "name", aliases: ["id", "skill", "skill_id"] }],
}

const SHELL_EXIT_CODE_ALIASES = ["exitCode", "exit_code", "returnCode", "return_code"] as const

const READ_START_LINE_KEYS = ["offset", "StartLine", "start_line"] as const

const READ_END_LINE_KEYS = ["EndLine", "end_line"] as const

const REPLACEMENT_CHUNK_KEYS = ["ReplacementChunks", "replacement_chunks"] as const

function pickNonEmptyString(record: Record<string, unknown>, keys: readonly string[]): string | undefined {
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "string" && value.length > 0) return value
  }
  return undefined
}

function pickFiniteNonNegativeNumber(record: Record<string, unknown>, keys: readonly string[]): number | undefined {
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "number" && Number.isFinite(value) && value >= 0) return value
  }
  return undefined
}

function pickFiniteNumber(record: Record<string, unknown>, keys: readonly string[]): number | undefined {
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "number" && Number.isFinite(value)) return value
  }
  return undefined
}

function pickStringOrJoinedArray(
  record: Record<string, unknown>,
  keys: readonly string[],
  separator: string,
): string | undefined {
  for (const key of keys) {
    const value = record[key]
    if (typeof value === "string" && value.length > 0) return value
    if (Array.isArray(value)) {
      const items = value.filter((item): item is string => typeof item === "string" && item.length > 0)
      if (items.length > 0) return items.join(separator)
    }
  }
  return undefined
}

/**
 * Classifies any raw/vendor tool name (and optional ACP coarse kind) into its canonical family.
 */
export function classifyCanonicalTool(name: string | undefined, acpKind?: string): CanonicalToolKind {
  if (name) {
    const normalized = normalizeToken(name)
    if (normalized.length > 0) {
      const direct = VENDOR_ALIAS_INDEX.get(normalized)
      if (direct) return direct
      for (const entry of VENDOR_TOOL_PREFIXES) {
        if (normalized.startsWith(entry.prefix)) return entry.kind
      }
    }
  }

  if (acpKind) {
    const fallback = ACP_KIND_ALIASES[normalizeToken(acpKind)]
    if (fallback) return fallback
  }

  return "other"
}

/**
 * Returns the canonical OpenCode tool name when recognized, or preserves the original `name` verbatim.
 */
export function canonicalToolName(name: string): string {
  const kind = classifyCanonicalTool(name)
  return kind === "other" ? name : kind
}

/**
 * Returns the icon catalog name for a canonical tool family.
 */
export function canonicalToolIcon(kind: CanonicalToolKind): IconProps["name"] {
  return kind === "other" ? "mcp" : CANONICAL_TOOL_ICONS[kind]
}

/**
 * Returns the display title i18n key for a canonical tool family, or `undefined` for unknown tools.
 */
export function canonicalToolTitleKey(kind: CanonicalToolKind): UiI18nOrdinaryKey | undefined {
  return kind === "other" ? undefined : CANONICAL_TOOL_TITLE_KEYS[kind]
}

/**
 * Normalizes vendor tool arguments into OpenCode's canonical input keys without dropping extra keys.
 */
export function normalizeCanonicalToolInput(
  name: string,
  input: Record<string, unknown>,
): Record<string, unknown> {
  const kind = classifyCanonicalTool(name)
  if (kind === "other") return input

  let out: Record<string, unknown> | undefined
  const assign = (key: string, value: unknown) => {
    out ??= { ...input }
    out[key] = value
  }

  const rules = INPUT_ALIAS_RULES[kind]
  if (rules) {
    for (const rule of rules) {
      const current = (out ?? input)[rule.target]
      if (rule.kind === "string") {
        if (typeof current === "string" && current.length > 0) continue
        const value = pickNonEmptyString(out ?? input, rule.aliases)
        if (value !== undefined) assign(rule.target, value)
      } else if (rule.kind === "number") {
        if (typeof current === "number" && Number.isFinite(current)) continue
        const value = pickFiniteNonNegativeNumber(out ?? input, rule.aliases)
        if (value !== undefined) assign(rule.target, value)
      } else {
        if (typeof current === "string" && current.length > 0) continue
        const value = pickStringOrJoinedArray(out ?? input, rule.aliases, rule.separator)
        if (value !== undefined) assign(rule.target, value)
      }
    }
  }

  if (kind === "read" && typeof (out ?? input).limit !== "number") {
    const source = out ?? input
    const endLine = pickFiniteNonNegativeNumber(source, READ_END_LINE_KEYS)
    if (endLine !== undefined) {
      const start = pickFiniteNonNegativeNumber(source, READ_START_LINE_KEYS) ?? 1
      assign("limit", Math.max(1, endLine - start + 1))
    }
  }

  if (kind === "edit") {
    const source = out ?? input
    if (source.oldString === undefined || source.newString === undefined) {
      for (const chunkKey of REPLACEMENT_CHUNK_KEYS) {
        const chunks = source[chunkKey]
        const first = Array.isArray(chunks) ? chunks[0] : undefined
        if (!isRecord(first)) continue
        if (source.oldString === undefined) {
          const oldValue = first.TargetContent ?? first.old_string
          if (typeof oldValue === "string") assign("oldString", oldValue)
        }
        if ((out ?? input).newString === undefined) {
          const newValue = first.ReplacementContent ?? first.new_string
          if (typeof newValue === "string") assign("newString", newValue)
        }
        break
      }
    }
  }

  return out ?? input
}

/**
 * Normalizes vendor execution metadata (such as `exitCode`/`exit_code`/`returnCode`/`return_code` -> `exit`
 * on shell tools) without discarding extra keys.
 */
export function normalizeCanonicalToolMetadata(
  name: string,
  metadata: Record<string, unknown>,
): Record<string, unknown> {
  if (classifyCanonicalTool(name) !== "shell") return metadata
  if (typeof metadata.exit === "number" && Number.isFinite(metadata.exit)) return metadata

  const exit = pickFiniteNumber(metadata, SHELL_EXIT_CODE_ALIASES)
  if (exit === undefined) return metadata

  return { ...metadata, exit }
}

/** True for diff/file-change tools (`write`, `edit`, `patch`). */
export function isFileChangeCanonicalTool(name: string | undefined): boolean {
  const kind = classifyCanonicalTool(name)
  return kind === "write" || kind === "edit" || kind === "patch"
}

/** True for shell/command tools (`shell` family). */
export function isShellCanonicalTool(name: string | undefined): boolean {
  return classifyCanonicalTool(name) === "shell"
}

/** True for execution tools (`shell`, `execute`). */
export function isExecCanonicalTool(name: string | undefined): boolean {
  const kind = classifyCanonicalTool(name)
  return kind === "shell" || kind === "execute"
}

/** True for file read tools (`read` family). */
export function isReadCanonicalTool(name: string | undefined): boolean {
  return classifyCanonicalTool(name) === "read"
}

/** True for directory/file/content search tools (`list`, `glob`, `grep`). */
export function isSearchCanonicalTool(name: string | undefined): boolean {
  const kind = classifyCanonicalTool(name)
  return kind === "list" || kind === "glob" || kind === "grep"
}
