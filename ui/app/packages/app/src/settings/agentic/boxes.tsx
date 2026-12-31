import { For, Show, createMemo, createSignal, onCleanup, type Component } from "solid-js"
import { Badge } from "@escape/ui/badge"
import { Button } from "@escape/ui/button"
import { Icon } from "@escape/ui/icon"
import { IconButton } from "@escape/ui/icon-button"
import { TextInput } from "@escape/ui/text-input"
import { useQuery } from "@tanstack/solid-query"
import { useLanguage } from "@/runtime/i18n/language"
import {
  LEGACY_PERSISTENCE_KEYS,
  PERSISTENCE_KEYS,
  readWithLegacyFallback,
  removePersistedKey,
  writePersistedKey,
} from "@/runtime/persistence/keys"
import { useServer } from "@/runtime/server/current"
import { useServerSDK } from "@/runtime/server/client"
import { isConfigObject, serverMessage, useAgenticRequest } from "./config"
import { InlineError } from "./fields"
import "./agentic.css"

type BoxItem = {
  id: string
  key: string
  scope: string
  description?: string
  content: string
  size?: number
  revision?: number
  tags?: string[]
  updatedMs?: number
}

type DetailLevel = "compact" | "summary" | "detailed"

const DETAIL_STORAGE_KEY = PERSISTENCE_KEYS.boxesDetailLevel
const PROJECT_STORAGE_KEY = PERSISTENCE_KEYS.boxesProjectID

function loadInitialDetailLevel(): DetailLevel {
  const raw = readWithLegacyFallback(
    typeof localStorage === "undefined" ? undefined : localStorage,
    DETAIL_STORAGE_KEY,
    LEGACY_PERSISTENCE_KEYS.boxesDetailLevel,
  )
  if (raw === "compact" || raw === "summary" || raw === "detailed") return raw
  return "summary"
}

function loadInitialProjectID(): string | undefined {
  const raw = readWithLegacyFallback(
    typeof localStorage === "undefined" ? undefined : localStorage,
    PROJECT_STORAGE_KEY,
    LEGACY_PERSISTENCE_KEYS.boxesProjectID,
  )?.trim()
  return raw || undefined
}

export const SettingsBoxes: Component = () => {
  const language = useLanguage()
  const request = useAgenticRequest()
  const sdk = useServerSDK()
  const server = useServer()

  const projects = createMemo(() => {
    const all = server.ctx.projects.list()
    const source = all.length > 0 ? all : server.ctx.projects.unique()
    const seen = new Set<string>()
    return source.filter((item) => {
      if (!item.id || seen.has(item.id)) return false
      seen.add(item.id)
      return true
    })
  })
  const [selectedProjectID, setSelectedProjectID] = createSignal<string | undefined>(loadInitialProjectID())
  const project = createMemo(() => {
    const list = projects()
    const chosen = selectedProjectID()
    if (chosen) {
      const match = list.find((item) => item.id === chosen)
      if (match) return match
    }
    return server.ctx.projects.last() ?? server.ctx.projects.unique()[0] ?? list[0]
  })
  const projectID = () => project()?.id

  const projectOptionLabel = (item: { id: string; name?: string; worktree?: string }) => {
    const path = item.worktree?.replace(/\/+$/, "") ?? ""
    const leaf = path.split("/").filter(Boolean).pop() ?? item.id
    const name = item.name?.trim() || leaf
    return path && name !== path ? `${name} — ${path}` : name
  }

  const [search, setSearch] = createSignal("")
  const [query, setQuery] = createSignal("")
  const [detailLevel, setDetailLevel] = createSignal<DetailLevel>(loadInitialDetailLevel())
  const [expanded, setExpanded] = createSignal<Record<string, boolean>>({})
  const [composerOpen, setComposerOpen] = createSignal(false)
  const [copiedId, setCopiedId] = createSignal<string>()
  let timer: ReturnType<typeof setTimeout> | undefined
  let copyTimer: ReturnType<typeof setTimeout> | undefined
  onCleanup(() => {
    clearTimeout(timer)
    clearTimeout(copyTimer)
  })

  const selectProject = (nextID: string) => {
    const value = nextID || undefined
    setSelectedProjectID(value)
    const storage = typeof localStorage === "undefined" ? undefined : localStorage
    if (value) writePersistedKey(storage, PROJECT_STORAGE_KEY, value)
    else removePersistedKey(storage, PROJECT_STORAGE_KEY, LEGACY_PERSISTENCE_KEYS.boxesProjectID)
    clearTimeout(timer)
    timer = undefined
    setSearch("")
    setQuery("")
    setExpanded({})
    setComposerOpen(false)
    setKey("")
    setDescription("")
    setContent("")
    setTags("")
    setSubmitError(undefined)
  }

  const updateDetailLevel = (level: DetailLevel) => {
    setDetailLevel(level)
    setExpanded({})
    writePersistedKey(
      typeof localStorage === "undefined" ? undefined : localStorage,
      DETAIL_STORAGE_KEY,
      level,
    )
  }

  const isExpanded = (id: string) => {
    const map = expanded()
    if (Object.prototype.hasOwnProperty.call(map, id)) return Boolean(map[id])
    return detailLevel() === "detailed"
  }

  const toggleItem = (id: string) => {
    const next = !isExpanded(id)
    setExpanded((prev) => ({ ...prev, [id]: next }))
  }

  const boxes = useQuery(() => ({
    queryKey: [sdk.scope, "settings-boxes", projectID(), query()],
    enabled: Boolean(projectID()),
    queryFn: async (): Promise<BoxItem[]> => {
      const pid = projectID()
      if (!pid) return []
      const params = new URLSearchParams({ scope: "project", projectID: pid, limit: "100" })
      if (query().trim()) params.set("query", query().trim())
      const response = await request(`/api/experimental/boxes?${params.toString()}`)
      if (!response.ok) throw new Error(await serverMessage(response))
      const body: unknown = await response.json()
      const data = isConfigObject(body) && Array.isArray(body.data) ? body.data : []
      return data.filter(isBoxItem)
    },
    staleTime: 15_000,
    retry: false,
  }))

  const [key, setKey] = createSignal("")
  const [description, setDescription] = createSignal("")
  const [content, setContent] = createSignal("")
  const [tags, setTags] = createSignal("")
  const [submitting, setSubmitting] = createSignal(false)
  const [submitError, setSubmitError] = createSignal<string>()

  const startEdit = (item: BoxItem) => {
    setKey(item.key)
    setDescription(item.description ?? "")
    setContent(item.content)
    setTags((item.tags ?? []).join(", "))
    setComposerOpen(true)
    setSubmitError(undefined)
  }

  const copyContent = async (item: BoxItem) => {
    try {
      await navigator.clipboard.writeText(item.content)
      setCopiedId(item.id)
      clearTimeout(copyTimer)
      copyTimer = setTimeout(() => {
        copyTimer = undefined
        setCopiedId((prev) => (prev === item.id ? undefined : prev))
      }, 1500)
    } catch {
      // Ignore clipboard failures in restricted contexts.
    }
  }

  const save = async () => {
    const pid = projectID()
    const cleanKey = key().trim()
    const cleanDesc = description().trim()
    const cleanContent = content().trim()
    if (!pid || !cleanKey || !cleanDesc || !cleanContent || submitting()) return
    setSubmitting(true)
    setSubmitError(undefined)
    try {
      const response = await request("/api/experimental/boxes", {
        method: "POST",
        body: JSON.stringify({
          scope: "project",
          projectID: pid,
          key: cleanKey,
          description: cleanDesc,
          content: content(),
          tags: tags()
            .split(",")
            .map((tag) => tag.trim())
            .filter(Boolean),
        }),
      })
      if (!response.ok) {
        setSubmitError(await serverMessage(response))
        return
      }
      await response.arrayBuffer()
      setKey("")
      setDescription("")
      setContent("")
      setTags("")
      setComposerOpen(false)
      void boxes.refetch()
    } catch (cause) {
      setSubmitError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setSubmitting(false)
    }
  }

  const remove = async (id: string) => {
    setSubmitError(undefined)
    try {
      const response = await request(`/api/experimental/boxes/${encodeURIComponent(id)}`, { method: "DELETE" })
      if (!response.ok) {
        setSubmitError(await serverMessage(response))
        return
      }
      await response.arrayBuffer()
      void boxes.refetch()
    } catch (cause) {
      setSubmitError(cause instanceof Error ? cause.message : String(cause))
    }
  }

  return (
    <>
      <div class="settings-tab-header">
        <div class="settings-tab-header-row">
          <div class="flex flex-col gap-1">
            <h2 class="settings-tab-title">{language.t("settings.tab.boxes")}</h2>
            <span class="text-11-regular text-v2-text-text-muted">{language.t("settings.boxes.description")}</span>
          </div>
          <Show when={projectID()}>
            <div class="settings-boxes-detail-switch" role="group" aria-label={language.t("settings.boxes.detail.label")}>
              <button
                type="button"
                class="settings-boxes-detail-pill"
                classList={{ "is-active": detailLevel() === "compact" }}
                data-testid="settings-boxes-detail-compact"
                onClick={() => updateDetailLevel("compact")}
              >
                {language.t("settings.boxes.detail.compact")}
              </button>
              <button
                type="button"
                class="settings-boxes-detail-pill"
                classList={{ "is-active": detailLevel() === "summary" }}
                data-testid="settings-boxes-detail-summary"
                onClick={() => updateDetailLevel("summary")}
              >
                {language.t("settings.boxes.detail.summary")}
              </button>
              <button
                type="button"
                class="settings-boxes-detail-pill"
                classList={{ "is-active": detailLevel() === "detailed" }}
                data-testid="settings-boxes-detail-detailed"
                onClick={() => updateDetailLevel("detailed")}
              >
                {language.t("settings.boxes.detail.detailed")}
              </button>
            </div>
          </Show>
        </div>
      </div>

      <div class="settings-tab-body">
        <Show
          when={projectID()}
          fallback={
            <div class="rounded-md border border-v2-border-border-base px-3 py-2" data-testid="settings-boxes-no-project">
              <div class="text-12-medium">{language.t("settings.boxes.noProject.title")}</div>
              <div class="text-11-regular text-v2-text-text-muted">
                {language.t("settings.boxes.noProject.description")}
              </div>
            </div>
          }
        >
          <div class="settings-section" data-testid="settings-boxes-list">
            <div class="mb-3 flex flex-wrap items-center gap-2">
              <label class="settings-boxes-project-picker" for="settings-boxes-project-select">
                <Icon name="folder" size="small" class="shrink-0 text-v2-text-text-faint" />
                <span class="sr-only">{language.t("settings.boxes.project.label")}</span>
                <select
                  id="settings-boxes-project-select"
                  class="settings-boxes-project-select"
                  data-testid="settings-boxes-project-select"
                  aria-label={language.t("settings.boxes.project.label")}
                  value={projectID() ?? ""}
                  onChange={(event) => selectProject(event.currentTarget.value)}
                >
                  <For each={projects()}>
                    {(item) => <option value={item.id}>{projectOptionLabel(item)}</option>}
                  </For>
                </select>
              </label>
              <Button
                type="button"
                variant="outline"
                size="small"
                disabled={boxes.isFetching}
                onClick={() => void boxes.refetch()}
              >
                {language.t("common.refresh")}
              </Button>
            </div>
            <div class="mb-3 flex flex-wrap items-center gap-2">
              <TextInput
                type="search"
                class="min-w-52 flex-1"
                data-testid="settings-boxes-search"
                aria-label={language.t("settings.boxes.search.placeholder")}
                placeholder={language.t("settings.boxes.search.placeholder")}
                value={search()}
                onInput={(event) => {
                  const value = event.currentTarget.value
                  setSearch(value)
                  clearTimeout(timer)
                  timer = setTimeout(() => setQuery(value), 250)
                }}
              />
              <Show when={(boxes.data?.length ?? 0) > 0}>
                <span class="text-11-regular text-v2-text-text-faint tabular-nums">
                  {language.t("settings.boxes.count", { count: boxes.data?.length ?? 0 })}
                </span>
              </Show>
              <Button
                variant={composerOpen() ? "outline" : "neutral"}
                size="small"
                data-testid="settings-boxes-toggle-add"
                onClick={() => setComposerOpen((prev) => !prev)}
              >
                <Icon name={composerOpen() ? "chevron-down" : "plus"} size="small" />
                {language.t("settings.boxes.add.title")}
              </Button>
            </div>

            <div class="mb-3" data-testid="settings-boxes-add">
              <Show when={composerOpen()}>
                <div class="settings-boxes-composer flex flex-col gap-2 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3">
                  <div class="flex items-center justify-between gap-2">
                    <span class="text-12-medium">{language.t("settings.boxes.add.title")}</span>
                    <Button
                      variant="ghost-muted"
                      size="small"
                      onClick={() => {
                        setKey("")
                        setDescription("")
                        setContent("")
                        setTags("")
                        setComposerOpen(false)
                      }}
                    >
                      {language.t("common.cancel")}
                    </Button>
                  </div>
                  <div class="flex flex-wrap items-center gap-2">
                    <TextInput
                      type="text"
                      class="min-w-44 flex-1"
                      aria-label={language.t("settings.boxes.add.key")}
                      placeholder={language.t("settings.boxes.add.key")}
                      value={key()}
                      maxLength={64}
                      onInput={(event) => setKey(event.currentTarget.value)}
                    />
                    <TextInput
                      type="text"
                      class="min-w-64 flex-[2]"
                      aria-label={language.t("settings.boxes.add.description")}
                      placeholder={language.t("settings.boxes.add.description")}
                      value={description()}
                      onInput={(event) => setDescription(event.currentTarget.value)}
                    />
                  </div>
                  <textarea
                    rows={4}
                    class="settings-boxes-textarea w-full rounded-md border border-v2-border-border-base bg-v2-background-bg-base px-2.5 py-2 text-12-regular text-v2-text-text-strong"
                    aria-label={language.t("settings.boxes.add.content")}
                    placeholder={language.t("settings.boxes.add.content")}
                    value={content()}
                    onInput={(event) => setContent(event.currentTarget.value)}
                  />
                  <div class="flex flex-wrap items-center gap-2">
                    <TextInput
                      type="text"
                      class="min-w-56 flex-1"
                      aria-label={language.t("settings.boxes.add.tags")}
                      placeholder={language.t("settings.boxes.add.tags")}
                      value={tags()}
                      onInput={(event) => setTags(event.currentTarget.value)}
                    />
                    <Button
                      data-testid="settings-boxes-add-button"
                      variant="neutral"
                      size="small"
                      disabled={submitting() || !key().trim() || !description().trim() || !content().trim()}
                      onClick={() => void save()}
                    >
                      {submitting() ? language.t("settings.boxes.add.saving") : language.t("settings.boxes.add.submit")}
                    </Button>
                  </div>
                </div>
              </Show>
            </div>

            <InlineError message={submitError()} testid="settings-boxes-submit-error" />

            <Show when={boxes.isPending}>
              <div class="text-12-regular text-v2-text-text-muted">{language.t("settings.boxes.loading")}</div>
            </Show>
            <Show when={boxes.isError}>
              <div role="alert" class="text-12-regular text-v2-state-fg-danger">
                {boxes.error instanceof Error ? boxes.error.message : language.t("settings.agentic.loadFailed")}
              </div>
            </Show>
            <Show when={!boxes.isPending && !boxes.isError && (boxes.data?.length ?? 0) === 0}>
              <div class="text-12-regular text-v2-text-text-muted">{language.t("settings.boxes.empty")}</div>
            </Show>

            <div class="flex flex-col gap-1.5">
              <For each={boxes.data ?? []}>
                {(item) => {
                  const open = () => isExpanded(item.id)
                  const allTags = () => item.tags ?? []
                  const summaryTags = () => allTags().slice(0, 2)
                  const hiddenTagCount = () => Math.max(0, allTags().length - 2)
                  return (
                    <div
                      data-testid="settings-boxes-item"
                      class="settings-boxes-card rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 px-3 py-2"
                      classList={{ "is-compact": detailLevel() === "compact" && !open() }}
                    >
                      <div class="flex items-center justify-between gap-2">
                        <button
                          type="button"
                          class="flex min-w-0 flex-1 items-center gap-2 text-left"
                          aria-expanded={open()}
                          data-testid="settings-boxes-item-toggle"
                          onClick={() => toggleItem(item.id)}
                        >
                          <Icon
                            name={open() ? "chevron-down" : "chevron-right"}
                            size="small"
                            class="shrink-0 text-v2-text-text-faint"
                          />
                          <span class="truncate font-mono text-12-medium text-v2-text-text-strong">{item.key}</span>
                          <Show when={detailLevel() === "compact" && !open() && item.description}>
                            {(desc) => (
                              <span class="truncate text-11-regular text-v2-text-text-muted">{desc()}</span>
                            )}
                          </Show>
                          <Show when={detailLevel() !== "compact" || open()}>
                            <For each={open() ? allTags() : summaryTags()}>
                              {(tag) => <Badge variant="subtle">#{tag}</Badge>}
                            </For>
                            <Show when={!open() && hiddenTagCount() > 0}>
                              <span class="text-11-regular text-v2-text-text-faint">+{hiddenTagCount()}</span>
                            </Show>
                          </Show>
                        </button>

                        <div class="flex shrink-0 items-center gap-1.5">
                          <Show when={open() && item.revision !== undefined}>
                            <span class="text-11-regular text-v2-text-text-faint tabular-nums">
                              v{item.revision}
                            </span>
                          </Show>
                          <span class="text-11-regular text-v2-text-text-faint tabular-nums">
                            {language.t("settings.boxes.chars", { value: String(item.size ?? item.content.length) })}
                          </span>
                          <Button
                            type="button"
                            variant="ghost-muted"
                            size="small"
                            onClick={() => startEdit(item)}
                          >
                            {language.t("common.edit")}
                          </Button>
                          <IconButton
                            type="button"
                            variant="ghost-muted"
                            size="small"
                            icon={<Icon name="xmark-small" />}
                            aria-label={language.t("settings.boxes.delete")}
                            data-testid="settings-boxes-delete"
                            onClick={() => void remove(item.id)}
                          />
                        </div>
                      </div>

                      <Show when={detailLevel() !== "compact" && !open() && item.description}>
                        {(desc) => (
                          <div class="mt-1 truncate pl-5 text-11-regular text-v2-text-text-muted">{desc()}</div>
                        )}
                      </Show>

                      <Show when={open()}>
                        <div class="mt-2 flex flex-col gap-2 border-t border-v2-border-border-base pt-2">
                          <div class="flex flex-wrap items-center justify-between gap-2">
                            <Show when={item.description}>
                              {(desc) => (
                                <span class="text-11-medium text-v2-text-text-muted">{desc()}</span>
                              )}
                            </Show>
                            <div class="flex items-center gap-1.5">
                              <Badge variant="accent">{item.scope || "project"}</Badge>
                              <Button
                                type="button"
                                variant="ghost-muted"
                                size="small"
                                onClick={() => void copyContent(item)}
                              >
                                {copiedId() === item.id
                                  ? language.t("settings.boxes.copied")
                                  : language.t("settings.boxes.copy")}
                              </Button>
                            </div>
                          </div>
                          <pre
                            class="settings-boxes-content rounded border border-v2-border-border-base bg-v2-background-bg-base p-2.5 text-12-regular whitespace-pre-wrap break-words"
                            data-testid="settings-boxes-content"
                          >
                            {item.content}
                          </pre>
                        </div>
                      </Show>
                    </div>
                  )
                }}
              </For>
            </div>
          </div>
        </Show>
      </div>
    </>
  )
}

function isBoxItem(value: unknown): value is BoxItem {
  return (
    isConfigObject(value) &&
    typeof value.id === "string" &&
    typeof value.key === "string" &&
    typeof value.content === "string"
  )
}
