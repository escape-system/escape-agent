import { createEffect, createMemo, onCleanup } from "solid-js"
import { createStore } from "solid-js/store"

export type WaitKind = "shell" | "subagent" | "other"

export type WaitStatus = "foreground" | "detached" | "completed" | "failed" | "cancelled" | "timeout"

/** Wire shape of `GET /api/session/{sid}/waits` entries and `session.wait.updated` payloads. */
export type WaitInfo = {
  id: string
  sessionID: string
  toolCallID: string
  kind: WaitKind
  targetID: string
  canBackground: boolean
  status: WaitStatus
  created: number
  detached?: number
  settled?: number
  reason?: string
}

export type WaitsFetchResult =
  | { kind: "ok"; waits: WaitInfo[] }
  | { kind: "unavailable" }
  | { kind: "error"; error: unknown }

export type WaitSource = "pending" | "server" | "legacy"

const waitKinds: readonly string[] = ["shell", "subagent", "other"]

const waitStatuses: readonly string[] = ["foreground", "detached", "completed", "failed", "cancelled", "timeout"]

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function nonEmptyString(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined
}

function optionalNumber(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined
}

export function isWaitStatus(value: unknown): value is WaitStatus {
  return typeof value === "string" && waitStatuses.includes(value)
}

export function isTerminalWaitStatus(status: WaitStatus): boolean {
  return status === "completed" || status === "failed" || status === "cancelled" || status === "timeout"
}

/**
 * Parse one `WaitInfo`, copying only known fields and dropping malformed entries. Optional fields with the wrong
 * type are omitted rather than invalidating the whole wait.
 */
export function parseWaitInfo(raw: unknown): WaitInfo | undefined {
  if (!isRecord(raw)) return

  const id = nonEmptyString(raw.id)
  const sessionID = nonEmptyString(raw.sessionID)
  const toolCallID = typeof raw.toolCallID === "string" ? raw.toolCallID : undefined
  const kind = raw.kind
  const targetID = typeof raw.targetID === "string" ? raw.targetID : undefined
  const canBackground = raw.canBackground
  const status = raw.status
  const created = optionalNumber(raw.created)

  if (
    !id ||
    !sessionID ||
    toolCallID === undefined ||
    typeof kind !== "string" ||
    !waitKinds.includes(kind) ||
    targetID === undefined ||
    typeof canBackground !== "boolean" ||
    !isWaitStatus(status) ||
    created === undefined
  )
    return

  const wait: WaitInfo = {
    id,
    sessionID,
    toolCallID,
    kind: kind as WaitKind,
    targetID,
    canBackground,
    status,
    created,
  }
  const detached = optionalNumber(raw.detached)
  if (detached !== undefined) wait.detached = detached
  const settled = optionalNumber(raw.settled)
  if (settled !== undefined) wait.settled = settled
  const reason = typeof raw.reason === "string" ? raw.reason : undefined
  if (reason !== undefined) wait.reason = reason
  return wait
}

export function parseWaitsResponse(raw: unknown): WaitInfo[] | undefined {
  if (!isRecord(raw) || !Array.isArray(raw.waits)) return

  return raw.waits.flatMap((item) => {
    const wait = parseWaitInfo(item)
    return wait ? [wait] : []
  })
}

/** Parse the data of `session.wait.updated`; the event session must match the wait's own session. */
export function parseWaitUpdated(data: unknown): { sessionID: string; wait: WaitInfo } | undefined {
  if (!isRecord(data)) return

  const sessionID = nonEmptyString(data.sessionID)
  const wait = parseWaitInfo(data.wait)
  if (!sessionID || !wait || wait.sessionID !== sessionID) return
  return { sessionID, wait }
}

function nextWaitStatus(previous: WaitStatus, next: WaitStatus): WaitStatus {
  if (isTerminalWaitStatus(previous)) return previous
  if (previous === "foreground") return next
  if (previous === "detached" && next !== "completed" && next !== "failed" && next !== "cancelled") return previous
  return next
}

/** Fold one server update into a wait list. Transitions mirror the server's first-wins, terminal-absorbing state. */
export function foldWait(waits: WaitInfo[], update: WaitInfo): WaitInfo[] {
  const index = waits.findIndex((wait) => wait.id === update.id)
  if (index === -1) return [...waits, update]

  const existing = waits[index]!
  if (existing.status === update.status) {
    const merged: WaitInfo = {
      ...existing,
      ...(update.detached !== undefined && existing.detached === undefined ? { detached: update.detached } : {}),
      ...(update.settled !== undefined && existing.settled === undefined ? { settled: update.settled } : {}),
      ...(update.reason !== undefined && existing.reason === undefined ? { reason: update.reason } : {}),
    }
    const unchanged =
      merged.detached === existing.detached && merged.settled === existing.settled && merged.reason === existing.reason
    if (unchanged) return waits
    const next = [...waits]
    next[index] = merged
    return next
  }

  const status = nextWaitStatus(existing.status, update.status)
  if (status === existing.status) return waits

  const merged: WaitInfo = {
    ...existing,
    ...update,
    status,
    ...(existing.detached !== undefined && update.detached === undefined ? { detached: existing.detached } : {}),
    ...(existing.settled !== undefined && update.settled === undefined ? { settled: existing.settled } : {}),
    ...(existing.reason !== undefined && update.reason === undefined ? { reason: existing.reason } : {}),
  }
  const next = [...waits]
  next[index] = merged
  return next
}

/**
 * Reconcile a GET snapshot with previously observed waits. The GET returns active waits only: active entries absent
 * from it settled while disconnected and are dropped, terminal entries already observed are kept so stale tool-part
 * metadata never resurrects settled work, and SSE updates received during the request are replayed on top.
 */
export function resyncWaits(current: WaitInfo[], active: readonly WaitInfo[], replay: readonly WaitInfo[] = []): WaitInfo[] {
  let next = current.filter((wait) => isTerminalWaitStatus(wait.status))
  for (const wait of active) next = foldWait(next, wait)
  for (const wait of replay) next = foldWait(next, wait)
  return next
}

async function readErrorTag(response: Response): Promise<string | undefined> {
  try {
    const text = await response.text()
    if (!text) return
    const parsed: unknown = JSON.parse(text)
    if (isRecord(parsed) && typeof parsed._tag === "string") return parsed._tag
  } catch {
    return
  }
}

/** Fetch `GET /api/session/{sid}/waits`, distinguishing an older server without the route from other errors. */
export async function fetchSessionWaits(input: {
  url: string
  password?: string
  sessionID: string
  fetch?: typeof globalThis.fetch
  signal?: AbortSignal
}): Promise<WaitsFetchResult> {
  const base = input.url.endsWith("/") ? input.url : `${input.url}/`
  let target: URL
  try {
    target = new URL(`api/session/${encodeURIComponent(input.sessionID)}/waits`, base)
  } catch (error) {
    return { kind: "error", error }
  }

  const fetcher = input.fetch ?? globalThis.fetch
  const headers: Record<string, string> = { accept: "application/json" }
  if (input.password) headers.Authorization = `Basic ${btoa(`opencode:${input.password}`)}`

  let response: Response
  try {
    response = await fetcher(target, { method: "GET", headers, signal: input.signal })
  } catch (error) {
    return { kind: "error", error }
  }

  if (response.status === 200) {
    let body: unknown
    try {
      body = await response.json()
    } catch (error) {
      return { kind: "error", error }
    }
    const waits = parseWaitsResponse(body)
    if (!waits) return { kind: "error", error: new Error("Invalid waits response") }
    return { kind: "ok", waits }
  }

  if (response.status === 404 || response.status === 405) {
    const tag = await readErrorTag(response)
    if (response.status === 404 && tag === "SessionNotFoundError") return { kind: "ok", waits: [] }
    return { kind: "unavailable" }
  }

  try {
    await response.body?.cancel()
  } catch {
    // The response body is already unusable; keep the status error.
  }
  return { kind: "error", error: new Error(`Waits request failed with status ${response.status}`) }
}

/**
 * Per-session server wait registry. The waits route is the source of truth; `session.wait.updated` events fold into
 * the session they name, and the route resyncs on initial load, session switches, and SSE reconnects. `source`
 * stays `pending` until the route answers, flips to `server` on a valid response, and only becomes `legacy` when the
 * server has no waits route at all (404 route-not-found/405).
 */
export function createSessionWaits(input: {
  sessionID: () => string | undefined
  connected?: () => boolean
  events: { listen(handler: (event: unknown) => void): () => void }
  fetchWaits: (sessionID: string, signal?: AbortSignal) => Promise<WaitsFetchResult>
}) {
  type SessionEntry = { waits: WaitInfo[]; source: WaitSource }
  const [sessions, setSessions] = createStore<Record<string, SessionEntry>>({})
  const known = new Set<string>()
  const flights = new Map<string, { controller: AbortController; updates: WaitInfo[]; again: boolean }>()
  let disposed = false

  const ensure = (id: string) => {
    if (known.has(id)) return
    known.add(id)
    setSessions(id, { waits: [], source: "pending" })
  }

  const applyWait = (id: string, wait: WaitInfo) => {
    if (!known.has(id)) return
    flights.get(id)?.updates.push(wait)
    const current = sessions[id]?.waits
    if (!current) return
    const next = foldWait(current, wait)
    if (next !== current) setSessions(id, "waits", next)
  }

  const resync = (id: string): Promise<void> => {
    if (disposed) return Promise.resolve()
    ensure(id)
    const existing = flights.get(id)
    if (existing) {
      existing.again = true
      return Promise.resolve()
    }
    const flight = { controller: new AbortController(), updates: [] as WaitInfo[], again: false }
    flights.set(id, flight)
    return (async () => {
      let result: WaitsFetchResult
      try {
        result = await input.fetchWaits(id, flight.controller.signal)
      } catch (error) {
        result = { kind: "error", error }
      }
      if (flights.get(id) === flight) flights.delete(id)
      if (disposed || flight.controller.signal.aborted) return

      if (result.kind === "ok") {
        const current = sessions[id]?.waits ?? []
        setSessions(id, { waits: resyncWaits(current, result.waits, flight.updates), source: "server" })
      } else if (result.kind === "unavailable") {
        setSessions(id, "source", "legacy")
      }

      if (flight.again && !disposed) void resync(id)
    })()
  }

  const handleEvent = (raw: unknown) => {
    if (disposed || !isRecord(raw)) return
    if (raw.type === "server.connected") {
      const ids = new Set<string>()
      const current = input.sessionID()
      if (current) {
        ensure(current)
        ids.add(current)
      }
      for (const id of known) ids.add(id)
      for (const id of ids) void resync(id)
      return
    }
    if (raw.type !== "session.wait.updated") return
    const update = parseWaitUpdated(raw.data)
    if (!update || !known.has(update.sessionID)) return
    applyWait(update.sessionID, update.wait)
  }

  const initial = input.sessionID()
  if (initial) ensure(initial)

  const stop = input.events.listen(handleEvent)
  onCleanup(() => {
    disposed = true
    stop()
    for (const flight of flights.values()) flight.controller.abort()
    flights.clear()
  })

  createEffect(() => {
    const id = input.sessionID()
    if (!id) return
    ensure(id)
    if (input.connected && !input.connected()) return
    void resync(id)
  })

  const waits = createMemo((): WaitInfo[] => {
    const id = input.sessionID()
    return id ? (sessions[id]?.waits ?? []) : []
  })

  const source = createMemo((): WaitSource => {
    const id = input.sessionID()
    return id ? (sessions[id]?.source ?? "pending") : "pending"
  })

  return {
    waits,
    source,
    resync: (sessionID = input.sessionID()) => (sessionID ? resync(sessionID) : Promise.resolve()),
  }
}
