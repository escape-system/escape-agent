import { For, Show, createMemo, createSignal, onCleanup, type Component } from "solid-js"
import { Badge } from "@opencode/ui/badge"
import { Icon } from "@opencode/ui/icon"
import { Button } from "@opencode/ui/button"
import { IconButton } from "@opencode/ui/icon-button"
import { TextInput } from "@opencode/ui/text-input"
import { useQuery } from "@tanstack/solid-query"
import { useLanguage } from "@/runtime/i18n/language"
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
}

export const SettingsBoxes: Component = () => {
  const language = useLanguage()
  const request = useAgenticRequest()
  const sdk = useServerSDK()
  const server = useServer()

  const project = createMemo(() => server.ctx.projects.last() ?? server.ctx.projects.unique()[0])
  const projectID = () => project()?.id

  const [search, setSearch] = createSignal("")
  const [query, setQuery] = createSignal("")
  let timer: ReturnType<typeof setTimeout> | undefined
  onCleanup(() => clearTimeout(timer))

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
            <div class="settings-section-title">{language.t("settings.boxes.list.title")}</div>
            <div class="mb-3 flex flex-wrap items-center gap-2">
              <TextInput
                type="search"
                class="min-w-56 flex-1"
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
            </div>

            <div class="mb-4 flex flex-col gap-2" data-testid="settings-boxes-add">
              <div class="text-12-medium">{language.t("settings.boxes.add.title")}</div>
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
              <TextInput
                type="text"
                class="w-full"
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

            <div class="flex flex-col gap-2">
              <For each={boxes.data ?? []}>
                {(item) => (
                  <div
                    data-testid="settings-boxes-item"
                    class="flex items-start gap-3 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 px-3 py-2"
                  >
                    <div class="flex min-w-0 flex-1 flex-col gap-1">
                      <div class="flex flex-wrap items-center gap-2">
                        <span class="text-12-medium">{item.key}</span>
                        <Badge variant="accent">project</Badge>
                        <span class="text-11-regular text-v2-text-text-faint">
                          {language.t("settings.boxes.chars", { value: String(item.size ?? item.content.length) })}
                        </span>
                        <For each={item.tags ?? []}>{(tag) => <Badge variant="subtle">#{tag}</Badge>}</For>
                      </div>
                      <Show when={item.description}>
                        {(desc) => <span class="text-11-medium text-v2-text-text-muted">{desc()}</span>}
                      </Show>
                      <span class="text-12-regular break-words">{item.content}</span>
                    </div>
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
                )}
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
