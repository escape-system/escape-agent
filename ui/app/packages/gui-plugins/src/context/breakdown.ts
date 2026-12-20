import type { ComponentProps } from "solid-js"
import type { Icon } from "@escape/ui/icon"
import type { SessionMessageInfo, TokenUsageInfo } from "@escape/client/promise"

type IconName = ComponentProps<typeof Icon>["name"]

export type ContextCategoryId =
  | "shell"
  | "subagents"
  | "codemode"
  | "files"
  | "media"
  | "messages"
  | "reasoning"
  | "skills"
  | "tools"
  | "mcp"
  | "system"
  | "unattributed"

export type ContextGroupId = "session" | "setup" | "other"

export type ContextCategoryMeta = {
  id: ContextCategoryId
  group: ContextGroupId
  labelKey: string
  shortKey: string
  icon: IconName
  /** Vivid dot / bar / rail accent (matched to OpenCode v2 palette). */
  color: string
  /** High-contrast lifted icon tint for dark/light treemap tiles. */
  iconColor: string
  /** Muted charcoal-tinted treemap fill. */
  bg: string
  /** Soft category-tinted border for treemap tiles. */
  border: string
}

export const CONTEXT_CATEGORIES: readonly ContextCategoryMeta[] = [
  {
    id: "shell",
    group: "session",
    labelKey: "category.shell",
    shortKey: "category.shell",
    icon: "outline-console",
    color: "#3ec18d",
    iconColor: "#78d9b2",
    bg: "color-mix(in srgb, var(--v2-background-bg-layer-02, #1b1c20) 87%, #3ec18d 13%)",
    border: "color-mix(in srgb, var(--v2-border-border-base, #2e3038) 76%, #3ec18d 24%)",
  },
  {
    id: "subagents",
    group: "session",
    labelKey: "category.subagents",
    shortKey: "category.subagents",
    icon: "branch-out",
    color: "#a78ee0",
    iconColor: "#cbb9f2",
    bg: "color-mix(in srgb, var(--v2-background-bg-layer-02, #1b1c20) 86%, #a78ee0 14%)",
    border: "color-mix(in srgb, var(--v2-border-border-base, #2e3038) 76%, #a78ee0 24%)",
  },
  {
    id: "codemode",
    group: "session",
    labelKey: "category.codemode",
    shortKey: "category.codemode",
    icon: "code",
    color: "#7eaec4",
    iconColor: "#a8cadb",
    bg: "color-mix(in srgb, var(--v2-background-bg-layer-02, #1b1c20) 88%, #7eaec4 12%)",
    border: "color-mix(in srgb, var(--v2-border-border-base, #2e3038) 76%, #7eaec4 24%)",
  },
  {
    id: "files",
    group: "session",
    labelKey: "category.files",
    shortKey: "category.files",
    icon: "file-document",
    color: "#52b4c9",
    iconColor: "#8ed0df",
    bg: "color-mix(in srgb, var(--v2-background-bg-layer-02, #1b1c20) 87%, #52b4c9 13%)",
    border: "color-mix(in srgb, var(--v2-border-border-base, #2e3038) 76%, #52b4c9 24%)",
  },
  {
    id: "media",
    group: "session",
    labelKey: "category.media",
    shortKey: "category.media",
    icon: "photo",
    color: "#d99262",
    iconColor: "#ebb791",
    bg: "color-mix(in srgb, var(--v2-background-bg-layer-02, #1b1c20) 88%, #d99262 12%)",
    border: "color-mix(in srgb, var(--v2-border-border-base, #2e3038) 76%, #d99262 24%)",
  },
  {
    id: "messages",
    group: "session",
    labelKey: "category.messages",
    shortKey: "category.messages",
    icon: "speech-bubble",
    color: "#c5c1d6",
    iconColor: "#dfdce9",
    bg: "color-mix(in srgb, var(--v2-background-bg-layer-02, #1b1c20) 91%, #c5c1d6 9%)",
    border: "color-mix(in srgb, var(--v2-border-border-base, #2e3038) 80%, #c5c1d6 20%)",
  },
  {
    id: "reasoning",
    group: "session",
    labelKey: "category.reasoning",
    shortKey: "category.reasoning",
    icon: "outline-brain",
    color: "#d6ad58",
    iconColor: "#e8ca86",
    bg: "color-mix(in srgb, var(--v2-background-bg-layer-02, #1b1c20) 88%, #d6ad58 12%)",
    border: "color-mix(in srgb, var(--v2-border-border-base, #2e3038) 78%, #d6ad58 22%)",
  },
  {
    id: "skills",
    group: "setup",
    labelKey: "category.skills",
    shortKey: "category.skills",
    icon: "graduation-cap",
    color: "#cf8eb8",
    iconColor: "#e3b5d3",
    bg: "color-mix(in srgb, var(--v2-background-bg-layer-02, #1b1c20) 85%, #cf8eb8 15%)",
    border: "color-mix(in srgb, var(--v2-border-border-base, #2e3038) 76%, #cf8eb8 24%)",
  },
  {
    id: "tools",
    group: "setup",
    labelKey: "category.tools",
    shortKey: "category.toolsShort",
    icon: "bullet-list",
    color: "#8098d4",
    iconColor: "#aebee8",
    bg: "color-mix(in srgb, var(--v2-background-bg-layer-02, #1b1c20) 87%, #8098d4 13%)",
    border: "color-mix(in srgb, var(--v2-border-border-base, #2e3038) 76%, #8098d4 24%)",
  },
  {
    id: "mcp",
    group: "setup",
    labelKey: "category.mcp",
    shortKey: "category.mcpShort",
    icon: "mcp",
    color: "#72b8c7",
    iconColor: "#a2d3de",
    bg: "color-mix(in srgb, var(--v2-background-bg-layer-02, #1b1c20) 86%, #72b8c7 14%)",
    border: "color-mix(in srgb, var(--v2-border-border-base, #2e3038) 76%, #72b8c7 24%)",
  },
  {
    id: "system",
    group: "setup",
    labelKey: "category.system",
    shortKey: "category.system",
    icon: "sliders",
    color: "#8a91a2",
    iconColor: "#aeb5c4",
    bg: "color-mix(in srgb, var(--v2-background-bg-layer-02, #1b1c20) 92%, #8a91a2 8%)",
    border: "color-mix(in srgb, var(--v2-border-border-base, #2e3038) 84%, #8a91a2 16%)",
  },
  {
    id: "unattributed",
    group: "other",
    labelKey: "category.unattributed",
    shortKey: "category.unattributed",
    icon: "outline-dots",
    color: "#7e8291",
    iconColor: "#a4a8b5",
    bg: "color-mix(in srgb, var(--v2-background-bg-base, #131316) 80%, var(--v2-background-bg-layer-02, #1b1c20) 20%)",
    border: "var(--v2-border-border-weak, #25272d)",
  },
] as const

const CATEGORY_MAP = new Map(CONTEXT_CATEGORIES.map((item) => [item.id, item]))
const SESSION_OR_SETUP = CONTEXT_CATEGORIES.filter((item) => item.group !== "other")
const SMALL_TILE_KEY = "__small"
export const CONTEXT_SMALL_KEY = SMALL_TILE_KEY

export function categoryMeta(id: ContextCategoryId): ContextCategoryMeta {
  return CATEGORY_MAP.get(id) ?? CATEGORY_MAP.get("unattributed")!
}

export type ContextDrilldownItem = {
  id: string
  messageID: string
  label: string
  tokens: number
}

export type ContextCategorySlice = ContextCategoryMeta & {
  tokens: number
  percent: number
  /** Share of tool input tokens vs total (populated on `codemode` when > 0). */
  inputPct?: number
  /** Number of items contributing to this category. */
  count?: number
  /** Top contributing items for inline ledger drilldown. */
  items?: ContextDrilldownItem[]
}

export type TreemapTile = ContextCategorySlice & {
  tileID: string
  isSmall?: boolean
  isOther?: boolean
  smallAllSetup?: boolean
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
  prompt: number
  cacheHitPct: number | null
  category: ContextCategoryId
  categories: ContextCategoryId[]
  color: string
}

export type TimelineBin = {
  index: number
  added: number
  heightPct: number
  category: ContextCategoryId
  categories: Set<ContextCategoryId>
  hasSmall: boolean
  isPeak: boolean
  cacheRead: number
  prompt: number
  cachePct: number
  hadMiss: boolean
}

export type ContextMediaSummary = {
  count: number
  bytes: number
}

export type ContextBreakdown = {
  total: number
  estimatedTotal: number
  isEstimated: boolean
  limit: number | undefined
  ceiling: number | undefined
  trigger: number | undefined
  usagePct: number | null
  overflow: boolean
  cacheHitPct: number | null
  lastCachePct: number | null
  cacheStepCount: number
  cacheMissCount: number
  cacheLow: boolean
  cacheDrop: { step: number; fromPct: number; toPct: number } | null
  sessCacheRead: number
  sessCacheIn: number
  sessCacheWrite: number
  triggerPct: number | null
  sessionSubtotal: number
  setupSubtotal: number
  unattributedTokens: number
  showUnattributedRow: boolean
  media: ContextMediaSummary
  categories: ContextCategorySlice[]
  railSegments: ContextCategorySlice[]
  sessionRows: ContextCategorySlice[]
  setupRows: ContextCategorySlice[]
  smallSet: Set<ContextCategoryId>
  treemap: TreemapTile[]
  timeline: ContextTimelinePoint[]
  peakAdded: number
  peakIndex: number
  firstIndex: number
  firstTotal: number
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

const CODEMODE_TOOLS = new Set(["execute", "code_mode", "codemode", "eval", "repl", "script"])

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
  if (CODEMODE_TOOLS.has(lower)) return "codemode"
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

function promptTokensOf(tokens: TokenUsageInfo | undefined): number {
  if (!tokens) return 0
  return tokens.input + tokens.cache.read + tokens.cache.write
}

function computeCacheHitPct(tokens: TokenUsageInfo | undefined): number | null {
  if (!tokens) return null
  const denom = promptTokensOf(tokens)
  if (denom <= 0) return null
  return (tokens.cache.read / denom) * 100
}

function truncateLabel(value: string, max = 56): string {
  const single = value.replace(/\s+/g, " ").trim()
  if (single.length <= max) return single
  return `${single.slice(0, max - 1)}…`
}

function toolItemLabel(name: string, input: unknown): string {
  if (input && typeof input === "object" && !Array.isArray(input)) {
    const rec = input as Record<string, unknown>
    for (const key of ["filePath", "path", "target", "command", "pattern", "query", "name", "description", "url"]) {
      const val = rec[key]
      if (typeof val === "string" && val.trim()) {
        return truncateLabel(`${name} · ${val}`)
      }
    }
  }
  return name
}

function emptyRawMap(): Record<ContextCategoryId, number> {
  return {
    shell: 0,
    subagents: 0,
    codemode: 0,
    files: 0,
    media: 0,
    messages: 0,
    reasoning: 0,
    skills: 0,
    tools: 0,
    mcp: 0,
    system: 0,
    unattributed: 0,
  }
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

function extractMediaStats(msg: SessionMessageInfo): { count: number; bytes: number } {
  let count = 0
  let bytes = 0
  const inspectFile = (raw: unknown) => {
    if (!raw || typeof raw !== "object") return
    const rec = raw as Record<string, unknown>
    const mime = typeof rec.mime === "string" ? rec.mime.toLowerCase() : ""
    const data = typeof rec.data === "string" ? rec.data : typeof rec.uri === "string" ? rec.uri : ""
    if (!data) return
    const isMedia = mime.startsWith("image/") || mime === "application/pdf" || data.startsWith("data:image/") || data.startsWith("data:application/pdf")
    if (!isMedia) return
    count += 1
    const comma = data.indexOf(",")
    const payload = comma >= 0 ? data.length - comma - 1 : data.length
    bytes += Math.round((payload * 3) / 4)
  }

  if (msg.type === "user" && "files" in msg && Array.isArray(msg.files)) {
    for (const file of msg.files) inspectFile(file)
  } else if (msg.type === "user" && "attachments" in msg && Array.isArray(msg.attachments)) {
    for (const file of msg.attachments) inspectFile(file)
  } else if (msg.type === "assistant") {
    for (const part of msg.content) {
      if (part.type === "tool" && "content" in part.state && Array.isArray(part.state.content)) {
        for (const item of part.state.content) {
          if (item && typeof item === "object" && "type" in item && item.type === "file") {
            inspectFile(item)
          }
        }
      }
    }
  }
  return { count, bytes }
}

function accumulateMessage(
  msg: SessionMessageInfo,
  raw: Record<ContextCategoryId, number>,
  items: Record<ContextCategoryId, ContextDrilldownItem[]>,
  counters: { codeModeIn: number; codeModeOut: number; mediaCount: number; mediaBytes: number },
): { turnRaw: Record<ContextCategoryId, number>; addedEst: number } {
  const turnRaw = emptyRawMap()
  const add = (cat: ContextCategoryId, chars: number, label?: string, id?: string) => {
    const est = estimateTokens(chars)
    if (est <= 0) return
    turnRaw[cat] += est
    raw[cat] += est
    if (label && id) {
      items[cat].push({ id, messageID: msg.id, label, tokens: est })
    }
  }

  const media = extractMediaStats(msg)
  if (media.count > 0) {
    counters.mediaCount += media.count
    counters.mediaBytes += media.bytes
    add("media", Math.max(400, media.bytes / 16), `${media.count} media`, `${msg.id}:media`)
  }

  switch (msg.type) {
    case "system": {
      add("system", estimateChars(msg.text), truncateLabel(msg.text || "System prompt"), `${msg.id}:sys`)
      break
    }
    case "skill": {
      const label = "name" in msg && typeof msg.name === "string" && msg.name ? msg.name : "Skill"
      add("skills", estimateChars(msg.text), label, `${msg.id}:skill`)
      break
    }
    case "shell": {
      add("shell", estimateChars(msg.command) + estimateChars(msg.output?.output), truncateLabel(msg.command || "shell"), `${msg.id}:sh`)
      break
    }
    case "user":
    case "synthetic": {
      const text = "text" in msg && typeof msg.text === "string" ? msg.text : ""
      add("messages", estimateChars(text), truncateLabel(text || "User message"), `${msg.id}:msg`)
      if ("attachments" in msg && Array.isArray(msg.attachments)) {
        add("files", estimateChars(msg.attachments), `${msg.attachments.length} attachment(s)`, `${msg.id}:att`)
      }
      break
    }
    case "assistant": {
      let msgReasoningChars = 0
      let msgReasoningPreview = ""
      let msgTextChars = 0
      let msgTextPreview = ""
      for (const part of msg.content) {
        if (part.type === "reasoning") {
          const chars = estimateChars(part.text)
          msgReasoningChars += chars
          if (!msgReasoningPreview && part.text.trim()) msgReasoningPreview = part.text
        } else if (part.type === "text") {
          const chars = estimateChars(part.text)
          msgTextChars += chars
          if (!msgTextPreview && part.text.trim()) msgTextPreview = part.text
        } else if (part.type === "tool") {
          const cat = classifyToolCategory(part.name)
          const inputChars = estimateChars(part.state.input)
          const outputChars = "content" in part.state ? estimateChars(part.state.content) : 0
          const errChars = "error" in part.state ? estimateChars(part.state.error) : 0
          if (cat === "codemode") {
            counters.codeModeIn += estimateTokens(inputChars)
            counters.codeModeOut += estimateTokens(outputChars + errChars)
          }
          add(
            cat,
            inputChars + outputChars + errChars,
            toolItemLabel(part.name, part.state.input),
            `${msg.id}:${part.id}`,
          )
        }
      }
      if (msgReasoningChars > 0) {
        add("reasoning", msgReasoningChars, truncateLabel(msgReasoningPreview || "Reasoning"), `${msg.id}:rsn`)
      }
      if (msgTextChars > 0) {
        add("messages", msgTextChars, truncateLabel(msgTextPreview || "Assistant reply"), `${msg.id}:txt`)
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
  for (const cat of SESSION_OR_SETUP) {
    const val = counts[cat.id]
    if (val > bestVal) {
      bestVal = val
      best = cat.id
    }
  }
  return best
}

const CANON_W = 480
const CANON_H = 96

/** Squarified treemap returning percentage rectangles covering `[0..100, 0..100]`. */
export function layoutTreemap(
  items: readonly ContextCategorySlice[],
  w0 = CANON_W,
  h0 = CANON_H,
): TreemapTile[] {
  const positive = items
    .filter((item) => item.tokens > 0)
    .slice()
    .sort((a, b) => b.tokens - a.tokens)
  if (positive.length === 0) return []
  const sum = positive.reduce((acc, item) => acc + item.tokens, 0)
  if (sum <= 0 || w0 <= 0 || h0 <= 0) return []

  const result: TreemapTile[] = []
  let x = 0
  let y = 0
  let w = w0
  let h = h0
  let remaining = positive
  let remainingSum = sum

  while (remaining.length > 0 && w > 0.01 && h > 0.01) {
    if (remaining.length === 1) {
      const only = remaining[0]
      result.push({
        ...only,
        tileID: `tile-${only.id}`,
        x: (x / w0) * 100,
        y: (y / h0) * 100,
        w: (w / w0) * 100,
        h: (h / h0) * 100,
      })
      break
    }

    const horizontal = w >= h
    const side = horizontal ? h : w
    const areaTotal = w * h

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
        result.push({
          ...item,
          tileID: `tile-${item.id}`,
          x: (x / w0) * 100,
          y: (cursor / h0) * 100,
          w: (thickness / w0) * 100,
          h: (span / h0) * 100,
        })
      } else {
        result.push({
          ...item,
          tileID: `tile-${item.id}`,
          x: (cursor / w0) * 100,
          y: (y / h0) * 100,
          w: (span / w0) * 100,
          h: (thickness / h0) * 100,
        })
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

function buildTreemapWithFolding(
  known: readonly ContextCategorySlice[],
  unattributedTokens: number,
  total: number,
): { tiles: TreemapTile[]; smallSet: Set<ContextCategoryId> } {
  const denom = Math.max(1, total)
  const main: ContextCategorySlice[] = []
  const smallSet = new Set<ContextCategoryId>()
  let smallSum = 0
  let smallAllSetup = true

  for (const slice of known) {
    if (slice.tokens <= 0) continue
    if (slice.tokens / denom < 0.018) {
      smallSet.add(slice.id)
      smallSum += slice.tokens
      if (slice.group !== "setup") smallAllSetup = false
      continue
    }
    main.push(slice)
  }

  const smallPct = (smallSum / denom) * 100
  if (smallSum > 0 && smallSum / denom >= 0.008) {
    main.push({
      ...categoryMeta("system"),
      id: "system",
      labelKey: smallAllSetup ? "map.setup" : "map.other",
      shortKey: smallAllSetup ? "map.setup" : "map.other",
      icon: smallAllSetup ? "bullet-list" : "outline-dots",
      tokens: smallSum,
      percent: smallPct,
    })
  }

  const includeUnattr = unattributedTokens > 0 && unattributedTokens / denom >= 0.015
  const unattrFrac = includeUnattr
    ? Math.min(0.65, unattributedTokens / Math.max(1, main.reduce((s, c) => s + c.tokens, 0) + unattributedTokens))
    : 0
  const knownPctW = (1 - unattrFrac) * 100

  const tiles = layoutTreemap(main).map((tile) => {
    const isFolded = smallSum > 0 && tile.tokens === smallSum && (tile.labelKey === "map.setup" || tile.labelKey === "map.other")
    return {
      ...tile,
      tileID: isFolded ? "tile-small" : tile.tileID,
      isSmall: isFolded,
      smallAllSetup: isFolded ? smallAllSetup : undefined,
      x: (tile.x / 100) * knownPctW,
      w: (tile.w / 100) * knownPctW,
    }
  })

  if (includeUnattr) {
    tiles.push({
      ...categoryMeta("unattributed"),
      tileID: "tile-unattributed",
      isOther: true,
      tokens: unattributedTokens,
      percent: (unattributedTokens / denom) * 100,
      x: knownPctW,
      y: 0,
      w: 100 - knownPctW,
      h: 100,
    })
  }

  return { tiles, smallSet }
}

export function buildContextBreakdown(input: {
  messages: readonly SessionMessageInfo[]
  tokens: TokenUsageInfo | undefined
  limit: number | undefined
}): ContextBreakdown {
  const visible = visibleContextMessages(input.messages)
  const raw = emptyRawMap()
  const itemsByCat: Record<ContextCategoryId, ContextDrilldownItem[]> = {
    shell: [],
    subagents: [],
    codemode: [],
    files: [],
    media: [],
    messages: [],
    reasoning: [],
    skills: [],
    tools: [],
    mcp: [],
    system: [],
    unattributed: [],
  }
  const counters = { codeModeIn: 0, codeModeOut: 0, mediaCount: 0, mediaBytes: 0 }

  const timeline: ContextTimelinePoint[] = []
  let prevTotal = 0
  let runningEst = 0
  let peakAdded = 0
  let peakIndex = 0
  let stepCounter = 0

  let sessCacheRead = 0
  let sessCacheIn = 0
  let sessCacheWrite = 0
  let cacheStepCount = 0
  let cacheMissCount = 0

  for (const msg of visible) {
    const { turnRaw, addedEst } = accumulateMessage(msg, raw, itemsByCat, counters)
    runningEst += addedEst
    if (msg.type !== "assistant") continue

    stepCounter += 1
    const reported = tokenTotal(msg.tokens)
    const prompt = promptTokensOf(msg.tokens)
    const total = reported > 0 ? reported : runningEst
    const added = reported > 0 ? Math.max(0, reported - prevTotal) : addedEst
    prevTotal = total
    const cat = stepCounter === 1 && reported > 0 ? "system" : dominantCategory(turnRaw)
    const touched = SESSION_OR_SETUP.filter((meta) => turnRaw[meta.id] > 0).map((meta) => meta.id)
    if (touched.length === 0) touched.push(cat)
    const cacheRead = msg.tokens?.cache.read ?? 0
    const hitPct = computeCacheHitPct(msg.tokens)

    if (prompt > 0 && msg.tokens) {
      cacheStepCount += 1
      sessCacheRead += msg.tokens.cache.read
      sessCacheIn += msg.tokens.input
      sessCacheWrite += msg.tokens.cache.write
      if (stepCounter > 1 && msg.tokens.cache.read / prompt < 0.5) cacheMissCount += 1
    }

    if (added > peakAdded && (stepCounter > 1 || visible.length <= 3)) {
      peakAdded = added
      peakIndex = stepCounter
    }

    timeline.push({
      index: stepCounter,
      messageID: msg.id,
      added,
      total,
      cacheRead,
      prompt: prompt > 0 ? prompt : total,
      cacheHitPct: hitPct,
      category: cat,
      categories: touched,
      color: categoryMeta(cat).color,
    })
  }

  if (peakAdded <= 0 && timeline.length > 0) {
    peakAdded = timeline[0].added
    peakIndex = timeline[0].index
  }

  const reportedTotal = tokenTotal(input.tokens)
  const estTotal = SESSION_OR_SETUP.reduce((sum, meta) => sum + raw[meta.id], 0)
  const isEstimated = reportedTotal <= 0 && estTotal > 0
  const total = reportedTotal > 0 ? reportedTotal : estTotal

  const pinnedReasoning =
    input.tokens && input.tokens.reasoning > 0 && total > 0
      ? Math.min(total, input.tokens.reasoning)
      : null

  // When provider reports a much larger token count than local estimates (e.g. hidden tool catalog /
  // server framing), attribute the known parts proportionally only when close; otherwise keep the
  // known categories honest and surface the gap as `unattributed`.
  const otherRawSum = SESSION_OR_SETUP.reduce(
    (sum, meta) => sum + (pinnedReasoning !== null && meta.id === "reasoning" ? 0 : raw[meta.id]),
    0,
  )
  const remainingTotal = pinnedReasoning !== null ? Math.max(0, total - pinnedReasoning) : total
  const scale = otherRawSum > 0 ? remainingTotal / otherRawSum : 0
  const unattributedTokens =
    reportedTotal > 0 && estTotal === 0 && total > 0
      ? Math.max(0, total - (pinnedReasoning ?? 0))
      : 0

  const categories: ContextCategorySlice[] = SESSION_OR_SETUP.map((meta) => {
    const rawTok = raw[meta.id]
    const tokens =
      pinnedReasoning !== null && meta.id === "reasoning"
        ? pinnedReasoning
        : scale > 0
          ? Math.round(rawTok * scale)
          : 0
    const percent = total > 0 ? (tokens / total) * 100 : 0
    const sortedItems = itemsByCat[meta.id]
      .slice()
      .sort((a, b) => b.tokens - a.tokens)
      .slice(0, 40)
      .map((item) => ({
        ...item,
        tokens:
          rawTok > 0 && tokens > 0
            ? Math.max(1, Math.round((item.tokens / rawTok) * tokens))
            : item.tokens,
      }))
    const slice: ContextCategorySlice = {
      ...meta,
      tokens,
      percent,
      count: itemsByCat[meta.id].length,
      items: sortedItems,
    }
    if (meta.id === "codemode" && counters.codeModeIn + counters.codeModeOut > 0) {
      slice.inputPct = Math.round((counters.codeModeIn / (counters.codeModeIn + counters.codeModeOut)) * 100)
    }
    return slice
  })

  const sessionRows = categories
    .filter((item) => item.group === "session" && item.tokens > 0)
    .slice()
    .sort((a, b) => b.tokens - a.tokens)
  const setupRows = categories
    .filter((item) => item.group === "setup" && item.tokens > 0)
    .slice()
    .sort((a, b) => b.tokens - a.tokens)

  const sessionSubtotal = sessionRows.reduce((sum, item) => sum + item.tokens, 0)
  const setupSubtotal = setupRows.reduce((sum, item) => sum + item.tokens, 0)

  const limit = input.limit
  const ceiling = limit ? Math.max(1, limit - Math.max(limit * 0.15, 16000)) : undefined
  const trigger = limit && ceiling ? Math.max(1, ceiling - Math.max(8000, limit / 10)) : undefined
  const usagePct = limit && limit > 0 ? Math.min(100, Math.round((total / limit) * 100)) : null
  const overflow = Boolean(limit && limit > 0 && total >= limit)
  const triggerPct = limit && trigger ? Math.min(98, Math.max(2, (trigger / limit) * 100)) : null

  const railDenom = limit && limit > 0 ? Math.max(limit, total) : Math.max(1, total)
  const railSegments = categories
    .filter((c) => c.tokens > 0 && c.tokens / railDenom >= 0.0025)
    .slice()
    .sort((a, b) => b.tokens - a.tokens)

  if (unattributedTokens > 0 && unattributedTokens / railDenom >= 0.0025) {
    railSegments.push({
      ...categoryMeta("unattributed"),
      tokens: unattributedTokens,
      percent: total > 0 ? (unattributedTokens / total) * 100 : 0,
    })
  }

  const { tiles, smallSet } = buildTreemapWithFolding(categories, unattributedTokens, total)
  const sessDenom = sessCacheIn + sessCacheRead + sessCacheWrite
  const cacheHitPct = sessDenom > 0 ? (sessCacheRead / sessDenom) * 100 : computeCacheHitPct(input.tokens)
  const lastCachePct = computeCacheHitPct(input.tokens)
  const cacheLow = cacheStepCount >= 3 && cacheHitPct !== null && cacheHitPct < 50
  let cacheDrop: { step: number; fromPct: number; toPct: number } | null = null
  for (let i = 1; i < timeline.length; i++) {
    const prevPct = timeline[i - 1]!.cacheHitPct
    const curPct = timeline[i]!.cacheHitPct
    if (prevPct !== null && curPct !== null && prevPct - curPct >= 25) {
      cacheDrop = { step: timeline[i]!.index, fromPct: Math.round(prevPct), toPct: Math.round(curPct) }
    }
  }

  const first = timeline[0]
  const last = timeline.at(-1)
  return {
    total,
    estimatedTotal: estTotal,
    isEstimated,
    limit,
    ceiling,
    trigger,
    usagePct,
    overflow,
    cacheHitPct,
    lastCachePct,
    cacheStepCount,
    cacheMissCount,
    cacheLow,
    cacheDrop,
    sessCacheRead,
    sessCacheIn,
    sessCacheWrite,
    triggerPct,
    sessionSubtotal,
    setupSubtotal,
    unattributedTokens,
    showUnattributedRow: unattributedTokens >= Math.max(400, total * 0.015),
    media: { count: counters.mediaCount, bytes: counters.mediaBytes },
    categories,
    railSegments,
    sessionRows,
    setupRows,
    smallSet,
    treemap: tiles,
    timeline,
    peakAdded,
    peakIndex,
    firstIndex: first?.index ?? 1,
    firstTotal: first?.total ?? 0,
    lastIndex: last?.index ?? 0,
    lastTotal: last?.total ?? total,
  }
}

export function binTimelinePoints(
  points: readonly ContextTimelinePoint[],
  smallSet: ReadonlySet<ContextCategoryId>,
  maxCols: number,
): TimelineBin[] {
  const n = points.length
  if (n === 0) return []
  const cols = Math.max(1, Math.min(maxCols, n))
  const bins: TimelineBin[] = []

  for (let b = 0; b < cols; b += 1) {
    const s0 = Math.floor((b / cols) * n)
    const s1 = Math.min(n, Math.max(s0 + 1, Math.floor(((b + 1) / cols) * n)))
    const catTotals = new Map<ContextCategoryId, number>()
    const categories = new Set<ContextCategoryId>()
    let hasSmall = false
    let addedSum = 0
    let cacheRead = 0
    let prompt = 0
    let hadMiss = false

    for (let i = s0; i < s1; i += 1) {
      const pt = points[i]
      const val = i === 0 ? Math.max(0, pt.total) : Math.max(0, pt.added)
      addedSum += val
      cacheRead += pt.cacheRead
      prompt += pt.prompt
      if (i > 0 && pt.prompt > 0 && pt.cacheRead / pt.prompt < 0.5) hadMiss = true
      const primary = pt.category
      catTotals.set(primary, (catTotals.get(primary) ?? 0) + (val || 1))
      for (const c of pt.categories) {
        categories.add(c)
        if (smallSet.has(c)) hasSmall = true
      }
      if (smallSet.has(primary)) hasSmall = true
    }

    let bestCat: ContextCategoryId = "messages"
    let bestVal = -1
    for (const [k, v] of catTotals) {
      if (v > bestVal) {
        bestVal = v
        bestCat = k
      }
    }

    bins.push({
      index: points[s1 - 1].index,
      added: addedSum,
      heightPct: 0,
      category: bestCat,
      categories,
      hasSmall,
      isPeak: false,
      cacheRead,
      prompt,
      cachePct: prompt > 0 ? Math.max(0, Math.min(100, (cacheRead / prompt) * 100)) : 0,
      hadMiss,
    })
  }

  let peak = 0
  let peakIdx = 0
  const startIdx = cols >= 4 ? 1 : 0
  for (let b = startIdx; b < cols; b += 1) {
    if (bins[b].added > peak) {
      peak = bins[b].added
      peakIdx = b
    }
  }
  if (peak <= 0) {
    peak = Math.max(1, bins[0].added)
    peakIdx = 0
  }
  for (let b = 0; b < cols; b += 1) {
    bins[b].heightPct = bins[b].added > 0 ? Math.max(7, Math.min(100, (bins[b].added / peak) * 100)) : 0
    bins[b].isPeak = b === peakIdx && bins[b].added > 0
  }
  return bins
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

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B"
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`
  return `${Math.round(bytes)} B`
}

export function formatSharePercent(percent: number): string {
  if (percent <= 0) return "0%"
  if (percent < 0.1) return "<0.1%"
  if (percent < 1) return `${percent.toFixed(1)}%`
  return `${Math.round(percent)}%`
}
