import { useQuery, useQueryClient } from "@tanstack/solid-query"
import { extractServerError, isJsonRecord, useApiFetch } from "@/runtime/server/api-fetch"
import { useServerSDK } from "@/runtime/server/client"

export type ExternalAgentKind =
  | "antigravity"
  | "claude-code"
  | "codex"
  | "gemini-cli"
  | "copilot"
  | "kiro"
  | "goose"
  | "registry"
  | "custom"

export type ExternalAgentProtocol = "acp-v1" | "codex-app-server"

export type ExternalAgentAuthKind =
  | "oauth-browser"
  | "device-code"
  | "cli-login"
  | "api-key"
  | "agent-platform"
  | "env-key"

export type ExternalAgentInstallKind = "managed-binary" | "registry-archive" | "npm-package" | "manual"

export type ExternalAgentInstallPhase =
  | "idle"
  | "checking"
  | "downloading"
  | "extracting"
  | "installing"
  | "validating"
  | "installed"
  | "failed"
  | "cancelled"

export type ExternalAgentAuthFlowStatus = "idle" | "starting" | "pending" | "succeeded" | "failed" | "cancelled"

export interface ExternalAgentInstallState {
  phase: ExternalAgentInstallPhase
  supported: boolean
  strategy: ExternalAgentInstallKind
  activeVersion?: string
  activePath?: string
  latestVersion?: string
  bytesDownloaded?: number
  bytesTotal?: number
  error?: string
  unsupportedReason?: string
  logTail?: string
}

export interface ExternalAgentAuthFlowState {
  status: ExternalAgentAuthFlowStatus
  profileId?: string
  authUrl?: string
  userCode?: string
  interactive?: boolean
  outputLines?: string[]
  message?: string
  error?: string
  startedAt?: number
  updatedAt?: number
}

export interface ExternalAgentUsageWindow {
  id: string
  label: string
  usedPercent: number
  resetsAt?: number
  windowDurationMins?: number
}

export interface ExternalAgentUsageSnapshot {
  available: boolean
  checkedAt: number
  planType?: string
  message?: string
  windows: ExternalAgentUsageWindow[]
}

export interface ExternalAgentProfileSummary {
  id: string
  label: string
  active?: boolean
  signedIn?: boolean
  createdAt: number
  lastUsedAt?: number
}

export interface ExternalAgentAuthDescriptor {
  id: string
  kind: ExternalAgentAuthKind
  label: string
  usesBrowser?: boolean
  requiresGcpProject?: boolean
  description?: string
}

export interface ExternalAgentDescriptor {
  id: string
  providerId: string
  displayName: string
  vendor: string
  kind: ExternalAgentKind
  protocol: ExternalAgentProtocol
  description: string
  binaryNames: string[]
  defaultArgs: string[]
  registryId?: string
  minVersion?: string
  recommendedVersion?: string
  installHint?: string
  installCommand?: string
  installStrategy?: ExternalAgentInstallKind
  npmPackage?: string
  companionNpmPackages?: string[]
  githubReleaseRepo?: string
  iconId?: string
  supportsDeviceCode?: boolean
  loginCommand?: string
  docsUrl?: string
  supportsProfiles?: boolean
  tosSafe: boolean
  controlPlaneRoute: string
  subscriptionPlans: string[]
  authMethods: ExternalAgentAuthDescriptor[]
}

export type ExternalAgentAvailability =
  | "ready"
  | "auth-required"
  | "not-installed"
  | "too-old"
  | "unavailable"
  | "error"

/** Mirrors `escape_types::ExternalAgentStatus` (camelCase, optional fields omitted). */
export interface ExternalAgentStatus {
  descriptor: ExternalAgentDescriptor
  availability: ExternalAgentAvailability
  installed: boolean
  binaryPath?: string
  installedVersion?: string
  signedIn: boolean
  activeProfileId?: string
  profileCount: number
  canInstall: boolean
  canUninstall?: boolean
  managedInstall?: boolean
  canManageProfiles: boolean
  canRefreshUsage: boolean
  message?: string
  install?: ExternalAgentInstallState
  authFlow?: ExternalAgentAuthFlowState
  usage?: ExternalAgentUsageSnapshot
  profiles?: ExternalAgentProfileSummary[]
}

export type ExternalAgentsSnapshot =
  | { available: true; agents: ExternalAgentStatus[] }
  | { available: false; reason: string }

const AVAILABILITIES = new Set<ExternalAgentAvailability>([
  "ready",
  "auth-required",
  "not-installed",
  "too-old",
  "unavailable",
  "error",
])

const PROTOCOLS = new Set<ExternalAgentProtocol>(["acp-v1", "codex-app-server"])

const KINDS = new Set<ExternalAgentKind>([
  "antigravity",
  "claude-code",
  "codex",
  "gemini-cli",
  "copilot",
  "kiro",
  "goose",
  "registry",
  "custom",
])

const INSTALL_KINDS = new Set<ExternalAgentInstallKind>([
  "managed-binary",
  "registry-archive",
  "npm-package",
  "manual",
])

const INSTALL_PHASES = new Set<ExternalAgentInstallPhase>([
  "idle",
  "checking",
  "downloading",
  "extracting",
  "installing",
  "validating",
  "installed",
  "failed",
  "cancelled",
])

const AUTH_FLOW_STATUSES = new Set<ExternalAgentAuthFlowStatus>([
  "idle",
  "starting",
  "pending",
  "succeeded",
  "failed",
  "cancelled",
])

export function isExternalInstallBusy(phase?: ExternalAgentInstallPhase): boolean {
  return (
    phase === "checking" ||
    phase === "downloading" ||
    phase === "extracting" ||
    phase === "installing" ||
    phase === "validating"
  )
}

export function isExternalAuthBusy(status?: ExternalAgentAuthFlowStatus): boolean {
  return status === "starting" || status === "pending"
}

const asString = (value: unknown): string | undefined => (typeof value === "string" && value ? value : undefined)
const asNumber = (value: unknown): number | undefined =>
  typeof value === "number" && Number.isFinite(value) ? value : undefined
const asStrings = (value: unknown): string[] =>
  Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : []

function parseInstallState(value: unknown): ExternalAgentInstallState | undefined {
  if (!isJsonRecord(value)) return undefined
  const phase = asString(value.phase) as ExternalAgentInstallPhase | undefined
  const strategy = asString(value.strategy) as ExternalAgentInstallKind | undefined
  if (!phase || !INSTALL_PHASES.has(phase) || !strategy || !INSTALL_KINDS.has(strategy)) return undefined
  const state: ExternalAgentInstallState = {
    phase,
    supported: value.supported === true,
    strategy,
  }
  const activeVersion = asString(value.activeVersion)
  const activePath = asString(value.activePath)
  const latestVersion = asString(value.latestVersion)
  const bytesDownloaded = asNumber(value.bytesDownloaded)
  const bytesTotal = asNumber(value.bytesTotal)
  const error = asString(value.error)
  const unsupportedReason = asString(value.unsupportedReason)
  const logTail = asString(value.logTail)
  if (activeVersion) state.activeVersion = activeVersion
  if (activePath) state.activePath = activePath
  if (latestVersion) state.latestVersion = latestVersion
  if (bytesDownloaded !== undefined) state.bytesDownloaded = bytesDownloaded
  if (bytesTotal !== undefined) state.bytesTotal = bytesTotal
  if (error) state.error = error
  if (unsupportedReason) state.unsupportedReason = unsupportedReason
  if (logTail) state.logTail = logTail
  return state
}

function parseAuthFlowState(value: unknown): ExternalAgentAuthFlowState | undefined {
  if (!isJsonRecord(value)) return undefined
  const status = asString(value.status) as ExternalAgentAuthFlowStatus | undefined
  if (!status || !AUTH_FLOW_STATUSES.has(status)) return undefined
  const flow: ExternalAgentAuthFlowState = { status }
  const profileId = asString(value.profileId)
  const authUrl = asString(value.authUrl)
  const userCode = asString(value.userCode)
  const message = asString(value.message)
  const error = asString(value.error)
  const startedAt = asNumber(value.startedAt)
  const updatedAt = asNumber(value.updatedAt)
  if (profileId) flow.profileId = profileId
  if (authUrl) flow.authUrl = authUrl
  if (userCode) flow.userCode = userCode
  if (value.interactive === true) flow.interactive = true
  const outputLines = asStrings(value.outputLines)
  if (outputLines.length > 0) flow.outputLines = outputLines
  if (message) flow.message = message
  if (error) flow.error = error
  if (startedAt !== undefined) flow.startedAt = startedAt
  if (updatedAt !== undefined) flow.updatedAt = updatedAt
  return flow
}

function parseProfile(value: unknown): ExternalAgentProfileSummary | undefined {
  if (!isJsonRecord(value)) return undefined
  const id = asString(value.id)
  const label = asString(value.label)
  const createdAt = asNumber(value.createdAt)
  if (!id || !label || createdAt === undefined) return undefined
  const summary: ExternalAgentProfileSummary = { id, label, createdAt }
  if (value.active === true) summary.active = true
  if (value.signedIn === true) summary.signedIn = true
  const lastUsedAt = asNumber(value.lastUsedAt)
  if (lastUsedAt !== undefined) summary.lastUsedAt = lastUsedAt
  return summary
}

function parseAuthDescriptor(value: unknown): ExternalAgentAuthDescriptor | undefined {
  if (!isJsonRecord(value)) return undefined
  const id = asString(value.id)
  const kind = asString(value.kind) as ExternalAgentAuthKind | undefined
  const label = asString(value.label)
  if (!id || !kind || !label) return undefined
  const result: ExternalAgentAuthDescriptor = { id, kind, label }
  if (value.usesBrowser === true) result.usesBrowser = true
  if (value.requiresGcpProject === true) result.requiresGcpProject = true
  const description = asString(value.description)
  if (description) result.description = description
  return result
}

function parseDescriptor(value: unknown): ExternalAgentDescriptor | undefined {
  if (!isJsonRecord(value)) return undefined
  const id = asString(value.id)
  const providerId = asString(value.providerId)
  const displayName = asString(value.displayName)
  const vendor = asString(value.vendor)
  const kind = asString(value.kind) as ExternalAgentKind | undefined
  const protocol = asString(value.protocol) as ExternalAgentProtocol | undefined
  const description = typeof value.description === "string" ? value.description : ""
  const controlPlaneRoute = asString(value.controlPlaneRoute)

  if (
    !id ||
    !providerId ||
    !displayName ||
    !vendor ||
    !kind ||
    !KINDS.has(kind) ||
    !protocol ||
    !PROTOCOLS.has(protocol) ||
    !controlPlaneRoute
  ) {
    return undefined
  }

  const descriptor: ExternalAgentDescriptor = {
    id,
    providerId,
    displayName,
    vendor,
    kind,
    protocol,
    description,
    binaryNames: asStrings(value.binaryNames),
    defaultArgs: asStrings(value.defaultArgs),
    tosSafe: value.tosSafe === true,
    controlPlaneRoute,
    subscriptionPlans: asStrings(value.subscriptionPlans),
    authMethods: Array.isArray(value.authMethods)
      ? value.authMethods.flatMap((entry) => {
          const parsed = parseAuthDescriptor(entry)
          return parsed ? [parsed] : []
        })
      : [],
  }

  const registryId = asString(value.registryId)
  const minVersion = asString(value.minVersion)
  const recommendedVersion = asString(value.recommendedVersion)
  const installHint = asString(value.installHint)
  const installCommand = asString(value.installCommand)
  const installStrategy = asString(value.installStrategy) as ExternalAgentInstallKind | undefined
  const npmPackage = asString(value.npmPackage)
  const loginCommand = asString(value.loginCommand)
  const docsUrl = asString(value.docsUrl)
  if (registryId) descriptor.registryId = registryId
  if (minVersion) descriptor.minVersion = minVersion
  if (recommendedVersion) descriptor.recommendedVersion = recommendedVersion
  if (installHint) descriptor.installHint = installHint
  if (installCommand) descriptor.installCommand = installCommand
  if (installStrategy && INSTALL_KINDS.has(installStrategy)) descriptor.installStrategy = installStrategy
  if (npmPackage) descriptor.npmPackage = npmPackage
  const companionNpmPackages = asStrings(value.companionNpmPackages)
  if (companionNpmPackages.length > 0) descriptor.companionNpmPackages = companionNpmPackages
  const githubReleaseRepo = asString(value.githubReleaseRepo)
  if (githubReleaseRepo) descriptor.githubReleaseRepo = githubReleaseRepo
  const iconId = asString(value.iconId)
  if (iconId) descriptor.iconId = iconId
  if (value.supportsDeviceCode === true) descriptor.supportsDeviceCode = true
  if (loginCommand) descriptor.loginCommand = loginCommand
  if (docsUrl) descriptor.docsUrl = docsUrl
  if (value.supportsProfiles === true) descriptor.supportsProfiles = true

  return descriptor
}

function parseUsageSnapshot(value: unknown): ExternalAgentUsageSnapshot | undefined {
  if (!isJsonRecord(value)) return undefined
  const checkedAt = asNumber(value.checkedAt)
  if (checkedAt === undefined) return undefined
  const windows: ExternalAgentUsageWindow[] = Array.isArray(value.windows)
    ? value.windows.flatMap((entry) => {
        if (!isJsonRecord(entry)) return []
        const id = asString(entry.id)
        const label = asString(entry.label)
        const usedPercent = asNumber(entry.usedPercent)
        if (!id || !label || usedPercent === undefined) return []
        const win: ExternalAgentUsageWindow = {
          id,
          label,
          usedPercent: Math.max(0, Math.min(100, usedPercent)),
        }
        const resetsAt = asNumber(entry.resetsAt)
        const windowDurationMins = asNumber(entry.windowDurationMins)
        if (resetsAt !== undefined) win.resetsAt = resetsAt
        if (windowDurationMins !== undefined) win.windowDurationMins = windowDurationMins
        return [win]
      })
    : []
  const snapshot: ExternalAgentUsageSnapshot = {
    available: value.available === true,
    checkedAt,
    windows,
  }
  const planType = asString(value.planType)
  const message = asString(value.message)
  if (planType) snapshot.planType = planType
  if (message) snapshot.message = message
  return snapshot
}

export function parseExternalAgentStatus(value: unknown): ExternalAgentStatus | undefined {
  if (!isJsonRecord(value)) return undefined
  const descriptor = parseDescriptor(value.descriptor)
  const availability = asString(value.availability) as ExternalAgentAvailability | undefined
  if (!descriptor || !availability || !AVAILABILITIES.has(availability)) return undefined

  const status: ExternalAgentStatus = {
    descriptor,
    availability,
    installed: value.installed === true,
    signedIn: value.signedIn === true,
    profileCount: typeof value.profileCount === "number" && Number.isFinite(value.profileCount) ? value.profileCount : 0,
    canInstall: value.canInstall === true,
    canManageProfiles: value.canManageProfiles === true,
    canRefreshUsage: value.canRefreshUsage === true,
  }

  if (value.canUninstall === true) status.canUninstall = true
  if (value.managedInstall === true) status.managedInstall = true
  const binaryPath = asString(value.binaryPath)
  const installedVersion = asString(value.installedVersion)
  const activeProfileId = asString(value.activeProfileId)
  const message = asString(value.message)
  const install = parseInstallState(value.install)
  const authFlow = parseAuthFlowState(value.authFlow)
  const usage = parseUsageSnapshot(value.usage)
  if (binaryPath) status.binaryPath = binaryPath
  if (installedVersion) status.installedVersion = installedVersion
  if (activeProfileId) status.activeProfileId = activeProfileId
  if (message) status.message = message
  if (install) status.install = install
  if (authFlow) status.authFlow = authFlow
  if (usage) status.usage = usage
  if (Array.isArray(value.profiles)) {
    const profiles = value.profiles.flatMap((entry) => {
      const parsed = parseProfile(entry)
      return parsed ? [parsed] : []
    })
    if (profiles.length > 0) status.profiles = profiles
  }

  return status
}

export function parseExternalAgentsEnvelope(value: unknown): ExternalAgentStatus[] | undefined {
  if (!isJsonRecord(value) || !Array.isArray(value.data)) return undefined
  return value.data.flatMap((entry) => {
    const parsed = parseExternalAgentStatus(entry)
    return parsed ? [parsed] : []
  })
}

export function useExternalAgents() {
  const sdk = useServerSDK()
  const request = useApiFetch()

  return useQuery<ExternalAgentsSnapshot>(() => ({
    queryKey: [sdk.scope, "external-agents"],
    queryFn: async ({ signal }): Promise<ExternalAgentsSnapshot> => {
      const response = await request("/api/agents", { signal })
      if (response.status === 404 || response.status === 503) {
        return { available: false, reason: await extractServerError(response) }
      }
      if (!response.ok) throw new Error(await extractServerError(response))
      const parsed = parseExternalAgentsEnvelope(await response.json())
      if (!parsed) throw new Error("Malformed response from /api/agents")
      return { available: true, agents: parsed }
    },
    refetchInterval: (query) => {
      const data = query.state.data
      if (!data?.available) return false
      const busy = data.agents.some(
        (agent) => isExternalInstallBusy(agent.install?.phase) || isExternalAuthBusy(agent.authFlow?.status),
      )
      return busy ? 1_200 : false
    },
    staleTime: 30_000,
    retry: false,
  }))
}

export function useExternalAgentActions() {
  const sdk = useServerSDK()
  const request = useApiFetch()
  const queryClient = useQueryClient()

  const invalidate = () => queryClient.invalidateQueries({ queryKey: [sdk.scope, "external-agents"] })

  const callJson = async <T = unknown>(path: string, init: RequestInit): Promise<T | undefined> => {
    const headers = init.body ? { "content-type": "application/json", ...init.headers } : init.headers
    const response = await request(path, { ...init, headers })
    if (!response.ok) throw new Error(await extractServerError(response))
    await invalidate()
    if (response.status === 204) return undefined
    return (await response.json()) as T
  }

  return {
    startInstall: (id: string) => callJson(`/api/agents/${encodeURIComponent(id)}/install`, { method: "POST" }),
    cancelInstall: (id: string) =>
      callJson(`/api/agents/${encodeURIComponent(id)}/install/cancel`, { method: "POST" }),
    uninstall: (id: string) => callJson(`/api/agents/${encodeURIComponent(id)}/uninstall`, { method: "POST" }),
    startAuth: (id: string, body: { profileId?: string; deviceCode?: boolean } = {}) =>
      callJson(`/api/agents/${encodeURIComponent(id)}/auth/start`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    sendAuthInput: (id: string, data: string) =>
      callJson(`/api/agents/${encodeURIComponent(id)}/auth/input`, {
        method: "POST",
        body: JSON.stringify({ data }),
      }),
    refreshUsage: (id: string) =>
      callJson(`/api/agents/${encodeURIComponent(id)}/usage/refresh`, { method: "POST" }),
    cancelAuth: (id: string) => callJson(`/api/agents/${encodeURIComponent(id)}/auth/cancel`, { method: "POST" }),
    logout: (id: string, profileId?: string) =>
      callJson(`/api/agents/${encodeURIComponent(id)}/auth/logout`, {
        method: "POST",
        body: JSON.stringify(profileId ? { profileId } : {}),
      }),
    addProfile: (id: string, label: string) =>
      callJson(`/api/agents/${encodeURIComponent(id)}/profiles`, {
        method: "POST",
        body: JSON.stringify({ label }),
      }),
    selectProfile: (id: string, profileId: string) =>
      callJson(`/api/agents/${encodeURIComponent(id)}/profiles/${encodeURIComponent(profileId)}/select`, {
        method: "POST",
      }),
    removeProfile: (id: string, profileId: string) =>
      callJson(`/api/agents/${encodeURIComponent(id)}/profiles/${encodeURIComponent(profileId)}`, {
        method: "DELETE",
      }),
  }
}
