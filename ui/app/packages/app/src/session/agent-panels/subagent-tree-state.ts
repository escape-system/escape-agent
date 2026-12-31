import {
  LEGACY_PERSISTENCE_KEYS,
  PERSISTENCE_KEYS,
  readWithLegacyFallback,
  writePersistedKey,
} from "@/runtime/persistence/keys"
import type { ObserverBudget, ObserverRepair, SubagentNode, SubagentTree } from "./agent-wire"
import type { ObserverEscalation } from "./agent-events"
import type { Fetched } from "./agent-queries"

/**
 * Pure state helpers for the Agent Panels control bar, subagent tree, and
 * observer popover (`docs/13-ui.md`).
 *
 * Keeping decisions pure makes them directly testable under `--conditions=solid`
 * where `solid-js/web` resolves to Solid's server build.
 */

/** Where the user's explicit open/closed choice is stored. */
export const SUBAGENT_TREE_STORAGE_KEY = PERSISTENCE_KEYS.subagentTreeCollapsed

/**
 * Previous key from the inline-expanded header release. Ignored on read so the
 * unified Agent Control Bar starts cleanly CLOSED on initial load instead of
 * forcing a popover open over the transcript.
 */
export const LEGACY_SUBAGENT_TREE_STORAGE_KEY = LEGACY_PERSISTENCE_KEYS.subagentTreeCollapsedV3

/**
 * Whether the subagent tree popover starts closed.
 *
 * Defaults to CLOSED (`true`) unless the current storage key explicitly records
 * `"false"`. Legacy v3 keys are ignored; v4 legacy keys are read as fallback.
 */
export function readSubagentTreeCollapsed(
  storage: Pick<Storage, "getItem"> | undefined = typeof localStorage === "undefined" ? undefined : localStorage,
): boolean {
  if (!storage) return true

  return (
    readWithLegacyFallback(
      storage,
      SUBAGENT_TREE_STORAGE_KEY,
      LEGACY_PERSISTENCE_KEYS.subagentTreeCollapsed,
    ) !== "false"
  )
}

/** Records an explicit choice so it survives the next mount. */
export function writeSubagentTreeCollapsed(
  collapsed: boolean,
  storage: Pick<Storage, "setItem"> | undefined = typeof localStorage === "undefined" ? undefined : localStorage,
) {
  writePersistedKey(storage, SUBAGENT_TREE_STORAGE_KEY, String(collapsed))
}

/**
 * The tree's nodes without its root. The root is the family's own session, not a subagent, so
 * every count and badge in the bar and mobile sheet describes these nodes only.
 *
 * `rootID` comes from the response; when a server omits it the root is the first node of the
 * server's DFS order, so the count falls back to `nodes.length - 1`.
 */
export function subagentNodes(nodes: readonly SubagentNode[], rootID?: string): readonly SubagentNode[] {
  if (!rootID) return nodes.slice(1)

  return nodes.filter((node) => node.id !== rootID)
}

/** How many subagents the tree holds: the family total excluding its root. */
export function subagentCount(nodes: readonly SubagentNode[], rootID?: string): number {
  return subagentNodes(nodes, rootID).length
}

/** Whether a subagent node is currently running/busy. */
export function isNodeBusy(node: Pick<SubagentNode, "state" | "busy">): boolean {
  return node.state === "busy" || node.busy === true
}

/** Subagents in the given states, with the family root excluded like every other count here. */
export function subagentCountIn(
  nodes: readonly SubagentNode[],
  states: readonly SubagentNode["state"][],
  rootID?: string,
): number {
  const includeBusy = states.includes("busy")
  return subagentNodes(nodes, rootID).filter(
    (node) => states.includes(node.state) || (includeBusy && node.busy === true),
  ).length
}

/**
 * How the bar explains a missing tree. Presence means "render the notice"; `detail` is the raw
 * reason, exposed as a `data-` attribute rather than text so no untranslated server string is
 * printed in a localized surface.
 */
export type SubagentTreeNotice = { detail?: string }

/**
 * Why the strip has no list to show, or `undefined` when it has one. A tree that is not loaded
 * yet, or a session with no subagents, explains nothing. A request the server refused
 * (401/403/503) or that failed outright does, so the surface never disappears in silence.
 */
export function subagentTreeNotice(input: {
  isError?: boolean
  error?: unknown
  data?: Fetched<SubagentTree>
}): SubagentTreeNotice | undefined {
  if (input.isError) {
    const message = input.error instanceof Error ? input.error.message.trim() : ""

    return message ? { detail: message } : {}
  }
  const data = input.data
  if (!data || data.available) return undefined
  // "no session" is the panel's own placeholder, not a failure the user should read.
  const reason = data.reason.trim()
  if (!reason || reason === "no session") return undefined

  return { detail: reason }
}

/** Semantic summary of the observer's budget + escalation state. */
export type ObserverBudgetStatus = "exhausted" | "target_capped" | "active" | "idle"

/**
 * Resolves the authoritative root exhaustion flag.
 *
 * When a fresh budget snapshot explicitly reports `exhausted: false`, any stale
 * `observer.escalated` latch is ignored so the UI never displays "budget
 * exhausted" while the rolling counter still has room (e.g. `3/5` or a single
 * capped target).
 */
export function isObserverRootExhausted(
  budget: ObserverBudget | undefined,
  escalation: ObserverEscalation | undefined,
): boolean {
  if (budget?.exhausted === true) return true
  if (budget?.exhausted === false) return false
  if (!escalation) return false
  if (typeof escalation.budget === "object" && escalation.budget !== null) {
    return escalation.budget.exhausted === true
  }
  return true
}

export function cappedTargetsCount(budget: ObserverBudget | undefined): number {
  if (!budget) return 0
  const explicit = budget.targets.filter((target) => target.limit > 0 && target.used >= target.limit).length
  if (explicit > 0) return explicit
  return budget.targetExhausted ? 1 : 0
}

export function resolveObserverBudgetStatus(input: {
  budget?: ObserverBudget
  escalation?: ObserverEscalation
  repairCount: number
  activeStrips?: number
}): ObserverBudgetStatus {
  if (isObserverRootExhausted(input.budget, input.escalation)) return "exhausted"
  if (input.budget?.targetExhausted === true || cappedTargetsCount(input.budget) > 0) return "target_capped"
  if (input.repairCount > 0 || (input.activeStrips ?? 0) > 0 || (input.budget?.used ?? 0) > 0) return "active"
  return "idle"
}

export type RepairTone = "info" | "warning" | "danger" | "success" | "neutral"

/**
 * Semantic badge tone for all 11 backend `RepairKind` values (`crates/escape-observer/src/verdict/mod.rs`).
 */
export function repairKindTone(kind: string): RepairTone {
  switch (kind) {
    case "notify":
    case "steer":
    case "checkpoint":
      return "info"
    case "requeue":
    case "retry_tool":
    case "repost":
    case "compact_context":
      return "warning"
    case "cancel_tool":
    case "restart_subagent":
    case "switch_model":
      return "danger"
    case "request_budget_extension":
      return "success"
    default:
      return "neutral"
  }
}

export const KNOWN_REPAIR_KINDS = new Set([
  "notify",
  "steer",
  "requeue",
  "checkpoint",
  "retry_tool",
  "cancel_tool",
  "restart_subagent",
  "compact_context",
  "switch_model",
  "repost",
  "request_budget_extension",
] as const)

/** Deduplicate live SSE repairs on top of durable audit rows. */
export function mergeObserverRepairs(
  fetched: readonly ObserverRepair[],
  live: readonly ObserverRepair[],
  limit = 20,
): ObserverRepair[] {
  const identity = (row: ObserverRepair) => `${row.kind}\u0000${row.target}\u0000${row.attempt}\u0000${row.reason}`
  const seen = new Set(fetched.map(identity))
  const uniqueLive = live.filter((row) => !seen.has(identity(row)))
  return [...uniqueLive, ...fetched].slice(0, limit)
}

/** Compact localized duration for rolling budget windows and countdowns (`10dk`, `10m`, `45sn`, `45s`). */
export function formatCompactDuration(ms: number, locale: string): string {
  const isTr = locale.toLowerCase().startsWith("tr")
  const totalSeconds = Math.max(0, Math.ceil(ms / 1000))
  if (totalSeconds < 60) return isTr ? `${totalSeconds}sn` : `${totalSeconds}s`
  const minutes = Math.floor(totalSeconds / 60)
  const seconds = totalSeconds % 60
  if (minutes < 60) {
    if (seconds === 0) return isTr ? `${minutes}dk` : `${minutes}m`
    return isTr ? `${minutes}dk ${seconds}sn` : `${minutes}m ${seconds}s`
  }
  const hours = Math.floor(minutes / 60)
  const remMin = minutes % 60
  if (remMin === 0) return isTr ? `${hours}sa` : `${hours}h`
  return isTr ? `${hours}sa ${remMin}dk` : `${hours}h ${remMin}m`
}

/** Compact relative time for repair rows (`3dk önce`, `3m ago`, `now`). */
export function formatRelativePast(createdMs: number, nowMs: number, locale: string): string {
  const diffSec = Math.max(0, Math.floor((nowMs - createdMs) / 1000))
  const isTr = locale.toLowerCase().startsWith("tr")
  if (diffSec < 5) return isTr ? "şimdi" : "now"
  if (diffSec < 60) return isTr ? `${diffSec}sn önce` : `${diffSec}s ago`
  const diffMin = Math.floor(diffSec / 60)
  if (diffMin < 60) return isTr ? `${diffMin}dk önce` : `${diffMin}m ago`
  const diffHours = Math.floor(diffMin / 60)
  if (diffHours < 24) return isTr ? `${diffHours}sa önce` : `${diffHours}h ago`
  const diffDays = Math.floor(diffHours / 24)
  return isTr ? `${diffDays}g önce` : `${diffDays}d ago`
}
