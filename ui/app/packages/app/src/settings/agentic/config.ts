import { createMemo, createSignal } from "solid-js"
import { useQuery, useQueryClient } from "@tanstack/solid-query"
import { extractServerError, isJsonRecord, useApiFetch } from "@/runtime/server/api-fetch"
import { useServerSDK } from "@/runtime/server/client"

export type ConfigObject = Record<string, unknown>

export type AgenticSection = "goal" | "observer" | "subagents" | "lanes"

export const isConfigObject = isJsonRecord

/** Deep-merges config objects; later values win, arrays and scalars replace. */
export function mergeConfig(base: ConfigObject, next: ConfigObject): ConfigObject {
  const result: ConfigObject = { ...base }

  for (const [key, value] of Object.entries(next)) {
    const existing = result[key]
    result[key] = isConfigObject(existing) && isConfigObject(value) ? mergeConfig(existing, value) : value
  }

  return result
}

/** The documented precedence: each later document overrides the previous one. Display only. */
export function mergeDocuments(entries: readonly unknown[]): ConfigObject {
  return entries.reduce<ConfigObject>((merged, entry) => {
    if (!isConfigObject(entry) || entry.type !== "document" || !isConfigObject(entry.info)) return merged

    return mergeConfig(merged, entry.info)
  }, {})
}

/** The server's error body is `{ _tag, message }`; fall back to the status line. */
export const serverMessage = extractServerError

/** Raw `/api/*` access for the experimental routes the typed SDK does not model yet. */
export function useAgenticRequest() {
  return useApiFetch()
}

export interface AgenticConfig {
  loading(): boolean
  failed(): boolean
  error(): string | undefined
  saving(): boolean
  restart(): boolean
  display(): ConfigObject
  section(key: AgenticSection): ConfigObject
  save(key: AgenticSection, changes: ConfigObject): Promise<boolean>
  clearError(): void
  reload(): void
}

/**
 * The additive config sections (`goal`, `observer`, `subagents`, `lanes`)
 * read from the config documents and written one section at a time.
 *
 * The server replaces a whole top-level key, so a save merges the section's
 * current value first and atomically hot-reloads via `PATCH /api/config`.
 */
export function createAgenticConfig(): AgenticConfig {
  const sdk = useServerSDK()
  const client = useQueryClient()
  const request = useAgenticRequest()

  const query = useQuery(() => ({
    queryKey: [sdk.scope, "settings-agentic-config"],
    queryFn: () => sdk.api.config.get(),
    staleTime: 30_000,
  }))

  const [restart, setRestart] = createSignal(false)
  const [error, setError] = createSignal<string>()
  const [saving, setSaving] = createSignal(false)

  const display = createMemo(() => mergeDocuments(query.data ?? []))

  const section = (key: AgenticSection): ConfigObject => {
    const document = display()[key]

    return isConfigObject(document) ? document : {}
  }

  const save = async (key: AgenticSection, changes: ConfigObject) => {
    setSaving(true)
    setError(undefined)

    try {
      const merged = mergeConfig(section(key), changes)
      const response = await request("/api/config", {
        method: "PATCH",
        body: JSON.stringify({ [key]: merged }),
      })

      if (!response.ok) {
        setError(await serverMessage(response))

        return false
      }

      await response.arrayBuffer()
      setRestart(false)
      void client.invalidateQueries({ queryKey: [sdk.scope, "settings-agentic-config"] })
      void client.invalidateQueries({ queryKey: [sdk.scope, "escape-config-state"] })

      return true
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))

      return false
    } finally {
      setSaving(false)
    }
  }

  return {
    loading: () => query.isPending,
    failed: () => query.isError,
    error,
    saving,
    restart,
    display,
    section,
    save,
    clearError: () => setError(undefined),
    reload: () => void query.refetch(),
  }
}
