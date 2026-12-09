import { Badge } from "@opencode/ui/badge"
import { Button } from "@opencode/ui/button"
import { Select } from "@opencode/ui/select"
import { TextInput } from "@opencode/ui/text-input"
import { For, Show, createEffect, createMemo, createSignal } from "solid-js"
import { useExtText } from "@/runtime/i18n/extensions"
import { useWorkspaceLocation } from "@/workspaces/location"
import type { AcpSessionSummary } from "./acp-api"
import { acpSessionItems, isAcpSessionBusy } from "./acp-events"

const MODES = ["default", "auto_edit", "yolo"] as const

export function AntigravityAcpSessionConsole(props: {
  sessions: AcpSessionSummary[]
  busy: boolean
  onCreateSession: (params: { cwd: string; modeId: string }) => Promise<string | undefined>
  onSetMode: (sessionId: string, modeId: string) => void
  onSendPrompt: (sessionId: string, text: string) => Promise<void>
  onCancelPrompt: (sessionId: string) => void
  onCloseSession: (sessionId: string) => void
}) {
  const ext = useExtText()
  const location = useWorkspaceLocation()
  const [open, setOpen] = createSignal(false)
  const [cwd, setCwd] = createSignal(location().directory || ".")
  const [modeId, setModeId] = createSignal<string>("default")
  const [selectedId, setSelectedId] = createSignal<string>("")
  const [draft, setDraft] = createSignal("")

  createEffect(() => {
    const dir = location().directory
    if (dir && cwd() === ".") setCwd(dir)
  })

  createEffect(() => {
    const first = props.sessions[0]?.sessionId
    if (!first) {
      setSelectedId("")
      return
    }
    if (!props.sessions.some((s) => s.sessionId === selectedId())) {
      setSelectedId(first)
    }
  })

  const activeSession = createMemo(() =>
    props.sessions.find((s) => s.sessionId === selectedId()),
  )
  const items = createMemo(() => {
    const sid = selectedId()
    return sid ? acpSessionItems(sid) : []
  })
  const streaming = createMemo(() => {
    const sid = selectedId()
    return sid ? isAcpSessionBusy(sid) : false
  })

  const launch = async () => {
    const targetCwd = cwd().trim() || "."
    const createdId = await props.onCreateSession({ cwd: targetCwd, modeId: modeId() })
    if (createdId) {
      setSelectedId(createdId)
      setOpen(true)
    }
  }

  const send = async () => {
    const sid = selectedId()
    const text = draft().trim()
    if (!sid || !text) return
    setDraft("")
    await props.onSendPrompt(sid, text)
  }

  return (
    <div
      data-component="antigravity-acp-console"
      class="flex flex-col gap-2 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3"
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex items-center gap-2">
          <span class="text-12-medium text-v2-text-text-base">{ext("acp.console.title")}</span>
          <Show when={streaming()}>
            <Badge variant="accent">{ext("acp.console.streaming")}</Badge>
          </Show>
        </div>
        <Button size="small" variant="ghost-muted" onClick={() => setOpen((v) => !v)}>
          {open() ? ext("acp.console.hide") : ext("acp.console.open")}
        </Button>
      </div>

      <Show when={open() || props.sessions.length > 0}>
        <div class="flex flex-wrap items-center gap-2">
          <div class="min-w-[180px] flex-1">
            <TextInput
              value={cwd()}
              disabled={props.busy}
              placeholder={ext("acp.console.cwdPlaceholder")}
              onInput={(e) => setCwd(e.currentTarget.value)}
            />
          </div>
          <div class="min-w-[130px]">
            <Select
              options={[...MODES]}
              current={activeSession()?.modeId ?? modeId()}
              value={(m) => m}
              label={(m) => m}
              disabled={props.busy}
              onSelect={(next) => {
                if (!next) return
                setModeId(next)
                const sid = selectedId()
                if (sid) props.onSetMode(sid, next)
              }}
            />
          </div>
          <Button size="small" variant="neutral" disabled={props.busy} onClick={() => void launch()}>
            {ext("acp.console.newSession")}
          </Button>
        </div>

        <Show when={props.sessions.length > 0}>
          <div class="flex flex-wrap items-center gap-1.5">
            <For each={props.sessions}>
              {(ses) => (
                <button
                  type="button"
                  class="inline-flex items-center gap-1 rounded border px-2 py-0.5 text-11-regular transition-colors"
                  classList={{
                    "border-v2-border-border-focus bg-v2-overlay-simple-overlay-active text-v2-text-text-base":
                      selectedId() === ses.sessionId,
                    "border-v2-border-border-base bg-v2-background-bg-base text-v2-text-text-muted":
                      selectedId() !== ses.sessionId,
                  }}
                  onClick={() => {
                    setSelectedId(ses.sessionId)
                    setOpen(true)
                  }}
                >
                  <span class="font-mono">{ses.sessionId.slice(0, 12)}</span>
                  <Show when={ses.broken}>
                    <span class="text-v2-state-fg-danger">!</span>
                  </Show>
                </button>
              )}
            </For>
            <Show when={activeSession()}>
              {(cur) => (
                <Button
                  size="small"
                  variant="ghost-muted"
                  disabled={props.busy}
                  onClick={() => props.onCloseSession(cur().sessionId)}
                >
                  ×
                </Button>
              )}
            </Show>
          </div>
        </Show>

        <Show
          when={activeSession()}
          fallback={<div class="text-11-regular text-v2-text-text-muted">{ext("acp.console.empty")}</div>}
        >
          {(cur) => (
            <div class="flex flex-col gap-2">
              <div class="max-h-56 overflow-y-auto rounded border border-v2-border-border-base bg-v2-background-bg-base p-2 font-mono text-11-regular">
                <Show
                  when={items().length > 0}
                  fallback={
                    <span class="text-v2-text-text-faint">{ext("acp.console.empty")}</span>
                  }
                >
                  <div class="flex flex-col gap-1.5">
                    <For each={items()}>
                      {(item) => (
                        <div
                          class="rounded px-1.5 py-1 whitespace-pre-wrap break-words"
                          classList={{
                            "bg-v2-background-bg-layer-01 text-v2-text-text-base":
                              item.kind === "assistant",
                            "text-v2-text-text-muted italic": item.kind === "thought",
                            "border-l-2 border-v2-border-border-focus pl-2 text-v2-text-text-base":
                              item.kind === "plan" || item.kind === "tool",
                            "text-v2-state-fg-danger": item.kind === "error",
                            "text-v2-text-text-faint": item.kind === "system",
                          }}
                        >
                          <Show when={item.title}>
                            {(title) => <div class="text-[10px] font-semibold opacity-75">{title()}</div>}
                          </Show>
                          {item.text}
                        </div>
                      )}
                    </For>
                  </div>
                </Show>
              </div>

              <div class="flex items-center gap-2">
                <div class="min-w-[200px] flex-1">
                  <TextInput
                    value={draft()}
                    disabled={props.busy}
                    placeholder={ext("acp.console.promptPlaceholder")}
                    onInput={(e) => setDraft(e.currentTarget.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && !e.shiftKey) {
                        e.preventDefault()
                        void send()
                      }
                    }}
                  />
                </div>
                <Show
                  when={streaming()}
                  fallback={
                    <Button
                      size="small"
                      variant="submit"
                      disabled={props.busy || !draft().trim()}
                      onClick={() => void send()}
                    >
                      {ext("acp.console.send")}
                    </Button>
                  }
                >
                  <Button
                    size="small"
                    variant="outline"
                    disabled={props.busy}
                    onClick={() => props.onCancelPrompt(cur().sessionId)}
                  >
                    {ext("acp.console.stop")}
                  </Button>
                </Show>
              </div>
            </div>
          )}
        </Show>
      </Show>
    </div>
  )
}
