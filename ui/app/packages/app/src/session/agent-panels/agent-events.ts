import { createEffect, createMemo, createSignal, onCleanup, type Accessor } from "solid-js"
import { createStore, reconcile } from "solid-js/store"
import {
  parseStructuredEventPayload,
  type StructuredEventPayload,
  type StructuredFeedCategory,
} from "@escape/session-ui/timeline/detail"
import { isConfigObject } from "@/settings/agentic/config"
import { authTokenFromCredentials } from "@/runtime/server/api"
import { useServerSDK } from "@/runtime/server/client"
import { useServer } from "@/runtime/server/current"
import {
  asCount,
  asText,
  parseGoal,
  parseLaneTicket,
  parseObserverBudget,
  parseObserverRepaired,
  parsePeerMessage,
  type Goal,
  type LaneTicket,
  type ObserverBudget,
  type ObserverRepair,
  type PeerMessage,
} from "./agent-wire"

type RawEvent = { type?: string; created?: number; data?: unknown }

export type DeployPhase =
  | "pending"
  | "staging"
  | "staged"
  | "swapping"
  | "restarting"
  | "verifying"
  | "succeeded"
  | "failed"
  | "rolling_back"
  | "rolled_back"
  | "rollback_failed"

export type DeployPhaseEvent = {
  jobID: string
  serviceID: string
  phase: DeployPhase
  error?: string
  updatedAt: number
}

const DEPLOY_PHASES = new Set<string>([
  "pending",
  "staging",
  "staged",
  "swapping",
  "restarting",
  "verifying",
  "succeeded",
  "failed",
  "rolling_back",
  "rolled_back",
  "rollback_failed",
])

export type ObserverEscalation = {
  reason: string
  budget?: number | ObserverBudget
}

/** Live extension state for one session tree, merged into the fetched rows. */
export interface AgentEvents {
  /** `observer.repaired` rows, newest first. */
  repairs: Accessor<ObserverRepair[]>
  /** Set when the server says the repair budget ran out (`observer.escalated`). */
  escalation: Accessor<ObserverEscalation | undefined>
  /** Clear any active or stale escalation notice. */
  clearEscalation(): void
  /** `goal.updated` for this tree. */
  goal: Accessor<Goal | undefined>
  /** Queued or running lane tickets owned by this session. */
  activeTickets: Accessor<LaneTicket[]>
  /** Latest ephemeral `job.deploy.phase` transition. */
  deploy: Accessor<DeployPhaseEvent | undefined>
  /** Clear a finished deploy banner. */
  clearDeploy(): void
}

/** A peer message plus its place in the inbox/transcript lifecycle. */
export type PeerRow = PeerMessage & {
  status?: "queued" | "sent" | "cancelled" | "failed"
  delivery?: "queue" | "steer"
  category?: StructuredFeedCategory
}

/** One chronological entry in the peer drawer: peer/user question, assistant answer, or structured system/job event. */
export type PeerThreadRow =
  | (PeerRow & { role: "question"; origin: "user" | "peer" })
  | {
      id: string
      role: "answer"
      text: string
      agent?: string
      created: number
      streaming?: boolean
      error?: string
    }
  | {
      id: string
      role: "event"
      category: Exclude<StructuredFeedCategory, "peer">
      created: number
      text: string
      status?: "queued" | "sent" | "cancelled" | "failed"
      structured: StructuredEventPayload
    }

/** Peer messages for one child session, hydrated from the durable inbox and transcript. */
export interface PeerFeed {
  /** Delivered rows and queued rows, chronological. */
  messages: Accessor<PeerRow[]>
  /** Chronological Q&A thread (questions + subagent assistant replies). */
  thread?: Accessor<PeerThreadRow[]>
  /** Rows still waiting in the session inbox (`status === "queued"`). */
  queued: Accessor<PeerRow[]>
  unread: Accessor<number>
  add(message: PeerMessage, delivery?: "queue" | "steer"): void
  markRead(): void
  refresh?(): Promise<void>
  steer?(inboxID: string): Promise<void>
  cancel?(inboxID: string): Promise<void>
}

/**
 * Live extension events for one session's panels (`docs/13-ui.md`).
 *
 * The typed SDK event union predates these events, so the stream is read raw
 * and every payload is filtered by the session tree it belongs to: a sibling
 * tree's observer repairs never appear on this screen.
 */
export function createAgentEvents(input: {
  sessionID: () => string | undefined
  root: () => string | undefined
}): AgentEvents {
  const sdk = useServerSDK()
  const [repairs, setRepairs] = createSignal<ObserverRepair[]>([])
  const [escalation, setEscalation] = createSignal<ObserverEscalation>()
  const [goal, setGoal] = createSignal<Goal>()
  const [tickets, setTickets] = createStore<Record<string, LaneTicket>>({})
  const [deploy, setDeploy] = createSignal<DeployPhaseEvent>()

  let lastSessionID = input.sessionID()
  let jobHydrateGen = 0
  let jobAbort: AbortController | undefined
  let touchedTickets: Set<string> | undefined

  const hydrateJobs = async (targetSessionID: string | undefined, replace: boolean) => {
    if (!targetSessionID) return
    const http = (sdk as { http?: { url?: string; password?: string } }).http
    if (!http?.url) return
    jobAbort?.abort()
    const controller = new AbortController()
    jobAbort = controller
    const gen = ++jobHydrateGen
    const touched = new Set<string>()
    touchedTickets = touched
    try {
      const base = http.url.endsWith("/") ? http.url : `${http.url}/`
      const headers = new Headers()
      if (http.password) {
        headers.set("Authorization", `Basic ${authTokenFromCredentials({ password: http.password })}`)
      }
      const response = await fetch(new URL("api/job", base), { headers, signal: controller.signal })
      if (!response.ok) return
      const body: unknown = await response.json()
      if (gen !== jobHydrateGen || controller.signal.aborted || input.sessionID() !== targetSessionID) return
      const rows = isConfigObject(body) && Array.isArray(body.jobs) ? body.jobs : []
      const next: Record<string, LaneTicket> = {}
      for (const row of rows) {
        const ticket = parseLaneTicket(row)
        if (!ticket || ticket.owner !== targetSessionID) continue
        next[ticket.id] = ticket
      }
      if (replace) {
        for (const id of touched) {
          if (tickets[id]) next[id] = tickets[id]
        }
        setTickets(reconcile(next))
      } else {
        for (const [id, ticket] of Object.entries(next)) {
          if (!touched.has(id)) setTickets(id, ticket)
        }
      }
    } catch {
      // Ignore aborted or unavailable job snapshot reads; live SSE events still update tickets.
    } finally {
      if (touchedTickets === touched) touchedTickets = undefined
      if (jobAbort === controller) jobAbort = undefined
    }
  }

  onCleanup(() => {
    jobHydrateGen += 1
    jobAbort?.abort()
    jobAbort = undefined
    touchedTickets = undefined
  })

  createEffect(() => {
    const nextSessionID = input.sessionID()
    if (nextSessionID !== lastSessionID) {
      lastSessionID = nextSessionID
      setEscalation(undefined)
      setRepairs([])
      setGoal(undefined)
      setDeploy(undefined)
      setTickets(reconcile({}))
    }
    void hydrateJobs(nextSessionID, true)
  })

  const ours = (rootID: string | undefined) => !!rootID && (rootID === input.sessionID() || rootID === input.root())

  const stop = sdk.event.listen((event) => {
    const raw = event as unknown as RawEvent
    const sessionID = input.sessionID()
    if (!sessionID || !raw.type) return
    const data = raw.data

    switch (raw.type) {
      case "server.connected": {
        setEscalation(undefined)
        void hydrateJobs(sessionID, true)

        return
      }
      case "observer.repaired": {
        if (!isConfigObject(data) || !ours(asText(data.rootID))) return
        const repair = parseObserverRepaired(data)
        if (!repair) return
        setRepairs((current) => [repair, ...current].slice(0, 20))

        return
      }
      case "observer.escalated": {
        if (!isConfigObject(data) || !ours(asText(data.rootID))) return
        const budget = parseObserverBudget(data.budget) ?? asCount(data.budget)
        setEscalation({ reason: asText(data.reason) ?? "", budget })

        return
      }
      case "goal.updated": {
        if (!isConfigObject(data) || !ours(asText(data.rootID))) return
        const next = parseGoal(data.goal)
        if (next) setGoal(next)

        return
      }
      case "job.deploy.phase": {
        if (!isConfigObject(data)) return
        if (!ours(asText(data.rootID)) && !ours(asText(data.sessionID))) return
        const jobID = asText(data.jobID)
        const serviceID = asText(data.serviceID)
        const phase = asText(data.phase)
        if (!jobID || !serviceID || !phase || !DEPLOY_PHASES.has(phase)) return
        setDeploy({
          jobID,
          serviceID,
          phase: phase as DeployPhase,
          error: asText(data.error),
          updatedAt: Date.now(),
        })

        return
      }
      case "job.queued":
      case "job.scheduled":
      case "job.held":
      case "job.started":
      case "job.restarting":
      case "job.merged":
      case "job.finished":
      case "job.cancelled":
      case "lane.queued":
      case "lane.started":
      case "lane.finished":
      case "lane.cancelled": {
        const ticket = parseLaneTicket(data)
        if (!ticket || ticket.owner !== sessionID) return
        touchedTickets?.add(ticket.id)
        setTickets(ticket.id, ticket)

        return
      }
      default:
        return
    }
  })
  onCleanup(stop)

  const activeTickets = createMemo(() =>
    Object.values(tickets).filter(
      (ticket) =>
        ticket.state === "queued" ||
        ticket.state === "running" ||
        ticket.state === "held" ||
        ticket.state === "scheduled" ||
        ticket.state === "waiting_dep" ||
        ticket.state === "pending_restart",
    ),
  )

  return {
    repairs,
    escalation,
    clearEscalation: () => setEscalation(undefined),
    goal,
    activeTickets,
    deploy,
    clearDeploy: () => setDeploy(undefined),
  }
}

/**
 * Peer messages for one child session.
 *
 * A peer post is a durable inbox row: `POST …/subagent/:sid/message` enqueues a
 * synthetic item carrying `payload.peer` and `metadata.source === "peer"`, and
 * the delivery promotes it into the transcript under the same id. The drawer
 * therefore reads the store twice — `pending.list` for rows still queued and
 * `message.list` for delivered rows — and keeps only the live event stream for
 * arrivals it has not hydrated yet. Ids come from the inbox row, so the POST
 * echo and `subagent.peer.message` fold into one row instead of duplicating it.
 */
export function createPeerFeed(sessionID: () => string | undefined): PeerFeed {
  const sdk = useServerSDK()
  const server = useServer()
  const [live, setLive] = createSignal<PeerRow[]>([])
  const [unread, setUnread] = createSignal(0)
  const [seen, setSeen] = createStore<Record<string, true>>({})

  createEffect(() => {
    const id = sessionID()
    if (!id) return
    const pending = server.ctx.data.session.pending as { hydrate?: (sessionID: string) => Promise<unknown> }
    const messages = server.ctx.data.session.message as { hydrate?: (sessionID: string) => Promise<unknown> }
    void pending.hydrate?.(id)?.catch(() => undefined)
    void messages.hydrate?.(id)?.catch(() => undefined)
  })

  // Live arrivals are held in a signal array: a `createStore` record read with
  // `Object.values` is not tracked by the memo below, which left event-only rows
  // invisible until the next store write.
  const add = (message: PeerMessage, delivery?: "queue" | "steer") => {
    const entry: PeerRow = { ...message, status: "queued", category: "peer", ...(delivery ? { delivery } : {}) }
    const duplicate = live().some(
      (row) => row.id === message.id || (!!message.inboxID && (row.id === message.inboxID || row.inboxID === message.inboxID)),
    )
    setSeen(message.id, true)
    if (message.inboxID) setSeen(message.inboxID, true)
    setLive((current) => {
      // Replace optimistic `local:` placeholder when a matching own server row arrives.
      const withoutLocal =
        !message.id.startsWith("local:") && message.own
          ? current.filter(
              (row) =>
                !(
                  row.id.startsWith("local:") &&
                  row.own &&
                  row.text === message.text &&
                  Math.abs(row.created - message.created) < 10_000
                ),
            )
          : current
      if (
        withoutLocal.some(
          (row) =>
            row.id === message.id || (!!message.inboxID && (row.id === message.inboxID || row.inboxID === message.inboxID)),
        )
      )
        return withoutLocal
      return [...withoutLocal, entry]
    })
    if (!message.own && !duplicate) setUnread((current) => current + 1)
  }

  const refresh = async () => {
    const id = sessionID()
    if (!id) return
    const pending = server.ctx.data.session.pending as { hydrate?: (sessionID: string) => Promise<unknown> }
    const messages = server.ctx.data.session.message as { hydrate?: (sessionID: string) => Promise<unknown> }
    await Promise.allSettled([pending.hydrate?.(id), messages.hydrate?.(id)])
    setLive((current) => current.filter((row) => !row.id.startsWith("local:")))
  }

  const stop = sdk.event.listen((event) => {
    const raw = event as unknown as RawEvent
    const id = sessionID()
    if (!id) return
    if (raw.type === "server.connected") {
      // Any queued placeholder captured before an SSE drop is authoritative on
      // reconnect only if the server's hydrated inbox/transcript still has it.
      setLive([])
      const pending = server.ctx.data.session.pending as { hydrate?: (sessionID: string) => Promise<unknown> }
      const messages = server.ctx.data.session.message as { hydrate?: (sessionID: string) => Promise<unknown> }
      void pending.hydrate?.(id)?.catch(() => undefined)
      void messages.hydrate?.(id)?.catch(() => undefined)
      return
    }
    if (
      (raw.type === "session.inbox.delivered" || raw.type === "session.inbox.cancelled") &&
      isConfigObject(raw.data) &&
      raw.data.sessionID === id
    ) {
      const inboxID = asText(raw.data.inboxID)
      if (inboxID) setLive((current) => current.filter((row) => row.id !== inboxID))
      return
    }
    if (raw.type !== "subagent.peer.message") return
    const message = parsePeerMessage(raw.data, id)
    if (message && !seen[message.id] && !(message.inboxID && seen[message.inboxID])) {
      const matchesStored = (row: unknown) => {
        if (!isConfigObject(row)) return false
        const rowID = asText(row.id)
        const meta = isConfigObject(row.metadata) ? row.metadata : undefined
        const rowInboxID = asText(meta?.inboxID) ?? asText(meta?.inbox_id)
        return (
          rowID === message.id ||
          (!!message.inboxID && (rowID === message.inboxID || rowInboxID === message.inboxID)) ||
          (!!rowInboxID && rowInboxID === message.id)
        )
      }
      const alreadyStored =
        server.ctx.data.session.pending.list(id).some(matchesStored) ||
        server.ctx.data.session.message.list(id).some(matchesStored)
      setSeen(message.id, true)
      if (message.inboxID) setSeen(message.inboxID, true)
      if (!alreadyStored) add(message)
    }
  })
  onCleanup(stop)

  // A plain accessor, not `createMemo`: under the test/store mock the memo's
  // computation ran once at creation and never re-subscribed, so live rows never
  // reached the drawer. Reading on demand is always current; the snapshot cache
  // below keeps repeated reads between changes O(1) while invalidating on in-place mutations.
  let cacheKey: [string, unknown, number, string, unknown, number, string, PeerRow[]] | undefined
  let cacheValue: PeerRow[] = []
  let cacheThread: PeerThreadRow[] = []

  const snapshot = () => {
    const id = sessionID()
    if (!id) return { messages: [] as PeerRow[], thread: [] as PeerThreadRow[] }
    const session = server.ctx.data.session
    const pending = session.pending.list(id)
    const transcript = session.message.list(id)
    const liveRows = live()
    const deliverySignature = pending
      .map((item) =>
        isConfigObject(item)
          ? `${asText(item.id) ?? ""}:${asText(item.delivery) ?? ""}:${createdOf(item) ?? 0}`
          : "",
      )
      .join(",")
    const transcriptSignature = transcript
      .map((item) => {
        if (!isConfigObject(item)) return ""
        const rawItem = item as Record<string, unknown>
        const content = Array.isArray(rawItem.content) ? rawItem.content : undefined
        const contentSig = content
          ? content
              .map((part) => {
                if (!isConfigObject(part)) return ""
                const p = part as Record<string, unknown>
                const pType = asText(p.type) ?? ""
                const textLen = typeof p.text === "string" ? p.text.length : 0
                const state = isConfigObject(p.state) ? (asText(p.state.status) ?? "") : ""
                const outLen =
                  isConfigObject(p.state) && typeof p.state.output === "string"
                    ? p.state.output.length
                    : isConfigObject(p.state) && Array.isArray(p.state.content)
                      ? p.state.content.length
                      : 0
                return `${pType}:${textLen}:${state}:${outLen}`
              })
              .join(",")
          : ""
        const textLen = typeof rawItem.text === "string" ? rawItem.text.length : 0
        const time = isConfigObject(rawItem.time) ? (rawItem.time as Record<string, unknown>) : undefined
        const streamed = time ? (asCount(time.streamed) ?? -1) : -1
        const completed = time ? (asCount(time.completed) ?? -1) : -1
        const cancelled = isConfigObject(rawItem.metadata) && rawItem.metadata.cancelled === true ? 1 : 0
        const err = isConfigObject(rawItem.error) ? (asText(rawItem.error.message)?.length ?? 1) : 0
        return `${asText(rawItem.id) ?? ""}:${createdOf(rawItem) ?? 0}:${textLen}:${contentSig}:${streamed}:${completed}:${cancelled}:${err}`
      })
      .join("|")

    if (
      cacheKey &&
      cacheKey[0] === id &&
      cacheKey[1] === pending &&
      cacheKey[2] === pending.length &&
      cacheKey[3] === deliverySignature &&
      cacheKey[4] === transcript &&
      cacheKey[5] === transcript.length &&
      cacheKey[6] === transcriptSignature &&
      cacheKey[7] === liveRows
    )
      return { messages: cacheValue, thread: cacheThread }

    const rows = new Map<string, PeerRow>()
    const questions = new Map<string, PeerThreadRow & { role: "question" }>()
    const events = new Map<string, PeerThreadRow & { role: "event" }>()
    const answers: (PeerThreadRow & { role: "answer" })[] = []
    const pendingIDs = new Set<string>()
    const inboxToRowID = new Map<string, string>()

    const registerPeer = (entry: PeerRow, status: "delivered" | "pending") => {
      const key =
        (entry.inboxID && inboxToRowID.get(entry.inboxID)) ||
        inboxToRowID.get(entry.id) ||
        entry.id
      if (status === "delivered") {
        rows.set(key, entry)
        questions.set(key, { ...entry, role: "question", origin: "peer", category: "peer" })
      } else {
        pendingIDs.add(key)
        rows.set(key, entry)
        questions.set(key, { ...entry, role: "question", origin: "peer", category: "peer" })
      }
      if (entry.inboxID) inboxToRowID.set(entry.inboxID, key)
      inboxToRowID.set(entry.id, key)
    }

    // Delivered transcript rows first, then live SSE events not yet in transcript,
    // and finally active inbox rows so any item still in `session_inbox` (including
    // materialized `steer` rows) accurately keeps `status: "queued"` until delivered.
    for (const item of transcript) {
      const peer = deliveredRow(item)
      if (peer) {
        registerPeer(peer, "delivered")
        continue
      }
      const event = structuredEventRow(item)
      if (event) {
        events.set(event.id, event)
        continue
      }
      const user = userQuestionRow(item)
      if (user) {
        questions.set(user.id, user)
        continue
      }
      const answer = assistantAnswerRow(item)
      if (answer) answers.push(answer)
    }
    for (const message of liveRows) {
      const key = (message.inboxID && inboxToRowID.get(message.inboxID)) || inboxToRowID.get(message.id) || message.id
      if (
        message.id.startsWith("local:") &&
        message.own &&
        [...rows.values()].some(
          (row) => row.own && row.text === message.text && Math.abs(row.created - message.created) < 10_000,
        )
      )
        continue
      pendingIDs.add(key)
      if (!rows.has(key)) {
        const entry: PeerRow = { ...message, status: "queued", category: "peer" }
        registerPeer(entry, "pending")
      }
    }
    for (const item of pending) {
      const row = queuedRow(item)
      if (row) {
        registerPeer(row, "pending")
        continue
      }
      const queuedEvent = queuedStructuredEventRow(item)
      if (queuedEvent) {
        events.set(queuedEvent.id, queuedEvent)
      }
    }

    const sortChrono = <T extends { created: number; id: string }>(a: T, b: T) =>
      a.created - b.created || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0)

    const sortedMessages = [...rows.values()].sort(sortChrono)
    const deliveredThread = [
      ...[...questions.values()].filter((row) => !pendingIDs.has(row.id)),
      ...events.values(),
      ...answers,
    ].sort(sortChrono)
    const pendingThread = [...questions.values()].filter((row) => pendingIDs.has(row.id)).sort(sortChrono)

    cacheKey = [
      id,
      pending,
      pending.length,
      deliverySignature,
      transcript,
      transcript.length,
      transcriptSignature,
      liveRows,
    ]
    cacheValue = sortedMessages
    cacheThread = [...deliveredThread, ...pendingThread]

    return { messages: cacheValue, thread: cacheThread }
  }

  const messages = () => snapshot().messages
  const thread = () => snapshot().thread

  const queued = () => messages().filter((row) => row.status === "queued")

  const steer = async (inboxID: string) => {
    const id = sessionID()
    if (!id) return
    await server.ctx.sdk.api.session.inbox.update({ sessionID: id, inboxID, delivery: "steer" })
  }

  const cancel = async (inboxID: string) => {
    const id = sessionID()
    if (!id) return
    await server.ctx.sdk.api.session.inbox.cancel({ sessionID: id, inboxID })
    setLive((current) => current.filter((row) => row.id !== inboxID))
  }

  return {
    messages,
    thread,
    queued,
    unread,
    add,
    markRead: () => setUnread(0),
    refresh,
    steer,
    cancel,
  }
}

/** `payload.peer` or `payload.metadata.source === "peer"`, on an inbox or transcript row. */
function isPeerPayload(value: unknown): boolean {
  if (!isConfigObject(value)) return false
  if (value.peer === true) return true

  return isConfigObject(value.metadata) && value.metadata.source === "peer"
}

function senderOf(payload: unknown, fallback: unknown): string {
  if (isConfigObject(payload) && isConfigObject(payload.metadata)) {
    const from = asText(payload.metadata.from)
    if (from) return from
  }

  return asText(fallback) ?? "peer"
}

/** One queued inbox row (`user` or `synthetic`) that was posted as a peer message. */
function queuedRow(item: unknown): PeerRow | undefined {
  if (!isConfigObject(item)) return undefined
  const type = asText(item.type)
  if (type !== "user" && type !== "synthetic") return undefined
  if (!isPeerPayload(item.payload)) return undefined
  const id = asText(item.id)
  const payload = isConfigObject(item.payload) ? item.payload : undefined
  const text = payload ? asText(payload.text) : undefined
  if (!id || !text) return undefined

  const from = senderOf(payload, "peer")
  const delivery = item.delivery === "steer" || item.delivery === "queue" ? item.delivery : undefined
  const metadata = payload && isConfigObject(payload.metadata) ? payload.metadata : undefined
  const topic = metadata ? asText(metadata.topic) : undefined
  const replyTo = metadata ? (asText(metadata.replyTo) ?? asText(metadata.reply_to)) : undefined
  const requestReply = metadata ? metadata.requestReply === true || metadata.request_reply === true : false

  return {
    id,
    from,
    agent: metadata ? asText(metadata.agent) : undefined,
    kind: metadata ? asText(metadata.kind) : undefined,
    ...(topic ? { topic } : {}),
    ...(replyTo ? { replyTo } : {}),
    ...(requestReply ? { requestReply: true } : {}),
    own: from === "user",
    text,
    created: createdOf(item) ?? 0,
    status: "queued",
    category: "peer",
    delivery,
  }
}

/** One delivered transcript row: `synthetic` (current) or legacy `peer`. */
function deliveredRow(item: unknown): PeerRow | undefined {
  if (!isConfigObject(item)) return undefined
  const type = asText(item.type)
  if (type !== "synthetic" && type !== "peer") return undefined
  const id = asText(item.id)
  const text = asText(item.text)
  if (!id || !text) return undefined
  // The promoted body keeps the inbox payload fields at the top level
  // (`peer`, `metadata.source`), and some servers carry them under `payload`.
  const marker = isPeerPayload(item) ? item : isConfigObject(item.payload) ? item.payload : undefined
  if (!marker) return undefined
  const metadata = isConfigObject(item.metadata) ? item.metadata : undefined
  const own = metadata?.from === "user" || (isConfigObject(item.payload) && senderOf(item.payload, undefined) === "user")
  const cancelled = metadata?.cancelled === true
  const error = metadata ? asText(metadata.error) : undefined
  const failed = metadata?.state === "error" || metadata?.failed === true || !!error
  const topic = metadata ? asText(metadata.topic) : undefined
  const replyTo = metadata ? (asText(metadata.replyTo) ?? asText(metadata.reply_to)) : undefined
  const requestReply = metadata ? metadata.requestReply === true || metadata.request_reply === true : false
  const inboxID = metadata ? (asText(metadata.inboxID) ?? asText(metadata.inbox_id)) : undefined

  return {
    id,
    from: senderOf(item, metadata?.from),
    agent: metadata ? asText(metadata.agent) : undefined,
    kind: metadata ? asText(metadata.kind) : undefined,
    ...(topic ? { topic } : {}),
    ...(replyTo ? { replyTo } : {}),
    ...(requestReply ? { requestReply: true } : {}),
    ...(inboxID ? { inboxID } : {}),
    ...(error ? { error } : {}),
    own,
    text,
    created: createdOf(item) ?? 0,
    status: cancelled ? "cancelled" : failed ? "failed" : "sent",
    category: "peer",
  }
}

function structuredEventRow(item: unknown): (PeerThreadRow & { role: "event" }) | undefined {
  if (!isConfigObject(item)) return undefined
  const type = asText(item.type)
  if (type !== "user" && type !== "synthetic") return undefined
  if (type === "synthetic" && isPeerPayload(item)) return undefined
  const id = asText(item.id)
  const text = asText(item.text)
  if (!id || !text) return undefined
  const metadata = isConfigObject(item.metadata) ? item.metadata : undefined
  const description = asText(item.description)
  const structured = parseStructuredEventPayload(text, metadata, description)
  if (!structured) return undefined
  const cancelled = metadata?.cancelled === true
  const failed =
    metadata?.state === "error" ||
    metadata?.failed === true ||
    (structured.kind === "job_completed" && structured.data.status === "failed")
  return {
    id,
    role: "event",
    category: structured.category,
    created: createdOf(item) ?? 0,
    text,
    status: cancelled ? "cancelled" : failed ? "failed" : "sent",
    structured,
  }
}

function queuedStructuredEventRow(item: unknown): (PeerThreadRow & { role: "event" }) | undefined {
  if (!isConfigObject(item)) return undefined
  const type = asText(item.type)
  if (type !== "user" && type !== "synthetic") return undefined
  if (isPeerPayload(item.payload)) return undefined
  const id = asText(item.id)
  const payload = isConfigObject(item.payload) ? item.payload : undefined
  const text = payload ? asText(payload.text) : undefined
  if (!id || !text) return undefined
  const metadata = payload && isConfigObject(payload.metadata) ? payload.metadata : undefined
  const description = payload ? asText(payload.description) : undefined
  const structured = parseStructuredEventPayload(text, metadata, description)
  if (!structured) return undefined
  return {
    id,
    role: "event",
    category: structured.category,
    created: createdOf(item) ?? 0,
    text,
    status: "queued",
    structured,
  }
}

function createdOf(item: unknown): number | undefined {
  if (!isConfigObject(item) || !isConfigObject(item.time)) return undefined

  return asCount(item.time.created)
}

function userQuestionRow(item: unknown): (PeerThreadRow & { role: "question" }) | undefined {
  if (!isConfigObject(item) || item.type !== "user") return undefined
  const id = asText(item.id)
  const text = asText(item.text)
  if (!id || !text) return undefined
  const metadata = isConfigObject(item.metadata) ? item.metadata : undefined
  if (parseStructuredEventPayload(text, metadata)) return undefined

  return {
    id,
    role: "question",
    origin: "user",
    category: "peer",
    from: "user",
    own: true,
    text,
    created: createdOf(item) ?? 0,
    status: metadata?.cancelled === true ? "cancelled" : "sent",
  }
}

function assistantAnswerRow(item: unknown): (PeerThreadRow & { role: "answer" }) | undefined {
  if (!isConfigObject(item) || item.type !== "assistant") return undefined
  const id = asText(item.id)
  if (!id) return undefined
  const parts = Array.isArray(item.content) ? item.content : []
  const texts = parts.flatMap((part) => {
    if (!isConfigObject(part) || part.type !== "text") return []
    const text = asText(part.text)
    return text ? [text] : []
  })
  const text = texts.join("\n\n")
  const time = isConfigObject(item.time) ? item.time : undefined
  const streaming = time ? asCount(time.completed) === undefined : false
  const error = isConfigObject(item.error) ? asText(item.error.message) : undefined

  if (!text && !error && !streaming) return undefined

  return {
    id,
    role: "answer",
    text: text || error || "",
    agent: asText(item.agent),
    created: createdOf(item) ?? 0,
    streaming,
    ...(error ? { error } : {}),
  }
}
