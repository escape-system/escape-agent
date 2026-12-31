import { createSignal, onCleanup, onMount, type Accessor } from "solid-js"
import { useQuery, useQueryClient } from "@tanstack/solid-query"
import { useServerSDK } from "@/runtime/server/client"
import { isConfigObject, serverMessage, useAgenticRequest } from "@/settings/agentic/config"

export type RootToolsMode = "full" | "readonly" | "orchestrator"
export type FlagSource = "auto" | "manual"

export interface ComplexFlagState {
  enabled: boolean
  level: number
  maxDepth?: number
}

export interface HeavyFlagState {
  enabled: boolean
  primary: boolean
}

export interface ForemanFlagState {
  enabled?: boolean
}

export interface SessionFlagsState {
  complex: ComplexFlagState
  heavy: HeavyFlagState
  rootTools?: RootToolsMode
  foreman?: ForemanFlagState
}

export interface EffectiveFlagsState {
  maxDepth: number
  maxChildren: number
  rootTools: RootToolsMode
  rootToolsSource: FlagSource
  restrictsRootTools: boolean
  restrictsAllDirectTools: boolean
  foremanEnabled: boolean
  foremanSource: FlagSource
  heavySubagent: boolean
  heavyPrimary: boolean
  heavyPrimaryEffective: boolean
  organizerAllowed: boolean
}

export interface SessionFlagsEnvelope {
  flags: SessionFlagsState
  effective: EffectiveFlagsState
}

export interface SessionFlagsPatchInput {
  complex?: {
    enabled?: boolean
    level?: number
    maxDepth?: number | null
  }
  heavy?: {
    enabled?: boolean
    primary?: boolean
  }
  rootTools?: RootToolsMode | null
  foreman?: {
    enabled?: boolean | null
  }
}

export const DEFAULT_SESSION_FLAGS: SessionFlagsState = {
  complex: { enabled: false, level: 0 },
  heavy: { enabled: true, primary: false },
}

export function defaultRootToolsForComplex(complex: ComplexFlagState): RootToolsMode {
  if (!complex.enabled) return "full"
  const level = Math.max(1, Math.min(4, complex.level || 2))
  if (level <= 1) return "full"
  if (level < 4) return "readonly"
  return "orchestrator"
}

function isRootToolsMode(value: unknown): value is RootToolsMode {
  return value === "full" || value === "readonly" || value === "orchestrator"
}

export function effectiveForFlags(flags: SessionFlagsState): EffectiveFlagsState {
  const level = flags.complex.enabled ? Math.max(1, Math.min(4, flags.complex.level || 2)) : 0
  const maxDepth =
    flags.complex.maxDepth !== undefined
      ? Math.max(1, Math.min(10, flags.complex.maxDepth))
      : level === 0
        ? 1
        : level + 1
  const maxChildren = level === 0 ? 8 : level === 1 ? 32 : level === 2 ? 64 : level === 3 ? 96 : 128
  const rootTools = flags.rootTools ?? defaultRootToolsForComplex(flags.complex)
  const rootToolsSource: FlagSource = flags.rootTools !== undefined ? "manual" : "auto"
  const foremanOverride = flags.foreman?.enabled
  const foremanEnabled = foremanOverride !== undefined ? foremanOverride : flags.complex.enabled
  const foremanSource: FlagSource = foremanOverride !== undefined ? "manual" : "auto"
  return {
    maxDepth,
    maxChildren,
    rootTools,
    rootToolsSource,
    restrictsRootTools: rootTools !== "full",
    restrictsAllDirectTools: rootTools === "orchestrator",
    foremanEnabled,
    foremanSource,
    heavySubagent: flags.heavy.enabled,
    heavyPrimary: flags.heavy.primary,
    heavyPrimaryEffective: flags.heavy.primary && rootTools !== "orchestrator",
    organizerAllowed: flags.complex.enabled && level >= 4,
  }
}

const [draftStore, setDraftStore] = createSignal<Record<string, SessionFlagsState>>({})

export function getDraftFlags(draftId = "default"): SessionFlagsState {
  return draftStore()[draftId] ?? DEFAULT_SESSION_FLAGS
}

export function patchDraftFlags(draftId: string, patch: SessionFlagsPatchInput): SessionFlagsState {
  const prev = getDraftFlags(draftId)
  const complexEnabled = patch.complex?.enabled ?? prev.complex.enabled
  const nextLevel = complexEnabled
    ? Math.max(1, Math.min(4, patch.complex?.level ?? (prev.complex.level || 2)))
    : 0
  const maxDepth =
    patch.complex?.maxDepth === null
      ? undefined
      : patch.complex?.maxDepth !== undefined
        ? patch.complex.maxDepth
        : prev.complex.maxDepth
  const rootTools =
    patch.rootTools === null
      ? undefined
      : patch.rootTools !== undefined
        ? patch.rootTools
        : prev.rootTools
  const foremanEnabled =
    patch.foreman?.enabled === null
      ? undefined
      : patch.foreman?.enabled !== undefined
        ? patch.foreman.enabled
        : prev.foreman?.enabled
  const next: SessionFlagsState = {
    complex: {
      enabled: complexEnabled,
      level: nextLevel,
      ...(maxDepth !== undefined ? { maxDepth } : {}),
    },
    heavy: {
      enabled: patch.heavy?.enabled ?? prev.heavy.enabled,
      primary: patch.heavy?.primary ?? prev.heavy.primary,
    },
    ...(rootTools !== undefined ? { rootTools } : {}),
    ...(foremanEnabled !== undefined ? { foreman: { enabled: foremanEnabled } } : {}),
  }
  setDraftStore((current) => ({ ...current, [draftId]: next }))
  return next
}

export function clearDraftFlags(draftId = "default") {
  setDraftStore((current) => {
    const next = { ...current }
    delete next[draftId]
    return next
  })
}

export function hasCustomDraftFlags(draftId = "default"): boolean {
  const cur = getDraftFlags(draftId)
  return (
    cur.complex.enabled !== DEFAULT_SESSION_FLAGS.complex.enabled ||
    cur.complex.level !== DEFAULT_SESSION_FLAGS.complex.level ||
    cur.heavy.enabled !== DEFAULT_SESSION_FLAGS.heavy.enabled ||
    cur.heavy.primary !== DEFAULT_SESSION_FLAGS.heavy.primary ||
    cur.rootTools !== undefined ||
    cur.foreman?.enabled !== undefined
  )
}

export async function flushDraftFlagsToSession(
  request: (path: string, init?: RequestInit) => Promise<Response>,
  draftId: string,
  sessionID: string,
) {
  if (!hasCustomDraftFlags(draftId)) return
  const draft = getDraftFlags(draftId)
  const res = await request(`/api/session/${encodeURIComponent(sessionID)}/flags`, {
    method: "PUT",
    body: JSON.stringify(draft),
  })
  if (!res.ok) throw new Error(await serverMessage(res))
  clearDraftFlags(draftId)
}

export function parseFlagsEnvelope(raw: unknown): SessionFlagsEnvelope | undefined {
  if (!isConfigObject(raw) || !isConfigObject(raw.flags)) return undefined
  const complexRaw = isConfigObject(raw.flags.complex) ? raw.flags.complex : {}
  const heavyRaw = isConfigObject(raw.flags.heavy) ? raw.flags.heavy : {}
  const foremanRaw = isConfigObject(raw.flags.foreman) ? raw.flags.foreman : {}
  const enabled = complexRaw.enabled === true
  const rawLevel = typeof complexRaw.level === "number" ? complexRaw.level : enabled ? 2 : 0
  const rootTools = isRootToolsMode(raw.flags.rootTools) ? raw.flags.rootTools : undefined
  const foremanEnabled = typeof foremanRaw.enabled === "boolean" ? foremanRaw.enabled : undefined
  const flags: SessionFlagsState = {
    complex: {
      enabled,
      level: enabled ? Math.max(1, Math.min(4, Math.round(rawLevel))) : 0,
      ...(typeof complexRaw.maxDepth === "number" ? { maxDepth: complexRaw.maxDepth } : {}),
    },
    heavy: {
      enabled: heavyRaw.enabled !== false,
      primary: heavyRaw.primary === true,
    },
    ...(rootTools !== undefined ? { rootTools } : {}),
    ...(foremanEnabled !== undefined ? { foreman: { enabled: foremanEnabled } } : {}),
  }
  const effRaw = isConfigObject(raw.effective) ? raw.effective : undefined
  const computed = effectiveForFlags(flags)
  const effective: EffectiveFlagsState = effRaw
    ? {
        maxDepth: typeof effRaw.maxDepth === "number" ? effRaw.maxDepth : computed.maxDepth,
        maxChildren: typeof effRaw.maxChildren === "number" ? effRaw.maxChildren : computed.maxChildren,
        rootTools: isRootToolsMode(effRaw.rootTools) ? effRaw.rootTools : computed.rootTools,
        rootToolsSource:
          effRaw.rootToolsSource === "manual" || effRaw.rootToolsSource === "auto"
            ? effRaw.rootToolsSource
            : computed.rootToolsSource,
        restrictsRootTools:
          typeof effRaw.restrictsRootTools === "boolean"
            ? effRaw.restrictsRootTools
            : computed.restrictsRootTools,
        restrictsAllDirectTools:
          typeof effRaw.restrictsAllDirectTools === "boolean"
            ? effRaw.restrictsAllDirectTools
            : computed.restrictsAllDirectTools,
        foremanEnabled:
          typeof effRaw.foremanEnabled === "boolean"
            ? effRaw.foremanEnabled
            : computed.foremanEnabled,
        foremanSource:
          effRaw.foremanSource === "manual" || effRaw.foremanSource === "auto"
            ? effRaw.foremanSource
            : computed.foremanSource,
        heavySubagent:
          typeof effRaw.heavySubagent === "boolean" ? effRaw.heavySubagent : computed.heavySubagent,
        heavyPrimary:
          typeof effRaw.heavyPrimary === "boolean" ? effRaw.heavyPrimary : computed.heavyPrimary,
        heavyPrimaryEffective:
          typeof effRaw.heavyPrimaryEffective === "boolean"
            ? effRaw.heavyPrimaryEffective
            : computed.heavyPrimaryEffective,
        organizerAllowed:
          typeof effRaw.organizerAllowed === "boolean"
            ? effRaw.organizerAllowed
            : computed.organizerAllowed,
      }
    : computed
  return { flags, effective }
}

export function useSessionFlags(
  sessionID: Accessor<string | undefined>,
  draftId = "default",
) {
  const sdk = useServerSDK()
  const request = useAgenticRequest()
  const client = useQueryClient()

  const queryKey = () => [sdk.scope, "session-flags", sessionID() ?? `draft:${draftId}`] as const

  const query = useQuery<SessionFlagsEnvelope>(() => ({
    queryKey: queryKey(),
    enabled: () => Boolean(sessionID()),
    queryFn: async () => {
      const sid = sessionID()
      if (!sid) {
        const draft = getDraftFlags(draftId)
        return { flags: draft, effective: effectiveForFlags(draft) }
      }
      const res = await request(`/api/session/${encodeURIComponent(sid)}/flags`)
      if (!res.ok) throw new Error(await serverMessage(res))
      const json = (await res.json()) as { data?: unknown }
      return (
        parseFlagsEnvelope(json.data) ?? {
          flags: DEFAULT_SESSION_FLAGS,
          effective: effectiveForFlags(DEFAULT_SESSION_FLAGS),
        }
      )
    },
    staleTime: 15_000,
    retry: false,
  }))

  onMount(() => {
    const stop = sdk.event.listen((raw) => {
      const sid = sessionID()
      if (!sid) return
      const event = raw as { type: string; data: unknown }
      const data = isConfigObject(event.data) ? event.data : {}
      const eventSid = typeof data.sessionID === "string" ? data.sessionID : undefined
      // Invalidate on any `session.flags.updated` (root flag updates propagate to
      // peer coordinators and child sessions) as well as matching metadata events.
      if (event.type === "session.flags.updated") {
        void client.invalidateQueries({ queryKey: [sdk.scope, "session-flags", sid] })
        return
      }
      if (event.type === "session.metadata.updated" && (!eventSid || eventSid === sid)) {
        void client.invalidateQueries({ queryKey: [sdk.scope, "session-flags", sid] })
      }
    })
    onCleanup(stop)
  })

  const currentFlags = (): SessionFlagsState => {
    if (!sessionID()) return getDraftFlags(draftId)
    return query.data?.flags ?? DEFAULT_SESSION_FLAGS
  }

  const effective = (): EffectiveFlagsState => {
    if (!sessionID()) return effectiveForFlags(getDraftFlags(draftId))
    return query.data?.effective ?? effectiveForFlags(currentFlags())
  }

  const update = async (patch: SessionFlagsPatchInput) => {
    const sid = sessionID()
    if (!sid) {
      patchDraftFlags(draftId, patch)
      return
    }
    const res = await request(`/api/session/${encodeURIComponent(sid)}/flags`, {
      method: "PUT",
      body: JSON.stringify(patch),
    })
    if (!res.ok) throw new Error(await serverMessage(res))
    const json = (await res.json()) as { data?: unknown }
    const parsed = parseFlagsEnvelope(json.data)
    if (parsed) {
      client.setQueryData([sdk.scope, "session-flags", sid], parsed)
    } else {
      await client.invalidateQueries({ queryKey: [sdk.scope, "session-flags", sid] })
    }
  }

  return {
    flags: currentFlags,
    effective,
    update,
    loading: () => query.isLoading,
  }
}
