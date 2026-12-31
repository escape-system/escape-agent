import { For, Show, createSignal, onMount, type Component } from "solid-js"
import { useQueryClient } from "@tanstack/solid-query"
import { useLanguage } from "@/runtime/i18n/language"
import { extractServerError } from "@/runtime/server/api-fetch"
import { useConfigApi, type ConfigHistoryEntry, type ConfigStatePayload } from "./api"
import "./control.css"

export const SettingsRawConfig: Component = () => {
  const api = useConfigApi()
  const client = useQueryClient()
  const language = useLanguage()
  const [path, setPath] = createSignal("")
  const [revision, setRevision] = createSignal(0)
  const [content, setContent] = createSignal("{\n}\n")
  const [history, setHistory] = createSignal<ConfigHistoryEntry[]>([])
  const [status, setStatus] = createSignal<string>()
  const [error, setError] = createSignal<string>()
  const [busy, setBusy] = createSignal(false)

  const invalidateConfig = () => {
    void client.invalidateQueries({ queryKey: [api.scope, "escape-config-state"] })
    void client.invalidateQueries({ queryKey: [api.scope, "settings-agentic-config"] })
  }

  const loadAll = async () => {
    setError(undefined)
    try {
      const [rawRes, histRes] = await Promise.all([
        api.request("/api/config/raw"),
        api.request("/api/config/history"),
      ])
      const errors: string[] = []
      if (rawRes.ok) {
        const raw = (await rawRes.json()) as { path: string; revision: number; content: string }
        setPath(raw.path)
        setRevision(raw.revision)
        setContent(raw.content)
      } else {
        errors.push(await extractServerError(rawRes))
      }
      if (histRes.ok) {
        const hist = (await histRes.json()) as { items: ConfigHistoryEntry[] }
        setHistory(hist.items ?? [])
      } else {
        errors.push(await extractServerError(histRes))
      }
      if (errors.length > 0) setError(errors.join(" · "))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    }
  }

  onMount(() => void loadAll())

  const saveRaw = async () => {
    if (busy()) return
    setBusy(true)
    setError(undefined)
    setStatus(undefined)
    try {
      const res = await api.request("/api/config/raw", {
        method: "PUT",
        body: JSON.stringify({ content: content() }),
      })
      if (!res.ok) {
        setError(await extractServerError(res))
        return
      }
      const next = (await res.json()) as ConfigStatePayload
      setRevision(next.revision)
      setStatus(language.t("settings.raw.saved", { revision: String(next.revision) }))
      invalidateConfig()
      await loadAll()
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  const rollback = async (id: string) => {
    if (busy()) return
    setBusy(true)
    setError(undefined)
    setStatus(undefined)
    try {
      const res = await api.request("/api/config/rollback", {
        method: "POST",
        body: JSON.stringify({ id }),
      })
      if (!res.ok) {
        setError(
          language.t("settings.raw.rollbackFailed", {
            error: await extractServerError(res),
          }),
        )
        return
      }
      const next = (await res.json()) as ConfigStatePayload
      setStatus(language.t("settings.raw.rolledBack", { revision: String(next.revision) }))
      invalidateConfig()
      await loadAll()
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <div class="flex flex-col gap-3" data-testid="settings-config-raw">
      <div class="flex flex-col gap-1">
        <h2 class="text-18-medium">{language.t("settings.raw.title")}</h2>
        <p class="text-12-regular opacity-75">{language.t("settings.raw.description")}</p>
      </div>

      <div class="escape-ctrl-status">
        <div class="flex flex-wrap items-center gap-2 text-12-regular">
          <span class="escape-ctrl-live-dot" />
          <span class="escape-ctrl-badge">{path() || "escape.jsonc"}</span>
          <span class="escape-ctrl-badge">{language.t("settings.control.revision", { revision: String(revision()) })}</span>
        </div>
        <div class="flex items-center gap-2">
          <button type="button" class="escape-ctrl-btn" disabled={busy()} onClick={() => void loadAll()}>
            {language.t("common.refresh")}
          </button>
          <button
            type="button"
            class="escape-ctrl-btn escape-ctrl-btn-primary"
            disabled={busy()}
            onClick={() => void saveRaw()}
          >
            {language.t("settings.raw.apply")}
          </button>
        </div>
      </div>

      <Show when={status()}>
        {(msg) => (
          <div class="rounded-md border border-green-500/40 bg-green-500/10 px-3 py-2 text-12-medium">{msg()}</div>
        )}
      </Show>
      <Show when={error()}>
        {(msg) => (
          <div class="rounded-md border border-red-500/40 bg-red-500/10 px-3 py-2 text-12-regular">{msg()}</div>
        )}
      </Show>

      <textarea
        class="escape-ctrl-textarea"
        rows={20}
        spellcheck={false}
        value={content()}
        onInput={(e) => setContent(e.currentTarget.value)}
      />

      <div class="escape-ctrl-card">
        <div class="escape-ctrl-card-head">
          <div class="text-14-medium">
            {language.t("settings.raw.history.title", { count: String(history().length) })}
          </div>
        </div>
        <Show
          when={history().length > 0}
          fallback={<div class="p-3 text-12-regular opacity-70">{language.t("settings.raw.history.empty")}</div>}
        >
          <For each={history()}>
            {(entry) => (
              <div class="escape-ctrl-row text-12-regular">
                <div class="flex flex-wrap items-center gap-2">
                  <span class="escape-ctrl-badge">
                    {language.t("settings.control.revision", { revision: String(entry.revision) })}
                  </span>
                  <span class="escape-ctrl-badge">{entry.reason}</span>
                  <span class="opacity-75">{new Date(entry.createdAt).toLocaleString()}</span>
                  <span class="opacity-60">
                    {language.t("settings.raw.history.bytes", { bytes: String(entry.sizeBytes) })}
                  </span>
                </div>
                <button
                  type="button"
                  class="escape-ctrl-btn"
                  disabled={busy()}
                  onClick={() => void rollback(entry.id)}
                >
                  {language.t("settings.raw.rollback")}
                </button>
              </div>
            )}
          </For>
        </Show>
      </div>
    </div>
  )
}
