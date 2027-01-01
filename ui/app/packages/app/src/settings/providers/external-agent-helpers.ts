import type { ServerSDK } from "@/runtime/server/client"
import type {
  ExternalAgentAvailability,
  ExternalAgentInstallPhase,
  ExternalAgentStatus,
} from "./external-agents-api"

/** Mirrors `escape_types::EXTERNAL_AGENT_MAX_AUTH_INPUT_BYTES`. */
export const EXTERNAL_AGENT_MAX_AUTH_INPUT_BYTES = 4096

/** Mirrors `escape_types::external_agent_events`. */
export const EXTERNAL_AGENT_EVENTS = {
  INSTALL_UPDATED: "external_agent.install_updated",
  AUTH_UPDATED: "external_agent.auth_updated",
  PROFILES_UPDATED: "external_agent.profiles_updated",
  USAGE_UPDATED: "external_agent.usage_updated",
} as const

const EXTERNAL_AGENT_EVENT_SET = new Set<string>(Object.values(EXTERNAL_AGENT_EVENTS))

const KNOWN_PROVIDER_ICONS = new Set(["anthropic", "openai", "google", "github-copilot"])
export type KnownVendorIconId = "anthropic" | "openai" | "google" | "github-copilot"

export function resolveVendorIconId(iconId?: string): KnownVendorIconId | undefined {
  if (!iconId || !KNOWN_PROVIDER_ICONS.has(iconId)) return undefined
  return iconId as KnownVendorIconId
}

export function vendorInitials(displayName: string): string {
  const parts = displayName.trim().split(/\s+/).filter(Boolean)
  return parts
    .slice(0, 2)
    .map((p) => p[0]?.toUpperCase() ?? "")
    .join("")
}

export function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`
  return `${bytes} B`
}

export function formatVersionBadge(raw?: string): string | undefined {
  if (!raw) return undefined
  const trimmed = raw.trim()
  if (!trimmed) return undefined
  const semver = trimmed.match(/\b(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?)\b/)
  if (semver?.[1]) return `v${semver[1]}`
  return trimmed.startsWith("v") ? trimmed : `v${trimmed}`
}

export function downloadPercent(status: ExternalAgentStatus): number | undefined {
  const ins = status.install
  if (!ins || typeof ins.bytesDownloaded !== "number" || typeof ins.bytesTotal !== "number" || ins.bytesTotal <= 0) {
    return undefined
  }
  return Math.min(100, Math.round((ins.bytesDownloaded / ins.bytesTotal) * 100))
}

export function availabilityVariant(availability: ExternalAgentAvailability): "accent" | "subtle" | "neutral" {
  switch (availability) {
    case "ready":
      return "accent"
    case "auth-required":
    case "too-old":
      return "neutral"
    default:
      return "subtle"
  }
}

export function availabilityLabelKey(availability: ExternalAgentAvailability) {
  switch (availability) {
    case "ready":
      return "settings.externalAgents.status.ready" as const
    case "auth-required":
      return "settings.externalAgents.status.authRequired" as const
    case "not-installed":
      return "settings.externalAgents.status.notInstalled" as const
    case "too-old":
      return "settings.externalAgents.status.tooOld" as const
    case "unavailable":
      return "settings.externalAgents.status.unavailable" as const
    case "error":
      return "settings.externalAgents.status.error" as const
  }
}

export function installPhaseLabelKey(phase: ExternalAgentInstallPhase) {
  return `settings.externalAgents.installPhase.${phase}` as const
}

/**
 * Subscribes to real-time `external_agent.*` SSE events on `sdk` with bounded
 * microtask coalescing so bursts of PTY/npm updates trigger at most one refetch.
 */
export function attachExternalAgentEventStream(
  sdk: ServerSDK,
  onChange: () => void,
): () => void {
  let scheduled = false
  return sdk.event.listen((raw) => {
    const event = raw as { type?: unknown }
    if (typeof event.type !== "string" || !EXTERNAL_AGENT_EVENT_SET.has(event.type)) return
    if (scheduled) return
    scheduled = true
    queueMicrotask(() => {
      scheduled = false
      onChange()
    })
  })
}
