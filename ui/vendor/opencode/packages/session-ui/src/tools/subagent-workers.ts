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

export function workerShortModel(model: SessionSummary["model"]): string | undefined {
  const id = model?.id?.trim()
  if (!id) return undefined
  const afterSlash = id.includes("/") ? id.split("/").slice(1).join("/") : id
  return afterSlash.replace(/^antigravity-/, "")
}

