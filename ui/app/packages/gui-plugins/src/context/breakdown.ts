import type { ComponentProps } from "solid-js"
import type { Icon } from "@escape/ui/icon"
import type { SessionMessageInfo, TokenUsageInfo } from "@escape/client/promise"

type IconName = ComponentProps<typeof Icon>["name"]

export type ContextCategoryId =
  | "files"
  | "reasoning"
  | "shell"
  | "subagents"
  | "messages"
  | "tools"
  | "system"
  | "skills"
  | "mcp"

export type ContextGroupId = "session" | "setup"

export type ContextCategoryMeta = {
  id: ContextCategoryId
  group: ContextGroupId
  labelKey: string
  icon: IconName
  color: string
  bg: string
  border: string
}

export const CONTEXT_CATEGORIES: readonly ContextCategoryMeta[] = [
  {
    id: "files",
    group: "session",
    labelKey: "category.files",
    icon: "file-document",
    color: "#3fb9b0",
    bg: "color-mix(in srgb, #3fb9b0 14%, transparent)",
    border: "color-mix(in srgb, #3fb9b0 42%, transparent)",
  },
  {
    id: "reasoning",
    group: "session",
    labelKey: "category.reasoning",
    icon: "outline-brain",
    color: "#d2a94d",
    bg: "color-mix(in srgb, #d2a94d 14%, transparent)",
    border: "color-mix(in srgb, #d2a94d 42%, transparent)",
  },
  {
    id: "shell",
    group: "session",
    labelKey: "category.shell",
    icon: "outline-console",
    color: "#3fbf8a",
    bg: "color-mix(in srgb, #3fbf8a 14%, transparent)",
    border: "color-mix(in srgb, #3fbf8a 42%, transparent)",
  },
  {
    id: "subagents",
    group: "session",
    labelKey: "category.subagents",
    icon: "branch",
    color: "#9b82d6",
    bg: "color-mix(in srgb, #9b82d6 14%, transparent)",
    border: "color-mix(in srgb, #9b82d6 42%, transparent)",
  },
  {
    id: "messages",
    group: "session",
    labelKey: "category.messages",
    icon: "comment",
    color: "#8f8aa8",
    bg: "color-mix(in srgb, #8f8aa8 12%, transparent)",
    border: "color-mix(in srgb, #8f8aa8 34%, transparent)",
  },
  {
    id: "tools",
    group: "setup",
    labelKey: "category.tools",
    icon: "outline-code-brackets",
    color: "#7986cb",
    bg: "color-mix(in srgb, #7986cb 14%, transparent)",
    border: "color-mix(in srgb, #7986cb 40%, transparent)",
  },
  {
    id: "system",
    group: "setup",
    labelKey: "category.system",
    icon: "outline-sliders",
    color: "#78869a",
    bg: "color-mix(in srgb, #78869a 13%, transparent)",
    border: "color-mix(in srgb, #78869a 36%, transparent)",
  },
  {
    id: "skills",
    group: "setup",
    labelKey: "category.skills",
    icon: "graduation-cap",
    color: "#8b92c7",
    bg: "color-mix(in srgb, #8b92c7 13%, transparent)",
    border: "color-mix(in srgb, #8b92c7 36%, transparent)",
  },
  {
    id: "mcp",
    group: "setup",
    labelKey: "category.mcp",
    icon: "code-slash",
    color: "#7094b8",
    bg: "color-mix(in srgb, #7094b8 13%, transparent)",
    border: "color-mix(in srgb, #7094b8 36%, transparent)",
  },
] as const

const CATEGORY_MAP = new Map(CONTEXT_CATEGORIES.map((item) => [item.id, item]))

export function categoryMeta(id: ContextCategoryId): ContextCategoryMeta {
  return CATEGORY_MAP.get(id)!
}

export type ContextCategorySlice = ContextCategoryMeta & {
  tokens: number
  percent: number
}

export type TreemapTile = ContextCategorySlice & {
  x: number
  y: number
  w: number
  h: number
}

export type ContextTimelinePoint = {
  index: number
  messageID: string
  added: number
  total: number
  cacheRead: number
  cacheHitPct: number | null
  category: ContextCategoryId
  color: string
}

export type ContextBreakdown = {
  total: number
  limit: number | undefined
  ceiling: number | undefined
  trigger: number | undefined
  usagePct: number | null
  cacheHitPct: number | null
  triggerPct: number | null
  sessionSubtotal: number
  setupSubtotal: number
  categories: ContextCategorySlice[]
  sessionRows: ContextCategorySlice[]
  setupRows: ContextCategorySlice[]
  treemap: TreemapTile[]
  timeline: ContextTimelinePoint[]
  peakAdded: number
  peakIndex: number
  lastIndex: number
  lastTotal: number
}

const FILE_TOOLS = new Set([
  "read",
  "read_file",
  "write",
  "write_file",
  "edit",
  "edit_file",
  "patch",
  "apply_patch",
  "glob",
  "grep",
  "code_intel",
  "code_map",
  "symbol_edit",
  "list_dir",
  "lsp",
])

const SHELL_TOOLS = new Set(["shell", "bash", "job", "lane", "pty", "run_command"])

const SUBAGENT_TOOLS = new Set([
  "subagent",
  "task",
  "roster",
  "talk",
  "digest",
  "session_write",
  "box_read",
  "box_write",
  "context_box",
  "key_health",
  "goal_complete",
  "goal",
])

export function classifyToolCategory(name: string): ContextCategoryId {
  const lower = name.trim().toLowerCase()
  if (lower === "skill" || lower.startsWith("skill_") || lower.startsWith("skill:")) return "skills"
  if (lower === "mcp" || lower.startsWith("mcp_") || lower.startsWith("mcp__") || lower.includes("mcp:")) return "mcp"
  if (FILE_TOOLS.has(lower)) return "files"
  if (SHELL_TOOLS.has(lower)) return "shell"
  if (SUBAGENT_TOOLS.has(lower)) return "subagents"
  return "tools"
}

function estimateChars(value: unknown): number {
  if (value === undefined || value === null) return 0
  if (typeof value === "string") return value.length
  try {
    return JSON.stringify(value).length
  } catch {
    return 0
  }
}

function estimateTokens(chars: number): number {
  if (chars <= 0) return 0
  return Math.max(1, Math.round(chars / 4))
}

function tokenTotal(tokens: TokenUsageInfo | undefined): number {
  if (!tokens) return 0
  return tokens.input + tokens.output + tokens.reasoning + tokens.cache.read + tokens.cache.write
}

function computeCacheHitPct(tokens: TokenUsageInfo | undefined): number | null {
  if (!tokens) return null
  const denom = tokens.input + tokens.cache.read + tokens.cache.write
  if (denom <= 0) return null
  return (tokens.cache.read / denom) * 100
}

/** Returns messages after the newest completed compaction, matching the model-visible context. */
export function visibleContextMessages(messages: readonly SessionMessageInfo[]): SessionMessageInfo[] {
  let start = 0
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const msg = messages[i]
    if (msg.type === "compaction" && (!("status" in msg) || msg.status === "completed")) {
      start = i + 1
      break
    }
  }
  return messages.slice(start)
}

function accumulateMessage(
  msg: SessionMessageInfo,
  raw: Record<ContextCategoryId, number>,
): { turnRaw: Record<ContextCategoryId, number>; addedEst: number } {
  const turnRaw: Record<ContextCategoryId, number> = {
    files: 0,
    reasoning: 0,
    shell: 0,
    subagents: 0,
    messages: 0,
    tools: 0,
    system: 0,
    skills: 0,
    mcp: 0,
  }
  const add = (cat: ContextCategoryId, chars: number) => {
    const est = estimateTokens(chars)
    if (est <= 0) return
    turnRaw[cat] += est
    raw[cat] += est
  }

  switch (msg.type) {
    case "system": {
      add("system", estimateChars(msg.text))
      break
    }
    case "skill": {
      add("skills", estimateChars(msg.text))
      break
    }
    case "shell": {
      add("shell", estimateChars(msg.command) + estimateChars(msg.output?.output))
      break
    }
    case "user":
    case "synthetic": {
      add("messages", estimateChars("text" in msg ? msg.text : ""))
      if ("attachments" in msg && Array.isArray(msg.attachments)) {
        add("files", estimateChars(msg.attachments))
      }
      break
    }
    case "assistant": {
      for (const part of msg.content) {
        if (part.type === "reasoning") {
          add("reasoning", estimateChars(part.text))
        } else if (part.type === "text") {
          add("messages", estimateChars(part.text))
        } else if (part.type === "tool") {
          const cat = classifyToolCategory(part.name)
          const inputChars = estimateChars(part.state.input)
          const outputChars = "content" in part.state ? estimateChars(part.state.content) : 0
          const errChars = "error" in part.state ? estimateChars(part.state.error) : 0
          add(cat, inputChars + outputChars + errChars)
        }
      }
      break
    }
    default:
      break
  }

  const addedEst = Object.values(turnRaw).reduce((sum, n) => sum + n, 0)
  return { turnRaw, addedEst }
}

function dominantCategory(counts: Record<ContextCategoryId, number>): ContextCategoryId {
  let best: ContextCategoryId = "messages"
  let bestVal = 0
  for (const cat of CONTEXT_CATEGORIES) {
    const val = counts[cat.id]
    if (val > bestVal) {
      bestVal = val
      best = cat.id
    }
  }
  return best
}

/** Squarified treemap returning percentage rectangles covering `[0..100, 0..100]`. */
export function layoutTreemap(items: readonly ContextCategorySlice[]): TreemapTile[] {
  const positive = items.filter((item) => item.tokens > 0).slice().sort((a, b) => b.tokens - a.tokens)
  if (positive.length === 0) return []
  const sum = positive.reduce((acc, item) => acc + item.tokens, 0)
  if (sum <= 0) return []

  const result: TreemapTile[] = []
  let x = 0
  let y = 0
  let w = 100
  let h = 100
  let remaining = positive
  let remainingSum = sum

  while (remaining.length > 0 && w > 0.01 && h > 0.01) {
    if (remaining.length === 1) {
      result.push({ ...remaining[0], x, y, w, h })
      break
    }

    const horizontal = w >= h
    const side = horizontal ? h : w
    const areaTotal = w * h

    // Greedily build a row until adding the next item worsens the worst aspect ratio.
    let row: ContextCategorySlice[] = []
    let rowSum = 0
    let worstPrev = Number.POSITIVE_INFINITY

    for (let i = 0; i < remaining.length; i += 1) {
      const candidate = remaining[i]
      const nextSum = rowSum + candidate.tokens
      const rowArea = (nextSum / remainingSum) * areaTotal
      const strip = rowArea / side
      let worst = 0
      for (let j = 0; j <= row.length; j += 1) {
        const val = j < row.length ? row[j].tokens : candidate.tokens
        const len = Math.max(0.001, ((val / nextSum) * rowArea) / Math.max(0.001, strip))
        const ratio = Math.max(strip / len, len / strip)
        if (ratio > worst) worst = ratio
      }
      if (row.length > 0 && worst > worstPrev) break
      row = [...row, candidate]
      rowSum = nextSum
      worstPrev = worst
    }

    const frac = Math.min(1, rowSum / remainingSum)
    const thickness = horizontal ? w * frac : h * frac
    let cursor = horizontal ? y : x

    for (const item of row) {
      const share = rowSum > 0 ? item.tokens / rowSum : 0
      const span = (horizontal ? h : w) * share
      if (horizontal) {
        result.push({ ...item, x, y: cursor, w: thickness, h: span })
      } else {
        result.push({ ...item, x: cursor, y, w: span, h: thickness })
      }
      cursor += span
    }

    if (horizontal) {
      x += thickness
      w = Math.max(0, w - thickness)
    } else {
      y += thickness
      h = Math.max(0, h - thickness)
    }
    remaining = remaining.slice(row.length)
    remainingSum -= rowSum
  }

  return result
}

export function buildContextBreakdown(input: {
  messages: readonly SessionMessageInfo[]
  tokens: TokenUsageInfo | undefined
  limit: number | undefined
}): ContextBreakdown {
  const visible = visibleContextMessages(input.messages)
  const raw: Record<ContextCategoryId, number> = {
    files: 0,
    reasoning: 0,
    shell: 0,
    subagents: 0,
    messages: 0,
    tools: 0,
    system: 0,
    skills: 0,
    mcp: 0,
  }

  const timeline: ContextTimelinePoint[] = []
  let prevTotal = 0
  let runningEst = 0
  let peakAdded = 0
  let peakIndex = 0
  let stepCounter = 0

  for (const msg of visible) {
    const { turnRaw, addedEst } = accumulateMessage(msg, raw)
    runningEst += addedEst
    if (msg.type !== "assistant") continue

    stepCounter += 1
    const reported = tokenTotal(msg.tokens)
    const total = reported > 0 ? reported : runningEst
    const added = reported > 0 ? Math.max(0, reported - prevTotal) : addedEst
    prevTotal = total
    const cat = dominantCategory(turnRaw)
    const cacheRead = msg.tokens?.cache.read ?? 0

    if (added > peakAdded) {
      peakAdded = added
      peakIndex = stepCounter
    }

    timeline.push({
      index: stepCounter,
      messageID: msg.id,
      added,
      total,
      cacheRead,
      cacheHitPct: computeCacheHitPct(msg.tokens),
      category: cat,
      color: categoryMeta(cat).color,
    })
  }

  // Prefer the latest reported step/message total, falling back to estimated content size.
  const reportedTotal = tokenTotal(input.tokens)
  const estTotal = Object.values(raw).reduce((sum, n) => sum + n, 0)
  const total = reportedTotal > 0 ? reportedTotal : estTotal

  // Pin provider-reported reasoning tokens in final token space and distribute the
  // remaining context window proportionally across the other estimated categories.
  const pinnedReasoning =
    input.tokens && input.tokens.reasoning > 0 && total > 0
      ? Math.min(total, input.tokens.reasoning)
      : null
  const remainingTotal = pinnedReasoning !== null ? Math.max(0, total - pinnedReasoning) : total
  const otherRawSum = CONTEXT_CATEGORIES.reduce(
    (sum, meta) => sum + (pinnedReasoning !== null && meta.id === "reasoning" ? 0 : raw[meta.id]),
    0,
  )
  const scale = otherRawSum > 0 ? remainingTotal / otherRawSum : 0

  const categories: ContextCategorySlice[] = CONTEXT_CATEGORIES.map((meta) => {
    const tokens =
      pinnedReasoning !== null && meta.id === "reasoning"
        ? pinnedReasoning
        : scale > 0
          ? Math.round(raw[meta.id] * scale)
          : pinnedReasoning !== null
            ? 0
            : raw[meta.id]
    const percent = total > 0 ? (tokens / total) * 100 : 0
    return { ...meta, tokens, percent }
  })

  const sessionRows = categories
    .filter((item) => item.group === "session")
    .slice()
    .sort((a, b) => b.tokens - a.tokens)
  const setupRows = categories
    .filter((item) => item.group === "setup")
    .slice()
    .sort((a, b) => b.tokens - a.tokens)

  const sessionSubtotal = sessionRows.reduce((sum, item) => sum + item.tokens, 0)
  const setupSubtotal = setupRows.reduce((sum, item) => sum + item.tokens, 0)

  const limit = input.limit
  const ceiling = limit ? Math.max(1, limit - Math.max(limit * 0.15, 16000)) : undefined
  const trigger = limit && ceiling ? Math.max(1, ceiling - Math.max(8000, limit / 10)) : undefined
  const usagePct = ceiling ? Math.min(100, Math.round((total / ceiling) * 100)) : null
  const triggerPct = limit && trigger ? Math.min(98, Math.max(2, (trigger / limit) * 100)) : null

  const last = timeline.at(-1)
  return {
    total,
    limit,
    ceiling,
    trigger,
    usagePct,
    cacheHitPct: computeCacheHitPct(input.tokens),
    triggerPct,
    sessionSubtotal,
    setupSubtotal,
    categories,
    sessionRows,
    setupRows,
    treemap: layoutTreemap(categories),
    timeline,
    peakAdded,
    peakIndex,
    lastIndex: last?.index ?? 0,
    lastTotal: last?.total ?? total,
  }
}

export function formatCompactTokens(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return "0"
  if (value >= 1_000_000) {
    const m = value / 1_000_000
    return `${m >= 10 ? m.toFixed(1) : m.toFixed(2).replace(/0$/, "")}M`
  }
  if (value >= 1_000) {
    const k = value / 1_000
    return `${k >= 10 ? Math.round(k) : k.toFixed(1).replace(/\.0$/, "")}k`
  }
  return String(Math.round(value))
}

export function formatSharePercent(percent: number): string {
  if (percent <= 0) return "0%"
  if (percent < 0.1) return "<0.1%"
  if (percent < 1) return `${percent.toFixed(1)}%`
  return `${Math.round(percent)}%`
}
