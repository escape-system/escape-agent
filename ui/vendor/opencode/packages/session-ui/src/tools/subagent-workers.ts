import type { SessionSummary } from "../context"

/**
 * Select worker sessions coordinated for `parentID` by `coordinatorID` in
 * chronological creation order so a coordinator tool card in the parent
 * session can surface its dispatched workers inline in the main chat.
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
  if (!parentID) return undefined

  return (sessions ?? [])
    .filter(
      (session) =>
        (session.parentID === parentID || sessionPeerID(session.metadata) === parentID) &&
        !(session as { time?: { archived?: number } }).time?.archived,
    )
    .filter((session) => (description ? session.title?.startsWith(description) : true))
    .sort((a, b) => (b.time.created ?? 0) - (a.time.created ?? 0))[0]?.id
}

export function workerShortModel(model: SessionSummary["model"]): string | undefined {
  const id = model?.id?.trim()
  if (!id) return undefined
  const afterSlash = id.includes("/") ? id.split("/").slice(1).join("/") : id
  return afterSlash.replace(/^antigravity-/, "")
}

