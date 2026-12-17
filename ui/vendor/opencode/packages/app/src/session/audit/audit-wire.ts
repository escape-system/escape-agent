/**
 * Wire types, parsers and fetch client for `GET /api/session/{sid}/audit`
 * (`docs/34-mission-runtime.md` §6.3, `docs/17-interfaces.md`).
 *
 * The report is camelCase JSON with optional fields omitted rather than `null`.
 * Parsers copy only known fields and default missing sections, so an older or
 * newer server can never make the dialog throw: unknown fields are ignored and
 * malformed optional rows are dropped.
 */

export type AuditScope = "tree" | "session"

export type PolicyAlternative = {
  kind: string
  description: string
  tool?: string
  agent?: string
}

export type PolicyRecentAudit = {
  reasonCode: string
  action: string
  resource: string
  tool?: string
  alternative?: PolicyAlternative
  created: number
}

export type PolicyAudit = {
  denials: number
  byReason: Record<string, number>
  recent: PolicyRecentAudit[]
}

export type VerificationRecentAudit = {
  id?: string
  repoRoot: string
  snapshotHash: string
  recipeID?: string
  command: string
  status: string
  exitCode?: number
  durationMs?: number
  created: number
}

export type UnverifiedAudit = {
  repoRoot: string
  snapshotHash: string
  files: string[]
  failedVerifications?: VerificationRecentAudit[]
}

export type VerifyAudit = {
  nudges: number
  loops: number
  unverified: UnverifiedAudit[]
  recent: VerificationRecentAudit[]
}

export type BackgroundAudit = {
  requests: number
  noopRequests: number
  detachedWaits: number
  foregroundWaits: number
}

export type ObserverRepairsAudit = {
  notify: number
  steer: number
  requeue: number
  checkpoint: number
  cancelTool: number
  restartSubagent: number
  interrupt: number
}

export type ObserverAudit = {
  cancellations: number
  repairs: ObserverRepairsAudit
  checkpoints: number
}

export type LockWaitAudit = {
  total: number
  max: number
  p95: number
}

export type LongestWaitAudit = {
  jobID: string
  lane: string
  waitedMs: number
}

export type JobAudit = {
  queued: number
  running: number
  failed: number
  succeeded: number
  lockWaitMs: LockWaitAudit
  longestWait?: LongestWaitAudit
}

export type StepsAudit = {
  total: number
  perSession: Record<string, number>
  extensions: number
  limitHits: number
}

export type SessionTokensAudit = {
  input: number
  output: number
}

export type TokensAudit = {
  input: number
  output: number
  bySession: Record<string, SessionTokensAudit>
}

export type ContextAudit = {
  compactions: number
  peakTokens: number
}

export type UsageAudit = {
  steps: StepsAudit
  tokens: TokensAudit
  context: ContextAudit
}

export type ResourceAudit = {
  diskFreeBytes?: number
  ramAvailableBytes?: number
  activeTargetDirs?: string[]
}

export type AuditWarning = {
  code: string
  severity: "warn" | "critical"
  message: string
  count?: number
}

export type SessionAuditReport = {
  sessionID: string
  scope: string
  generated: number
  policy: PolicyAudit
  verify: VerifyAudit
  background: BackgroundAudit
  observer: ObserverAudit
  jobs: JobAudit
  usage: UsageAudit
  resources: ResourceAudit
  warnings: AuditWarning[]
}

export type AuditFetchResult =
  | { kind: "ok"; report: SessionAuditReport }
  | { kind: "unavailable"; reason: string }
  | { kind: "error"; message: string; status?: number }

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function text(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined
}

function stringOrEmpty(value: unknown): string {
  return typeof value === "string" ? value : ""
}

function finiteNumber(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined
}

/** Non-negative integer counter; malformed or negative values read as `0`. */
function count(value: unknown): number {
  const parsed = finiteNumber(value)
  return parsed !== undefined && parsed >= 0 ? Math.trunc(parsed) : 0
}

function optionalCount(value: unknown): number | undefined {
  const parsed = finiteNumber(value)
  return parsed !== undefined && parsed >= 0 ? Math.trunc(parsed) : undefined
}

function optionalInteger(value: unknown): number | undefined {
  const parsed = finiteNumber(value)
  return parsed !== undefined ? Math.trunc(parsed) : undefined
}

function epoch(value: unknown): number {
  return finiteNumber(value) ?? 0
}

const UNSAFE_KEYS = new Set(["__proto__", "constructor", "prototype"])

function numberMap(value: unknown): Record<string, number> {
  const result: Record<string, number> = {}
  if (!isRecord(value)) return result
  for (const [key, raw] of Object.entries(value)) {
    if (!key || UNSAFE_KEYS.has(key)) continue
    const parsed = finiteNumber(raw)
    if (parsed === undefined || parsed < 0) continue
    result[key] = Math.trunc(parsed)
  }
  return result
}

function tokenMap(value: unknown): Record<string, SessionTokensAudit> {
  const result: Record<string, SessionTokensAudit> = {}
  if (!isRecord(value)) return result
  for (const [key, raw] of Object.entries(value)) {
    if (!key || UNSAFE_KEYS.has(key)) continue
    if (isRecord(raw)) {
      result[key] = { input: count(raw.input), output: count(raw.output) }
      continue
    }
    // Tolerant of the abridged docs example where bySession maps a session id to one count.
    const parsed = finiteNumber(raw)
    if (parsed !== undefined && parsed >= 0) result[key] = { input: Math.trunc(parsed), output: 0 }
  }
  return result
}

function parseAlternative(raw: unknown): PolicyAlternative | undefined {
  if (!isRecord(raw)) return
  const kind = text(raw.kind)
  const description = typeof raw.description === "string" ? raw.description : undefined
  if (kind === undefined && description === undefined) return
  const tool = text(raw.tool)
  const agent = text(raw.agent)
  return {
    kind: kind ?? "",
    description: description ?? "",
    ...(tool !== undefined ? { tool } : {}),
    ...(agent !== undefined ? { agent } : {}),
  }
}

function parsePolicyRecent(raw: unknown): PolicyRecentAudit | undefined {
  if (!isRecord(raw)) return
  const reasonCode = text(raw.reasonCode)
  if (!reasonCode) return
  const tool = text(raw.tool)
  const alternative = parseAlternative(raw.alternative)
  return {
    reasonCode,
    action: stringOrEmpty(raw.action),
    resource: stringOrEmpty(raw.resource),
    ...(tool !== undefined ? { tool } : {}),
    ...(alternative !== undefined ? { alternative } : {}),
    created: epoch(raw.created),
  }
}

function parsePolicy(raw: unknown): PolicyAudit {
  if (!isRecord(raw)) return { denials: 0, byReason: {}, recent: [] }
  return {
    denials: count(raw.denials),
    byReason: numberMap(raw.byReason),
    recent: Array.isArray(raw.recent)
      ? raw.recent.flatMap((row) => parsePolicyRecent(row) ?? [])
      : [],
  }
}

function parseVerificationRecent(raw: unknown): VerificationRecentAudit | undefined {
  if (!isRecord(raw)) return
  const id = text(raw.id)
  const recipeID = text(raw.recipeID)
  const exitCode = optionalInteger(raw.exitCode)
  const durationMs = optionalCount(raw.durationMs)
  return {
    ...(id !== undefined ? { id } : {}),
    repoRoot: stringOrEmpty(raw.repoRoot),
    snapshotHash: stringOrEmpty(raw.snapshotHash),
    ...(recipeID !== undefined ? { recipeID } : {}),
    command: stringOrEmpty(raw.command),
    status: stringOrEmpty(raw.status),
    ...(exitCode !== undefined ? { exitCode } : {}),
    ...(durationMs !== undefined ? { durationMs } : {}),
    created: epoch(raw.created),
  }
}

function parseVerificationList(value: unknown): VerificationRecentAudit[] {
  return Array.isArray(value) ? value.flatMap((row) => parseVerificationRecent(row) ?? []) : []
}

function parseUnverified(raw: unknown): UnverifiedAudit | undefined {
  if (!isRecord(raw)) return
  const failed = parseVerificationList(raw.failedVerifications)
  return {
    repoRoot: stringOrEmpty(raw.repoRoot),
    snapshotHash: stringOrEmpty(raw.snapshotHash),
    files: Array.isArray(raw.files) ? raw.files.filter((item): item is string => typeof item === "string") : [],
    ...(failed.length > 0 ? { failedVerifications: failed } : {}),
  }
}

function parseVerify(raw: unknown): VerifyAudit {
  if (!isRecord(raw)) return { nudges: 0, loops: 0, unverified: [], recent: [] }
  return {
    nudges: count(raw.nudges),
    loops: count(raw.loops),
    unverified: Array.isArray(raw.unverified)
      ? raw.unverified.flatMap((row) => parseUnverified(row) ?? [])
      : [],
    recent: parseVerificationList(raw.recent),
  }
}

function parseBackground(raw: unknown): BackgroundAudit {
  if (!isRecord(raw)) return { requests: 0, noopRequests: 0, detachedWaits: 0, foregroundWaits: 0 }
  return {
    requests: count(raw.requests),
    noopRequests: count(raw.noopRequests),
    detachedWaits: count(raw.detachedWaits),
    foregroundWaits: count(raw.foregroundWaits),
  }
}

function parseRepairs(raw: unknown): ObserverRepairsAudit {
  const source = isRecord(raw) ? raw : {}
  return {
    notify: count(source.notify),
    steer: count(source.steer),
    requeue: count(source.requeue),
    checkpoint: count(source.checkpoint),
    cancelTool: count(source.cancelTool),
    restartSubagent: count(source.restartSubagent),
    interrupt: count(source.interrupt),
  }
}

function parseObserver(raw: unknown): ObserverAudit {
  if (!isRecord(raw)) {
    return { cancellations: 0, repairs: parseRepairs(undefined), checkpoints: 0 }
  }
  return {
    cancellations: count(raw.cancellations),
    repairs: parseRepairs(raw.repairs),
    checkpoints: count(raw.checkpoints),
  }
}

function parseLongestWait(raw: unknown): LongestWaitAudit | undefined {
  if (!isRecord(raw)) return
  const jobID = text(raw.jobID)
  if (!jobID) return
  return {
    jobID,
    lane: stringOrEmpty(raw.lane),
    waitedMs: count(raw.waitedMs),
  }
}

function parseJobs(raw: unknown): JobAudit {
  const source = isRecord(raw) ? raw : {}
  const lock = isRecord(source.lockWaitMs) ? source.lockWaitMs : {}
  const longestWait = parseLongestWait(source.longestWait)
  return {
    queued: count(source.queued),
    running: count(source.running),
    failed: count(source.failed),
    succeeded: count(source.succeeded),
    lockWaitMs: {
      total: count(lock.total),
      max: count(lock.max),
      p95: count(lock.p95),
    },
    ...(longestWait !== undefined ? { longestWait } : {}),
  }
}

function parseUsage(raw: unknown): UsageAudit {
  const source = isRecord(raw) ? raw : {}
  const steps = isRecord(source.steps) ? source.steps : {}
  const tokens = isRecord(source.tokens) ? source.tokens : {}
  const context = isRecord(source.context) ? source.context : {}
  return {
    steps: {
      total: count(steps.total),
      perSession: numberMap(steps.perSession),
      extensions: count(steps.extensions),
      limitHits: count(steps.limitHits),
    },
    tokens: {
      input: count(tokens.input),
      output: count(tokens.output),
      bySession: tokenMap(tokens.bySession),
    },
    context: {
      compactions: count(context.compactions),
      peakTokens: count(context.peakTokens),
    },
  }
}

function parseResources(raw: unknown): ResourceAudit {
  if (!isRecord(raw)) return {}
  const diskFreeBytes = optionalCount(raw.diskFreeBytes)
  const ramAvailableBytes = optionalCount(raw.ramAvailableBytes)
  const dirs = Array.isArray(raw.activeTargetDirs)
    ? raw.activeTargetDirs.filter((item): item is string => typeof item === "string" && item.length > 0)
    : []
  return {
    ...(diskFreeBytes !== undefined ? { diskFreeBytes } : {}),
    ...(ramAvailableBytes !== undefined ? { ramAvailableBytes } : {}),
    ...(dirs.length > 0 ? { activeTargetDirs: dirs } : {}),
  }
}

function parseWarning(raw: unknown): AuditWarning | undefined {
  if (!isRecord(raw)) return
  const code = text(raw.code)
  if (!code) return
  const countValue = optionalCount(raw.count)
  return {
    code,
    severity: raw.severity === "critical" ? "critical" : "warn",
    message: stringOrEmpty(raw.message),
    ...(countValue !== undefined ? { count: countValue } : {}),
  }
}

function parseWarnings(raw: unknown): AuditWarning[] {
  return Array.isArray(raw) ? raw.flatMap((row) => parseWarning(row) ?? []) : []
}

/** Parses `SessionAuditReport`, ignoring unknown fields and defaulting omitted sections. */
export function parseSessionAuditReport(raw: unknown): SessionAuditReport | undefined {
  if (!isRecord(raw)) return
  const sessionID = text(raw.sessionID)
  if (!sessionID) return
  const scope = raw.scope === "session" || raw.scope === "tree" ? raw.scope : text(raw.scope) ?? "tree"
  return {
    sessionID,
    scope,
    generated: epoch(raw.generated),
    policy: parsePolicy(raw.policy),
    verify: parseVerify(raw.verify),
    background: parseBackground(raw.background),
    observer: parseObserver(raw.observer),
    jobs: parseJobs(raw.jobs),
    usage: parseUsage(raw.usage),
    resources: parseResources(raw.resources),
    warnings: parseWarnings(raw.warnings),
  }
}

async function readErrorInfo(response: Response): Promise<{ message?: string; tag?: string }> {
  try {
    const body = await response.text()
    if (!body) return {}
    const parsed: unknown = JSON.parse(body)
    if (!isRecord(parsed)) return {}
    const message =
      typeof parsed.message === "string" && parsed.message
        ? parsed.message
        : isRecord(parsed.data) && typeof parsed.data.message === "string" && parsed.data.message
          ? parsed.data.message
          : isRecord(parsed.error) && typeof parsed.error.message === "string" && parsed.error.message
            ? parsed.error.message
            : undefined
    const tag = typeof parsed._tag === "string" ? parsed._tag : undefined
    return { message, tag }
  } catch {
    // Not a JSON error body.
    return {}
  }
}

function errorMessage(error: unknown): string {
  return error instanceof Error && error.message ? error.message : String(error)
}

/**
 * Fetches `GET /api/session/{sid}/audit?scope=tree|session`. A `503` (subsystem
 * detached) or `405` (older server without the route) is `unavailable`; `404`
 * and network/transport failures are `error`, each carrying a visible reason.
 */
export async function fetchSessionAudit(input: {
  url: string
  password?: string
  sessionID: string
  scope?: AuditScope
  since?: number
  fetch?: typeof globalThis.fetch
  signal?: AbortSignal
}): Promise<AuditFetchResult> {
  const base = input.url.endsWith("/") ? input.url : `${input.url}/`
  let target: URL
  try {
    target = new URL(`api/session/${encodeURIComponent(input.sessionID)}/audit`, base)
  } catch (error) {
    return { kind: "error", message: errorMessage(error) }
  }
  target.searchParams.set("scope", input.scope ?? "tree")
  if (input.since !== undefined && Number.isFinite(input.since)) target.searchParams.set("since", String(Math.trunc(input.since)))

  const fetcher = input.fetch ?? globalThis.fetch
  const headers: Record<string, string> = { accept: "application/json" }
  if (input.password) headers.Authorization = `Basic ${btoa(`opencode:${input.password}`)}`

  let response: Response
  try {
    response = await fetcher(target, { method: "GET", headers, signal: input.signal })
  } catch (error) {
    return { kind: "error", message: errorMessage(error) }
  }

  if (response.status === 200) {
    let body: unknown
    try {
      body = await response.json()
    } catch {
      return { kind: "error", message: "Malformed session audit response" }
    }
    const report = parseSessionAuditReport(body)
    if (!report) return { kind: "error", message: "Malformed session audit response" }
    return { kind: "ok", report }
  }

  if (response.status === 503) {
    const info = await readErrorInfo(response)
    return { kind: "unavailable", reason: info.message ?? "Session audit service is unavailable" }
  }

  if (response.status === 405) {
    const info = await readErrorInfo(response)
    return { kind: "unavailable", reason: info.message ?? "Session audit is not available on this server" }
  }

  const info = await readErrorInfo(response)
  if (response.status === 404) {
    return {
      kind: "error",
      status: 404,
      message: info.message ?? `Session not found: ${input.sessionID}`,
    }
  }
  return {
    kind: "error",
    status: response.status,
    message: info.message ?? `Session audit request failed with status ${response.status}`,
  }
}
