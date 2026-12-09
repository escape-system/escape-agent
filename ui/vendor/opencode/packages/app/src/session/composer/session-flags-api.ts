import { createSignal, onCleanup, onMount, type Accessor } from "solid-js"
import { useQuery, useQueryClient } from "@tanstack/solid-query"
import { useServerSDK } from "@/runtime/server/client"
import { isConfigObject, serverMessage, useAgenticRequest } from "@/settings/agentic/config"

export interface ComplexFlagState {
  enabled: boolean
  level: number
  maxDepth?: number
}

export interface HeavyFlagState {
  enabled: boolean
  primary: boolean
}

export interface SessionFlagsState {
  complex: ComplexFlagState
  heavy: HeavyFlagState
}

export interface EffectiveFlagsState {
  maxDepth: number
  maxChildren: number
  restrictsRootTools: boolean
  heavySubagent: boolean
  heavyPrimary: boolean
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
}

export const DEFAULT_SESSION_FLAGS: SessionFlagsState = {
  complex: { enabled: false, level: 0 },
  heavy: { enabled: true, primary: false },
}

export function effectiveForFlags(flags: SessionFlagsState): EffectiveFlagsState {
  const level = flags.complex.enabled ? Math.max(1, Math.min(4, flags.complex.level || 2)) : 0
  const maxDepth =
    flags.complex.maxDepth !== undefined
      ? Math.max(1, Math.min(10, flags.complex.maxDepth))
      : level === 0
        ? 1
        : level + 1
  const maxChildren = level <= 1 ? 8 : level === 2 ? 12 : level === 3 ? 16 : 24
  return {
    maxDepth,
    maxChildren,
    restrictsRootTools: flags.complex.enabled && level >= 2 && !flags.heavy.primary,
    heavySubagent: flags.heavy.enabled,
    heavyPrimary: flags.heavy.primary,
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
    cur.heavy.primary !== DEFAULT_SESSION_FLAGS.heavy.primary
  )
}

export async function flushDraftFlagsToSession(
  request: (path: string, init?: RequestInit) => Promise<Response>,
  draftId: string,
  sessionID: string,
) {
  if (!hasCustomDraftFlags(draftId)) return
  const draft = getDraftFlags(draftId)
  await request(`/api/session/${encodeURIComponent(sessionID)}/flags`, {
    method: "PUT",
    body: JSON.stringify(draft),
  })
  clearDraftFlags(draftId)
}

export function parseFlagsEnvelope(raw: unknown): SessionFlagsEnvelope | undefined {
  if (!isConfigObject(raw) || !isConfigObject(raw.flags)) return undefined
  const complexRaw = isConfigObject(raw.flags.complex) ? raw.flags.complex : {}
  const heavyRaw = isConfigObject(raw.flags.heavy) ? raw.flags.heavy : {}
  const enabled = complexRaw.enabled === true
  const rawLevel = typeof complexRaw.level === "number" ? complexRaw.level : enabled ? 2 : 0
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
  }
  const effRaw = isConfigObject(raw.effective) ? raw.effective : undefined
  const computed = effectiveForFlags(flags)
  const effective: EffectiveFlagsState = effRaw
    ? {
        maxDepth: typeof effRaw.maxDepth === "number" ? effRaw.maxDepth : computed.maxDepth,
        maxChildren: typeof effRaw.maxChildren === "number" ? effRaw.maxChildren : computed.maxChildren,
        restrictsRootTools:
          typeof effRaw.restrictsRootTools === "boolean"
            ? effRaw.restrictsRootTools
            : computed.restrictsRootTools,
        heavySubagent:
          typeof effRaw.heavySubagent === "boolean" ? effRaw.heavySubagent : computed.heavySubagent,
        heavyPrimary:
          typeof effRaw.heavyPrimary === "boolean" ? effRaw.heavyPrimary : computed.heavyPrimary,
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

  const queryKey = () => [sdk.scope, "session-flags", sessionID() ?? "draft"] as const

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
      if (eventSid !== sid) return
      if (event.type === "session.flags.updated" || event.type === "session.metadata.updated") {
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
