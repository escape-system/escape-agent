import { base64Encode } from "@opencode/util/encode"
import { ServerConnection } from "@/runtime/server/registry"
import { decode64 } from "@/runtime/persistence/base64"

export function sessionHref(server: ServerConnection.Key, sessionID: string) {
  return `/server/${base64Encode(server)}/session/${sessionID}`
}

export function requireServerKey(segment: string | undefined) {
  const key = decode64(segment)

  if (!key || base64Encode(key) !== segment) throw new Error("Invalid server route")

  return ServerConnection.Key.make(key)
}

export function sessionPeerID(session: { metadata?: unknown } | undefined): string | undefined {
  const metadata = session?.metadata
  if (!metadata || typeof metadata !== "object") return undefined
  const peer = (metadata as { peerID?: unknown }).peerID

  return typeof peer === "string" && peer.trim() ? peer.trim() : undefined
}

export function sessionParentID(
  session: { parentID?: string; metadata?: unknown } | undefined,
): string | undefined {
  return session?.parentID ?? sessionPeerID(session)
}

type SessionParent = { id: string; parentID?: string; metadata?: unknown }

export async function rootSession<T extends SessionParent>(session: T, get: (sessionID: string) => Promise<T>) {
  const seen = new Set([session.id])
  let current = session

  for (;;) {
    const parentID = sessionParentID(current)

    if (!parentID) break
    if (seen.has(parentID)) throw new Error(`Session parent cycle: ${parentID}`)
    seen.add(parentID)
    current = await get(parentID)
  }

  return current
}
