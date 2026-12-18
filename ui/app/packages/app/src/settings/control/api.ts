import { createSignal } from "solid-js"
import { useQuery, useQueryClient } from "@tanstack/solid-query"
import { authTokenFromCredentials } from "@/runtime/server/api"
import { useServerSDK } from "@/runtime/server/client"

export type JsonValue = unknown

export interface ConfigSectionSchema {
  id: string
  label: string
  description: string
  order: number
}

export type FieldKind =
  | "bool"
  | "integer"
  | "number"
  | "string"
  | "enum"
  | "model"
  | "string_array"
  | "rules"
  | "json"

export interface ConfigFieldSchema {
  path: string
  section: string
  label: string
  description: string
  kind: FieldKind
  default: unknown
  min?: number
  max?: number
  options?: string[]
  nullable?: boolean
  hotReload: boolean
  restartRequired: boolean
}

export interface ConfigSchema {
  version: number
  schemaUrl: string
  reloadMode: string
  sections: ConfigSectionSchema[]
  fields: ConfigFieldSchema[]
}

export interface ConfigDiagnostic {
  source?: string
  kind: string
  path: string
  message: string
}

export interface LegacyStatus {
  available: boolean
  path?: string
  files: string[]
}

export interface ConfigStatePayload {
  revision: number
  schemaVersion: number
  schemaUrl: string
  reloadMode: string
  restartRequired: boolean
  lastReloadAt: number
  lastReloadSource: string
  globalDir: string
  globalPath: string
  effective: Record<string, unknown>
  rawMerged: Record<string, unknown>
  sources: Record<string, string>
  diagnostics: ConfigDiagnostic[]
  legacy: LegacyStatus
  permissionsDefault: "allow" | "ask" | "deny"
  shellSearchPolicy: "allow" | "deny_readonly" | "deny_all"
  changedKeys?: string[]
}

export interface ConfigHistoryEntry {
  id: string
  revision: number
  createdAt: number
  sizeBytes: number
  reason: string
}

export interface PermissionRuleItem {
  action: string
  resource: string
  effect: "allow" | "ask" | "deny"
}

export interface MigrationReport {
  sourceDir: string
  targetDir: string
  copiedFiles: string[]
  migratedConfig?: string
  skippedFiles: string[]
  warnings: string[]
}

export function getPath(root: Record<string, unknown> | undefined, path: string): unknown {
  if (!root) return undefined
  let current: unknown = root
  for (const part of path.split(".")) {
    if (!current || typeof current !== "object" || Array.isArray(current)) return undefined
    current = (current as Record<string, unknown>)[part]
  }
  return current
}

export function setPathPatch(path: string, value: unknown): Record<string, unknown> {
  const parts = path.split(".").filter(Boolean)
  if (parts.length === 0) return {}
  let current: Record<string, unknown> = { [parts[parts.length - 1]]: value }
  for (let i = parts.length - 2; i >= 0; i -= 1) {
    current = { [parts[i]]: current }
  }
  return current
}

async function parseError(response: Response): Promise<string> {
  try {
    const body = (await response.json()) as Record<string, unknown>
    if (Array.isArray(body.issues) && body.issues.length > 0) {
      const msgs = body.issues
        .map((item) => {
          const rec = item as Record<string, unknown>
          return `${String(rec.path ?? "")}: ${String(rec.message ?? "")}`
        })
        .join("; ")
      if (msgs) return msgs
    }
    if (typeof body.message === "string" && body.message) return body.message
  } catch {
    // ignore
  }
  return `${response.status} ${response.statusText}`.trim()
}

export function useConfigApi() {
  const sdk = useServerSDK()
  const request = async (path: string, init?: RequestInit) => {
    const base = sdk.http.url.endsWith("/") ? sdk.http.url : `${sdk.http.url}/`
    const headers = new Headers(init?.headers)
    if (sdk.http.password) {
      headers.set("Authorization", `Basic ${authTokenFromCredentials({ password: sdk.http.password })}`)
    }
    if (init?.body !== undefined && !headers.has("Content-Type")) {
      headers.set("Content-Type", "application/json")
    }
    return fetch(new URL(path.replace(/^\//, ""), base), { ...init, headers })
  }
  return { scope: sdk.scope, request }
}

export function useLiveConfig() {
  const api = useConfigApi()
  const client = useQueryClient()
  const [saving, setSaving] = createSignal(false)
  const [error, setError] = createSignal<string>()
  const [toast, setToast] = createSignal<string>()

  const flash = (msg: string) => {
    setToast(msg)
    window.setTimeout(() => {
      if (toast() === msg) setToast(undefined)
    }, 2800)
  }

  const stateQuery = useQuery(() => ({
    queryKey: [api.scope, "escape-config-state"],
    queryFn: async (): Promise<ConfigStatePayload> => {
      const res = await api.request("/api/config/state")
      if (!res.ok) throw new Error(await parseError(res))
      return (await res.json()) as ConfigStatePayload
    },
    staleTime: 2_000,
    refetchInterval: 10_000,
  }))

  const schemaQuery = useQuery(() => ({
    queryKey: [api.scope, "escape-config-schema"],
    queryFn: async (): Promise<ConfigSchema> => {
      const res = await api.request("/api/config/schema")
      if (!res.ok) throw new Error(await parseError(res))
      return (await res.json()) as ConfigSchema
    },
    staleTime: 60_000,
  }))

  const refresh = () => {
    void client.invalidateQueries({ queryKey: [api.scope, "escape-config-state"] })
    void client.invalidateQueries({ queryKey: [api.scope, "settings-agentic-config"] })
  }

  const patch = async (body: Record<string, unknown>, label?: string): Promise<boolean> => {
    setSaving(true)
    setError(undefined)
    try {
      const res = await api.request("/api/config", {
        method: "PATCH",
        body: JSON.stringify(body),
      })
      if (!res.ok) {
        setError(await parseError(res))
        return false
      }
      const next = (await res.json()) as ConfigStatePayload
      client.setQueryData([api.scope, "escape-config-state"], next)
      void client.invalidateQueries({ queryKey: [api.scope, "settings-agentic-config"] })
      flash(label ? `Applied ${label} live · rev #${next.revision}` : `Applied live · rev #${next.revision}`)
      return true
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
      return false
    } finally {
      setSaving(false)
    }
  }

  const resetPaths = async (paths: string[], section?: string): Promise<boolean> => {
    setSaving(true)
    setError(undefined)
    try {
      const res = await api.request("/api/config/reset", {
        method: "POST",
        body: JSON.stringify(section ? { paths, section } : { paths }),
      })
      if (!res.ok) {
        setError(await parseError(res))
        return false
      }
      const next = (await res.json()) as ConfigStatePayload
      client.setQueryData([api.scope, "escape-config-state"], next)
      void client.invalidateQueries({ queryKey: [api.scope, "settings-agentic-config"] })
      flash(`Reset to defaults · rev #${next.revision}`)
      return true
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
      return false
    } finally {
      setSaving(false)
    }
  }

  const reload = async (): Promise<boolean> => {
    setSaving(true)
    setError(undefined)
    try {
      const res = await api.request("/api/config/reload", { method: "POST" })
      if (!res.ok) {
        setError(await parseError(res))
        return false
      }
      const next = (await res.json()) as ConfigStatePayload
      client.setQueryData([api.scope, "escape-config-state"], next)
      void client.invalidateQueries({ queryKey: [api.scope, "settings-agentic-config"] })
      flash(`Reloaded from disk · rev #${next.revision}`)
      return true
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
      return false
    } finally {
      setSaving(false)
    }
  }

  const migrateLegacy = async (overwriteConfig = false): Promise<MigrationReport | undefined> => {
    setSaving(true)
    setError(undefined)
    try {
      const res = await api.request("/api/config/migrate-legacy", {
        method: "POST",
        body: JSON.stringify({ overwriteConfig }),
      })
      if (!res.ok) {
        setError(await parseError(res))
        return undefined
      }
      const report = (await res.json()) as MigrationReport
      refresh()
      flash(`Imported ${report.copiedFiles.length + (report.migratedConfig ? 1 : 0)} legacy item(s)`)
      return report
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
      return undefined
    } finally {
      setSaving(false)
    }
  }

  return {
    api,
    state: () => stateQuery.data,
    schema: () => schemaQuery.data,
    loading: () => stateQuery.isPending || schemaQuery.isPending,
    failed: () => stateQuery.isError || schemaQuery.isError,
    queryError: () =>
      (stateQuery.error instanceof Error ? stateQuery.error.message : undefined) ??
      (schemaQuery.error instanceof Error ? schemaQuery.error.message : undefined),
    saving,
    error,
    toast,
    clearError: () => setError(undefined),
    patch,
    resetPaths,
    reload,
    migrateLegacy,
    refresh,
  }
}
