import { useQuery } from "@tanstack/solid-query"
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
  loginCommand?: string
  docsUrl?: string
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
  canManageProfiles: boolean
  canRefreshUsage: boolean
  message?: string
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

const asString = (value: unknown): string | undefined => (typeof value === "string" && value ? value : undefined)
const asStrings = (value: unknown): string[] =>
  Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : []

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
  const loginCommand = asString(value.loginCommand)
  const docsUrl = asString(value.docsUrl)
  if (registryId) descriptor.registryId = registryId
  if (minVersion) descriptor.minVersion = minVersion
  if (recommendedVersion) descriptor.recommendedVersion = recommendedVersion
  if (installHint) descriptor.installHint = installHint
  if (loginCommand) descriptor.loginCommand = loginCommand
  if (docsUrl) descriptor.docsUrl = docsUrl

  return descriptor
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

  const binaryPath = asString(value.binaryPath)
  const installedVersion = asString(value.installedVersion)
  const activeProfileId = asString(value.activeProfileId)
  const message = asString(value.message)
  if (binaryPath) status.binaryPath = binaryPath
  if (installedVersion) status.installedVersion = installedVersion
  if (activeProfileId) status.activeProfileId = activeProfileId
  if (message) status.message = message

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
    staleTime: 30_000,
    retry: false,
  }))
}
