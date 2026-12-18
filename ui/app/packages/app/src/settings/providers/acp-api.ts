import { onCleanup, onMount } from "solid-js"
import { useQuery, useQueryClient } from "@tanstack/solid-query"
import { useServerSDK } from "@/runtime/server/client"
import { isConfigObject, serverMessage, useAgenticRequest } from "@/settings/agentic/config"
import { attachAcpEventStream } from "./acp-events"

export type AntigravityAuthMethod =
  | "oauth-personal"
  | "oauth-business"
  | "gemini-api-key"
  | "agent-platform"

export type InstallPhase =
  | "idle"
  | "checking"
  | "downloading"
  | "extracting"
  | "validating"
  | "installed"
  | "failed"

export interface InstallState {
  phase: InstallPhase
  supported: boolean
  active_version?: string
  active_path?: string
  latest_version?: string
  bytes_downloaded?: number
  bytes_total?: number
  error?: string
}

export type AuthProgressStatus = "idle" | "pending" | "authenticated" | "failed" | "cancelled"

export interface AuthFlowSnapshot {
  status: AuthProgressStatus
  method: AntigravityAuthMethod
  authUrl?: string
  redirectKind?: "loopback" | "code"
  error?: string
}

export interface AntigravityUsageWindow {
  id: string
  kind: "session" | "weekly" | "other"
  label: string
  used_percent: number
  resets_at?: string
  window_duration_mins?: number
}

export interface AntigravityUsageReport {
  available: boolean
  checked_at: string
  reason?: string
  message?: string
  windows: AntigravityUsageWindow[]
}

export interface PermissionChoiceSnapshot {
  optionId: string
  name: string
  kind: string
  securityWarning?: string
}

export interface PendingPermissionSnapshot {
  requestId: string
  sessionId: string
  toolCallId: string
  title?: string
  kind?: string
  command?: string
  options: PermissionChoiceSnapshot[]
}

export interface QuestionChoice {
  value: string
  label: string
  description: string
}

export interface NormalizedQuestion {
  id: string
  header: string
  question: string
  multi_select: boolean
  allow_custom_answer: boolean
  options: QuestionChoice[]
}

export interface PendingQuestionSnapshot {
  requestId: string
  sessionId?: string
  questions: NormalizedQuestion[]
  message?: string
}

export interface AcpSessionSummary {
  sessionId: string
  cwd: string
  modeId: string
  broken: boolean
}

export interface AcpProfileSnapshot {
  id: string
  label: string
  authMethod: AntigravityAuthMethod
  signedIn: boolean
  coolingDown: boolean
  cooldownRemainingSecs?: number
  lastError?: string
  usage?: AntigravityUsageReport
}

export interface AntigravityAcpStatus {
  available: boolean
  executable?: string
  source?: string
  version?: string
  connected: boolean
  signedIn: boolean
  authMethod: AntigravityAuthMethod
  activeProfileId: string
  profiles: AcpProfileSnapshot[]
  install: InstallState
  authFlow: AuthFlowSnapshot
  sessions: AcpSessionSummary[]
  pendingPermissions: PendingPermissionSnapshot[]
  pendingQuestions: PendingQuestionSnapshot[]
  usage?: AntigravityUsageReport
}

export const ACP_STATUS_QUERY_KEY = ["antigravity", "acp", "status"] as const

export function isInstallBusy(phase: InstallPhase | undefined): boolean {
  return phase === "checking" || phase === "downloading" || phase === "extracting" || phase === "validating"
}

export function clampPercent(raw: number): number {
  if (!Number.isFinite(raw)) return 0
  return Math.max(0, Math.min(100, raw))
}

function parseProfile(raw: unknown): AcpProfileSnapshot | undefined {
  if (!isConfigObject(raw) || typeof raw.id !== "string") return undefined
  const untilMs = typeof raw.cooldownUntilMs === "number" ? raw.cooldownUntilMs : undefined
  const remainingFromUntil =
    untilMs !== undefined && untilMs > Date.now() ? Math.ceil((untilMs - Date.now()) / 1000) : undefined
  const remaining =
    typeof raw.cooldownRemainingSecs === "number" ? raw.cooldownRemainingSecs : remainingFromUntil
  return {
    id: raw.id,
    label: typeof raw.label === "string" && raw.label ? raw.label : raw.id,
    authMethod:
      typeof raw.authMethod === "string"
        ? (raw.authMethod as AntigravityAuthMethod)
        : "oauth-personal",
    signedIn: raw.signedIn === true,
    coolingDown: raw.coolingDown === true || remaining !== undefined,
    cooldownRemainingSecs: remaining,
    lastError:
      typeof raw.lastError === "string"
        ? raw.lastError
        : typeof raw.cooldownReason === "string"
          ? raw.cooldownReason
          : undefined,
    usage: isConfigObject(raw.usage) ? (raw.usage as unknown as AntigravityUsageReport) : undefined,
  }
}

export function parseAcpStatus(raw: unknown): AntigravityAcpStatus | undefined {
  if (!isConfigObject(raw)) return undefined
  if (!isConfigObject(raw.install) || !isConfigObject(raw.authFlow)) return undefined
  const authMethod =
    typeof raw.authMethod === "string"
      ? (raw.authMethod as AntigravityAuthMethod)
      : "oauth-personal"
  const activeProfileId =
    typeof raw.activeProfileId === "string" && raw.activeProfileId
      ? raw.activeProfileId
      : "default"
  const profiles: AcpProfileSnapshot[] = Array.isArray(raw.profiles)
    ? raw.profiles.flatMap((entry) => {
        const parsed = parseProfile(entry)
        return parsed ? [parsed] : []
      })
    : []
  const install: InstallState = {
    phase: typeof raw.install.phase === "string" ? (raw.install.phase as InstallPhase) : "idle",
    supported: raw.install.supported === true,
    active_version: typeof raw.install.active_version === "string" ? raw.install.active_version : undefined,
    active_path: typeof raw.install.active_path === "string" ? raw.install.active_path : undefined,
    latest_version: typeof raw.install.latest_version === "string" ? raw.install.latest_version : undefined,
    bytes_downloaded: typeof raw.install.bytes_downloaded === "number" ? raw.install.bytes_downloaded : undefined,
    bytes_total: typeof raw.install.bytes_total === "number" ? raw.install.bytes_total : undefined,
    error: typeof raw.install.error === "string" ? raw.install.error : undefined,
  }
  const authFlow: AuthFlowSnapshot = {
    status: typeof raw.authFlow.status === "string" ? (raw.authFlow.status as AuthProgressStatus) : "idle",
    method: typeof raw.authFlow.method === "string" ? (raw.authFlow.method as AntigravityAuthMethod) : authMethod,
    authUrl: typeof raw.authFlow.authUrl === "string" ? raw.authFlow.authUrl : undefined,
    redirectKind:
      raw.authFlow.redirectKind === "loopback" || raw.authFlow.redirectKind === "code"
        ? raw.authFlow.redirectKind
        : undefined,
    error: typeof raw.authFlow.error === "string" ? raw.authFlow.error : undefined,
  }
  const usageRaw = isConfigObject(raw.usage) ? raw.usage : undefined
  const usage: AntigravityUsageReport | undefined = usageRaw
    ? {
        available: usageRaw.available === true,
        checked_at: typeof usageRaw.checked_at === "string" ? usageRaw.checked_at : "",
        reason: typeof usageRaw.reason === "string" ? usageRaw.reason : undefined,
        message: typeof usageRaw.message === "string" ? usageRaw.message : undefined,
        windows: Array.isArray(usageRaw.windows)
          ? usageRaw.windows.filter(isConfigObject).map((w) => ({
              id: typeof w.id === "string" ? w.id : "",
              kind: w.kind === "session" || w.kind === "weekly" ? w.kind : "other",
              label: typeof w.label === "string" ? w.label : "Usage",
              used_percent: typeof w.used_percent === "number" ? clampPercent(w.used_percent) : 0,
              resets_at: typeof w.resets_at === "string" ? w.resets_at : undefined,
              window_duration_mins: typeof w.window_duration_mins === "number" ? w.window_duration_mins : undefined,
            }))
          : [],
      }
    : undefined

  return {
    available: raw.available === true,
    executable: typeof raw.executable === "string" ? raw.executable : undefined,
    source: typeof raw.source === "string" ? raw.source : undefined,
    version: typeof raw.version === "string" ? raw.version : undefined,
    connected: raw.connected === true,
    signedIn: raw.signedIn === true,
    authMethod,
    activeProfileId,
    profiles,
    install,
    authFlow,
    sessions: Array.isArray(raw.sessions) ? (raw.sessions as AcpSessionSummary[]) : [],
    pendingPermissions: Array.isArray(raw.pendingPermissions)
      ? (raw.pendingPermissions as PendingPermissionSnapshot[])
      : [],
    pendingQuestions: Array.isArray(raw.pendingQuestions)
      ? (raw.pendingQuestions as PendingQuestionSnapshot[])
      : [],
    usage,
  }
}

export function useAntigravityAcp() {
  const sdk = useServerSDK()
  const request = useAgenticRequest()
  const client = useQueryClient()

  const callJson = async <T = unknown>(
    path: string,
    body?: unknown,
    methodOverride?: "GET" | "POST" | "DELETE",
  ): Promise<T> => {
    const method = methodOverride ?? (body === undefined && path.endsWith("/status") ? "GET" : "POST")
    const response = await request(path, {
      method,
      body: body === undefined ? undefined : JSON.stringify(body),
    })
    if (!response.ok) throw new Error(await serverMessage(response))
    if (response.status === 204) return undefined as T
    const json = (await response.json()) as { data?: T }
    return (json.data ?? json) as T
  }

  const invalidate = () => client.invalidateQueries({ queryKey: [sdk.scope, ...ACP_STATUS_QUERY_KEY] })
  const invalidateQuotas = () => client.invalidateQueries({ queryKey: [sdk.scope, "quotas"] })

  onMount(() => {
    const stop = attachAcpEventStream(sdk, {
      invalidateStatus: () => void invalidate(),
      invalidateQuotas: () => void invalidateQuotas(),
    })
    onCleanup(stop)
  })

  const query = useQuery<AntigravityAcpStatus | undefined>(() => ({
    queryKey: [sdk.scope, ...ACP_STATUS_QUERY_KEY],
    queryFn: async () => {
      const response = await request("/api/antigravity/acp/status")
      if (response.status === 503 || response.status === 404) return undefined
      if (!response.ok) throw new Error(await serverMessage(response))
      const payload = (await response.json()) as { data?: unknown }
      return parseAcpStatus(payload.data)
    },
    retry: false,
    staleTime: 10_000,
    refetchInterval: (q) => {
      const current = q.state.data
      if (!current) return false
      if (isInstallBusy(current.install.phase) || current.authFlow.status === "pending") return 2_000
      return false
    },
  }))

  const mutateAndRefresh = async <T = unknown>(
    path: string,
    body?: unknown,
    methodOverride?: "GET" | "POST" | "DELETE",
  ): Promise<T> => {
    const res = await callJson<T>(path, body, methodOverride)
    await invalidate()
    return res
  }

  return {
    query,
    invalidate,
    install: () => mutateAndRefresh("/api/antigravity/acp/install"),
    uninstall: () => mutateAndRefresh("/api/antigravity/acp/uninstall"),
    authStart: (params: {
      method: AntigravityAuthMethod
      apiKey?: string
      gcpProject?: string
      gcpLocation?: string
    }) => mutateAndRefresh("/api/antigravity/acp/auth/start", params),
    submitCode: (code: string) => mutateAndRefresh("/api/antigravity/acp/auth/code", { code }),
    submitCallback: (url: string) => mutateAndRefresh("/api/antigravity/acp/auth/callback", { url }),
    cancelAuth: () => mutateAndRefresh("/api/antigravity/acp/auth/cancel"),
    logout: () => mutateAndRefresh("/api/antigravity/acp/auth/logout"),
    refreshUsage: () => mutateAndRefresh("/api/antigravity/acp/usage/refresh"),
    addProfile: (params: { id: string; label?: string; authMethod?: AntigravityAuthMethod }) =>
      mutateAndRefresh("/api/antigravity/acp/profiles", params, "POST"),
    selectProfile: (id: string) =>
      mutateAndRefresh(`/api/antigravity/acp/profiles/${encodeURIComponent(id)}/select`, undefined, "POST"),
    removeProfile: (id: string) =>
      mutateAndRefresh(`/api/antigravity/acp/profiles/${encodeURIComponent(id)}`, undefined, "DELETE"),
    rotateProfile: () => mutateAndRefresh("/api/antigravity/acp/profiles/rotate", undefined, "POST"),
    createSession: (params: { cwd: string; modeId?: string }) =>
      mutateAndRefresh<{ sessionId: string }>("/api/antigravity/acp/sessions", params, "POST"),
    sendPrompt: (sessionId: string, text: string) =>
      mutateAndRefresh(`/api/antigravity/acp/sessions/${encodeURIComponent(sessionId)}/prompt`, { text }, "POST"),
    cancelPrompt: (sessionId: string) =>
      mutateAndRefresh(`/api/antigravity/acp/sessions/${encodeURIComponent(sessionId)}/cancel`, {}, "POST"),
    setSessionMode: (sessionId: string, modeId: string) =>
      mutateAndRefresh(
        `/api/antigravity/acp/sessions/${encodeURIComponent(sessionId)}/mode`,
        { modeId },
        "POST",
      ),
    closeSession: (sessionId: string) =>
      mutateAndRefresh(`/api/antigravity/acp/sessions/${encodeURIComponent(sessionId)}/close`, undefined, "POST"),
    replyPermission: (requestId: string, optionId?: string) =>
      mutateAndRefresh(
        `/api/antigravity/acp/permissions/${encodeURIComponent(requestId)}/reply`,
        optionId ? { optionId } : {},
      ),
    replyQuestion: (requestId: string, answers?: Record<string, string[]>) =>
      mutateAndRefresh(
        `/api/antigravity/acp/questions/${encodeURIComponent(requestId)}/reply`,
        answers ? { answers } : {},
      ),
  }
}
