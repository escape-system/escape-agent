import { isConfigObject } from "@/settings/agentic/config"

/**
 * Wire values for the experimental agent panels (docs/13-ui.md).
 *
 * These routes are extensions: every parser ignores unknown fields and returns
 * `undefined` for a value it cannot read, so an older or newer server can never
 * make the session screen throw.
 */

/** `Store::session_node` derives exactly these states. */
export type SubagentState = "busy" | "idle" | "completed" | "suspended" | "failed" | "interrupted" | "archived"

export type SubagentNode = {
  id: string
  parentID?: string
  peerID?: string
  coordinatorID?: string
  agent: string
  model?: string
  /** Derived lifecycle state; see `Store::session_node`. */
  state: SubagentState
  /** Runtime liveness flag from `tree_runtime_snapshot.busy_sessions`. */
  busy?: boolean
  depth: number
  role: string
  spawnAllowed: boolean
  childCount: number
}

export type SubagentRetry = {
  sessionID: string
  attempt: number
  at: number
  message?: string
}

export type SubagentTree = {
  root: string
  nodes: SubagentNode[]
  treeBusy?: boolean
  waitingUser?: boolean
  retries?: SubagentRetry[]
}

/** One observer repair, from `GET /api/experimental/observer` or `observer.repaired`. */
export type ObserverRepair = {
  id?: string
  kind: string
  reason: string
  /** Repaired session, tool call or message. */
  target: string
  attempt: number
  created?: number
}

export type ObserverTargetBudget = {
  target: string
  used: number
  limit: number
}

export type ObserverBudget = {
  used: number
  limit: number
  exhausted: boolean
  targetExhausted: boolean
  windowMs: number
  nextResetMs?: number
  targets: ObserverTargetBudget[]
}

export type ObserverState = {
  enabled?: boolean
  model?: string
  activeStrips?: number
  budget?: ObserverBudget
  repairs?: ObserverRepair[]
}

export type Goal = {
  id: string
  rootID: string
  objective: string
  criteria: string[]
  status: string
  rounds: number
  stalls: number
  evidence: string[]
  /** Criteria the server reports as satisfied; absent on rows that predate it. */
  done?: number
  /** Total criteria the server reports; absent on rows that predate it. */
  total?: number
  model?: string
}

export type LaneStatus = {
  lane: string
  concurrency: number
  running: number
  queued: number
  held?: number
  scheduled?: number
}

export type LaneTicket = {
  id: string
  kind?: "command" | "prompt" | "restart" | "deploy"
  lane: string
  command: string
  /** The owning session, from `ownerSession`; `undefined` when the submitter was unknown. */
  owner?: string
  state:
    | "queued"
    | "running"
    | "held"
    | "scheduled"
    | "waiting_dep"
    | "pending_restart"
    | "succeeded"
    | "failed"
    | "cancelled"
    | "merged"
  queued: number
}

export type PeerMessage = {
  /** Inbox row id when the event carries one; used to fold the POST echo into the same row. */
  id: string
  from: string
  /** Sender agent id, when the event names one. */
  agent?: string
  /** `note`, `question`, `answer` or `report` for `talk`; absent for a hand-written message. */
  kind?: string
  /** Optional conversation/conveyor topic tag. */
  topic?: string
  /** Earlier message id this peer message replies to. */
  replyTo?: string
  /** Whether the sender requested a reply. */
  requestReply?: boolean
  /** Underlying durable inbox id when distinct from transcript message id. */
  inboxID?: string
  /** Delivery/execution failure text, if present. */
  error?: string
  /** Written from this drawer, not delivered by a peer. */
  own?: boolean
  text: string
  created: number
}

/** A non-empty string field, or `undefined` when it is absent or mistyped. */
export const asText = (value: unknown) => (typeof value === "string" && value ? value : undefined)
/** A finite numeric field, or `undefined` when it is absent or mistyped. */
export const asCount = (value: unknown) => (typeof value === "number" && Number.isFinite(value) ? value : undefined)
const list = (value: unknown) => (Array.isArray(value) ? value : [])

export function parseSubagentTree(value: unknown): SubagentTree | undefined {
  if (!isConfigObject(value)) return undefined
  const root = asText(value.root)
  if (!root) return undefined

  const retries = Array.isArray(value.retries)
    ? value.retries.flatMap((row): SubagentRetry[] => {
        if (!isConfigObject(row)) return []
        const sessionID = asText(row.sessionID ?? row.session_id)
        if (!sessionID) return []
        const message = asText(row.message)
        return [
          {
            sessionID,
            attempt: asCount(row.attempt) ?? 0,
            at: asCount(row.at ?? row.at_ms) ?? 0,
            ...(message ? { message } : {}),
          },
        ]
      })
    : undefined

  return {
    root,
    nodes: list(value.nodes).flatMap((node) => parseSubagentNode(node) ?? []),
    ...(typeof value.treeBusy === "boolean" ? { treeBusy: value.treeBusy } : {}),
    ...(typeof value.waitingUser === "boolean" ? { waitingUser: value.waitingUser } : {}),
    ...(retries && retries.length > 0 ? { retries } : {}),
  }
}

function parseSubagentNode(value: unknown): SubagentNode | undefined {
  if (!isConfigObject(value)) return undefined
  const id = asText(value.id)
  if (!id) return undefined
  const peerID = asText(value.peerID)
  const coordinatorID = asText(value.coordinatorID ?? value.coordinator_id)

  return {
    id,
    parentID: asText(value.parentID),
    ...(peerID ? { peerID } : {}),
    ...(coordinatorID ? { coordinatorID } : {}),
    agent: asText(value.agent) ?? "build",
    model: asText(value.model),
    state: subagentState(value.state),
    ...(typeof value.busy === "boolean" ? { busy: value.busy } : {}),
    depth: asCount(value.depth) ?? 0,
    role: asText(value.role) ?? "primary",
    spawnAllowed: value.spawnAllowed === true,
    childCount: asCount(value.childCount) ?? 0,
  }
}

/** Unknown states (a newer server) fall back to `idle`, never to a fake activity. */
function subagentState(value: unknown): SubagentState {
  const state = asText(value)
  switch (state) {
    case "busy":
    case "completed":
    case "suspended":
    case "failed":
    case "interrupted":
    case "archived":
      return state
    default:
      return "idle"
  }
}

export function parseObserverRepairs(value: unknown): ObserverRepair[] {
  return list(value).flatMap((row) => {
    if (!isConfigObject(row)) return []
    const kind = asText(row.kind)
    if (!kind) return []

    return [
      {
        id: asText(row.id),
        kind,
        reason: asText(row.reason) ?? "",
        target: asText(row.targetID) ?? asText(row.target) ?? "",
        attempt: asCount(row.attempt) ?? 0,
        created: timeOf(row.time),
      },
    ]
  })
}

/** `observer.repaired` carries no id and no timestamp: it is the newest row of the audit. */
export function parseObserverRepaired(value: unknown): ObserverRepair | undefined {
  if (!isConfigObject(value)) return undefined
  const kind = asText(value.kind)
  if (!kind) return undefined

  return {
    kind,
    reason: asText(value.reason) ?? "",
    target: asText(value.target) ?? asText(value.targetID) ?? "",
    attempt: asCount(value.attempt) ?? 0,
  }
}

export function parseObserverBudget(value: unknown): ObserverBudget | undefined {
  if (!isConfigObject(value)) return undefined

  const targets = list(value.targets).flatMap((row): ObserverTargetBudget[] => {
    if (!isConfigObject(row)) return []
    const target = asText(row.target)
    if (!target) return []

    return [
      {
        target,
        used: asCount(row.used) ?? 0,
        limit: asCount(row.limit) ?? 0,
      },
    ]
  })

  const nextResetMs = asCount(value.nextResetMs ?? value.next_reset_ms)

  return {
    used: asCount(value.rootUsed ?? value.root_used ?? value.used) ?? 0,
    limit: asCount(value.rootLimit ?? value.root_limit ?? value.limit) ?? 0,
    exhausted: value.exhausted === true,
    targetExhausted: (value.targetExhausted ?? value.target_exhausted) === true,
    windowMs: asCount(value.windowMs ?? value.window_ms) ?? 0,
    ...(nextResetMs !== undefined ? { nextResetMs } : {}),
    targets,
  }
}

export function parseObserverState(value: unknown): ObserverState {
  if (!isConfigObject(value)) return {}

  const state: ObserverState = {}
  if (typeof value.enabled === "boolean") state.enabled = value.enabled
  const model = asText(value.model)
  if (model) state.model = model
  const activeStrips = asCount(value.activeStrips ?? value.active_strips)
  if (activeStrips !== undefined) state.activeStrips = activeStrips
  const budget = parseObserverBudget(value.budget)
  if (budget) state.budget = budget
  if (Array.isArray(value.repairs)) state.repairs = parseObserverRepairs(value.repairs)

  return state
}

export function parseGoal(value: unknown): Goal | undefined {
  if (!isConfigObject(value)) return undefined
  const id = asText(value.id)
  const objective = asText(value.objective)
  if (!id || !objective) return undefined

  return {
    id,
    rootID: asText(value.rootID) ?? "",
    objective,
    criteria: list(value.criteria).filter((item): item is string => typeof item === "string"),
    status: asText(value.status) ?? "active",
    rounds: asCount(value.rounds) ?? 0,
    stalls: asCount(value.stalls) ?? 0,
    evidence: list(value.evidence).filter((item): item is string => typeof item === "string"),
    done: asCount(value.done),
    total: asCount(value.total),
    model: asText(value.model),
  }
}

export function parseLaneStatuses(value: unknown): LaneStatus[] {
  return list(value).flatMap((row) => {
    if (!isConfigObject(row)) return []
    const lane = asText(row.lane)
    if (!lane) return []

    return [
      {
        lane,
        concurrency: asCount(row.concurrency) ?? 0,
        running: asCount(row.running) ?? 0,
        queued: asCount(row.queued) ?? 0,
      },
    ]
  })
}

/**
 * One lane ticket event: `{lane, ticket, sessionID?}` where `ticket` is the
 * full ticket object (`lane.queued|started|finished|cancelled`).
 */
export function parseLaneTicket(value: unknown): LaneTicket | undefined {
  if (!isConfigObject(value)) return undefined
  const ticket = isConfigObject(value.ticket) ? value.ticket : isConfigObject(value.job) ? value.job : value
  const id = asText(ticket.id)
  const lane = asText(value.lane) ?? asText(ticket.lane)
  if (!id || !lane) return undefined

  const kindText = asText(ticket.kind)
  const kind =
    kindText === "command" || kindText === "prompt" || kindText === "restart" || kindText === "deploy"
      ? kindText
      : undefined

  return {
    id,
    ...(kind ? { kind } : {}),
    lane,
    command: asText(ticket.command) ?? asText(ticket.prompt) ?? asText(ticket.reason) ?? "",
    owner: asText(value.sessionID) ?? asText(ticket.ownerSession) ?? asText(ticket.notifySessionId),
    state: ticketState(ticket.state),
    queued: asCount(ticket.queuedMs) ?? 0,
  }
}

export const parseJob = parseLaneTicket

function ticketState(value: unknown): LaneTicket["state"] {
  const tag = isConfigObject(value) ? asText(value.state) : asText(value)
  switch (tag) {
    case "queued":
    case "running":
    case "held":
    case "scheduled":
    case "waiting_dep":
    case "pending_restart":
    case "succeeded":
    case "failed":
    case "cancelled":
    case "merged":
      return tag
    default:
      return "queued"
  }
}

/**
 * `subagent.peer.message`. The field names are matched loosely on purpose:
 * the event is an extension and the drawer must not lose a message to a rename.
 */
export function parsePeerMessage(value: unknown, sessionID: string): PeerMessage | undefined {
  if (!isConfigObject(value)) return undefined

  const target = asText(value.sessionID) ?? asText(value.target) ?? asText(value.targetID) ?? asText(value.to)
  if (target !== sessionID) return undefined

  const payload = isConfigObject(value.payload) ? value.payload : undefined
  const textBody = asText(value.text) ?? asText(value.message) ?? (payload ? asText(payload.text) : undefined)
  if (!textBody) return undefined

  const from =
    asText(value.from) ??
    asText(value.fromID) ??
    asText(value.fromSessionID) ??
    asText(value.sender) ??
    asText(value.source) ??
    "peer"
  const own = from === "user" || from === "you"
  const topic = asText(value.topic)
  const replyTo = asText(value.replyTo) ?? asText(value.reply_to)
  const requestReply = value.requestReply === true || value.request_reply === true
  const inboxID = asText(value.inboxID) ?? asText(value.inbox_id)
  const error = asText(value.error)
  const created = asCount(value.created) ?? timeOf(value.time) ?? Date.now()
  const id = asText(value.messageID) ?? asText(value.id) ?? `${from}:${created}`

  return {
    id,
    from,
    agent: asText(value.agent),
    kind: asText(value.kind),
    ...(topic ? { topic } : {}),
    ...(replyTo ? { replyTo } : {}),
    ...(requestReply ? { requestReply: true } : {}),
    ...(inboxID ? { inboxID } : {}),
    ...(error ? { error } : {}),
    ...(own ? { own: true } : {}),
    text: textBody,
    created,
  }
}

function timeOf(value: unknown) {
  return isConfigObject(value) ? asCount(value.created) : undefined
}
