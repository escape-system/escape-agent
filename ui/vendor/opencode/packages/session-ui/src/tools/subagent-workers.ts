import type { SessionMessageInfo } from "@opencode/client/promise"
import type { SessionSummary } from "../context"

/**
 * Select worker sessions coordinated for `parentID` by `coordinatorID` in
 * chronological creation order.
 */
export function selectCoordinatedWorkers(
  sessions: readonly SessionSummary[] | undefined,
  parentID: string | undefined,
  coordinatorID: string | undefined,
): SessionSummary[] {
  if (!sessions || !parentID || !coordinatorID) return []

  return sessions
    .filter((session) => {
      const meta = session.metadata as { coordinatorID?: unknown } | undefined
      return session.parentID === parentID && meta?.coordinatorID === coordinatorID
    })
    .slice()
    .sort((a, b) => (a.time.created ?? 0) - (b.time.created ?? 0))
}

/**
 * Select coordinator-attached subagents whose `parentID` matches the viewed
 * session and that do not already have an inline `subagent`/`task` tool part
 * in `messages`, ordered by creation time so the main chat displays them
 * identically to direct subagent spawns.
 */
export function selectAttachedSubagents(
  sessions: readonly SessionSummary[] | undefined,
  parentID: string | undefined,
  messages: readonly SessionMessageInfo[] | undefined,
): SessionSummary[] {
  if (!sessions || !parentID) return []

  const referenced = new Set<string>()
  for (const message of messages ?? []) {
    if (message.type !== "assistant") continue
    for (const part of message.content) {
      if (part.type !== "tool" || (part.name !== "subagent" && part.name !== "task")) continue
      const meta =
        part.state.status === "running" || part.state.status === "completed"
          ? (part.state.metadata as { sessionID?: unknown; sessionId?: unknown } | undefined)
          : undefined
      const id =
        typeof meta?.sessionID === "string" && meta.sessionID
          ? meta.sessionID
          : typeof meta?.sessionId === "string" && meta.sessionId
            ? meta.sessionId
            : undefined
      if (id) referenced.add(id)
    }
  }

  return sessions
    .filter((session) => {
      if (session.parentID !== parentID) return false
      if ((session as { time?: { archived?: number } }).time?.archived) return false
      const meta = session.metadata as { coordinatorID?: unknown } | undefined
      if (typeof meta?.coordinatorID !== "string" || !meta.coordinatorID) return false
      return !referenced.has(session.id)
    })
    .slice()
    .sort((a, b) => (a.time.created ?? 0) - (b.time.created ?? 0) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))
}

export function sessionPeerID(metadata: unknown): string | undefined {
  if (!metadata || typeof metadata !== "object") return undefined
  const peer = (metadata as { peerID?: unknown }).peerID

  return typeof peer === "string" && peer.trim() ? peer.trim() : undefined
}

export function resolveTaskSessionID(
  description: string | undefined,
  parentID: string | undefined,
  sessions: readonly SessionSummary[] | undefined,
): string | undefined {
  const trimmed = description?.trim()
  if (!parentID || !trimmed) return undefined

  return (sessions ?? [])
    .filter(
      (session) =>
        (session.parentID === parentID || sessionPeerID(session.metadata) === parentID) &&
        !(session as { time?: { archived?: number } }).time?.archived,
    )
    .filter((session) => session.title?.startsWith(trimmed))
    .sort((a, b) => (b.time.created ?? 0) - (a.time.created ?? 0))[0]?.id
}

export function workerShortModel(model: SessionSummary["model"]): string | undefined {
  const id = model?.id?.trim()
  if (!id) return undefined
  const afterSlash = id.includes("/") ? id.split("/").slice(1).join("/") : id
  return afterSlash.replace(/^antigravity-/, "")
}

