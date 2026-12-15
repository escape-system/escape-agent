import type { FormInfo, PermissionRequest, SessionInfo } from "@opencode/client/promise"
import { sessionParentID } from "@/shell/routes/session"

function sessionTreeRequest<T>(
  session: SessionInfo[],
  request: Record<string, T[] | undefined> | ((sessionID: string) => T[] | undefined),
  sessionID?: string,
  include: (item: T) => boolean = () => true,
) {
  const ids = sessionTreeIDs(session, sessionID)

  if (!ids.length) return
  const list = (id: string) => (request instanceof Function ? request(id) : request[id])
  const id = ids.find((id) => list(id)?.some(include))

  if (!id) return

  return list(id)?.find(include)
}

export function sessionTreeIDs(session: SessionInfo[], sessionID?: string) {
  if (!sessionID) return []

  const map = new Map<string, string[]>()
  const pushEdge = (parentID: string | undefined, childID: string) => {
    if (!parentID || parentID === childID) return
    const list = map.get(parentID)
    if (list) list.push(childID)
    else map.set(parentID, [childID])
  }

  for (const item of session) {
    pushEdge(sessionParentID(item), item.id)
    const coord =
      item.metadata && typeof item.metadata === "object"
        ? (item.metadata as { coordinatorID?: unknown }).coordinatorID
        : undefined
    if (typeof coord === "string" && coord.trim()) {
      pushEdge(coord.trim(), item.id)
    }
  }

  const seen = new Set([sessionID])
  const ids = [sessionID]

  for (const id of ids) {
    const list = map.get(id)

    if (!list) continue

    for (const child of list) {
      if (seen.has(child)) continue
      seen.add(child)
      ids.push(child)
    }
  }

  return ids
}

export function sessionPermissionRequest(
  session: SessionInfo[],
  request: Record<string, PermissionRequest[] | undefined> | ((sessionID: string) => PermissionRequest[] | undefined),
  sessionID?: string,
  include?: (item: PermissionRequest) => boolean,
) {
  return sessionTreeRequest(session, request, sessionID, include)
}

export function sessionFormRequest(
  session: SessionInfo[],
  request: Record<string, FormInfo[] | undefined> | ((sessionID: string) => FormInfo[] | undefined),
  sessionID?: string,
) {
  return sessionTreeRequest(
    session,
    request,
    sessionID,
    (item) =>
      item.metadata?.kind === "question" ||
      item.metadata?.kind === "websearch.provider" ||
      item.metadata?.kind === "mcp-elicitation",
  )
}
