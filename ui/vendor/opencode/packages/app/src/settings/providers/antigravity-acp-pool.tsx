import { Badge } from "@opencode/ui/badge"
import { Button } from "@opencode/ui/button"
import { Icon } from "@opencode/ui/icon"
import { IconButton } from "@opencode/ui/icon-button"
import { TextInput } from "@opencode/ui/text-input"
import { For, Show, createSignal } from "solid-js"
import { useExtText } from "@/runtime/i18n/extensions"
import type { AcpProfileSnapshot } from "./acp-api"

export function AntigravityAcpPoolBar(props: {
  activeProfileId: string
  profiles: AcpProfileSnapshot[]
  busy: boolean
  onSelect: (id: string) => void
  onRotate: () => void
  onAdd: (params: { id: string; label?: string }) => void
  onRemove: (id: string) => void
}) {
  const ext = useExtText()
  const [adding, setAdding] = createSignal(false)
  const [newId, setNewId] = createSignal("")
  const [newLabel, setNewLabel] = createSignal("")

  const submitAdd = () => {
    const id = newId().trim()
    if (!id) return
    const label = newLabel().trim() || undefined
    props.onAdd({ id, label })
    setNewId("")
    setNewLabel("")
    setAdding(false)
  }

  return (
    <div
      data-component="antigravity-acp-pool"
      class="flex flex-col gap-2 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3"
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-col gap-0.5">
          <span class="text-12-medium text-v2-text-text-base">{ext("acp.pool.title")}</span>
          <span class="text-11-regular text-v2-text-text-muted">{ext("acp.pool.hint")}</span>
        </div>
        <div class="flex items-center gap-1.5">
          <Show when={props.profiles.length > 1}>
            <Button
              size="small"
              variant="outline"
              icon="outline-rotate-clockwise"
              disabled={props.busy}
              onClick={props.onRotate}
            >
              {ext("acp.pool.rotate")}
            </Button>
          </Show>
          <Button
            size="small"
            variant="ghost-muted"
            disabled={props.busy}
            onClick={() => setAdding((v) => !v)}
          >
            + {ext("acp.pool.addButton")}
          </Button>
        </div>
      </div>

      <div class="flex flex-wrap items-center gap-1.5">
        <For each={props.profiles}>
          {(prof) => {
            const isActive = () => prof.id === props.activeProfileId
            return (
              <div
                class="group inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-11-regular transition-all duration-150"
                classList={{
                  "border-v2-border-border-focus bg-v2-overlay-simple-overlay-active text-v2-text-text-base":
                    isActive(),
                  "border-v2-border-border-base bg-v2-background-bg-base text-v2-text-text-muted hover:border-v2-border-border-focus/50":
                    !isActive(),
                }}
              >
                <button
                  type="button"
                  disabled={props.busy || isActive()}
                  class="inline-flex items-center gap-1.5 text-left disabled:cursor-default"
                  onClick={() => props.onSelect(prof.id)}
                >
                  <span
                    class="size-1.5 rounded-full transition-colors"
                    classList={{
                      "bg-v2-state-fg-success": prof.signedIn && !prof.coolingDown,
                      "bg-v2-state-fg-warning": prof.coolingDown,
                      "bg-v2-text-text-faint/50": !prof.signedIn && !prof.coolingDown,
                    }}
                  />
                  <span class="font-medium">{prof.label}</span>
                  <Show when={prof.usage?.windows?.length}>
                    {(_) => {
                      const minLeft = Math.min(
                        ...(prof.usage?.windows ?? []).map((w) => Math.max(0, Math.round(100 - w.used_percent))),
                      )
                      return (
                        <span class="text-10-regular text-v2-text-text-muted tabular-nums">{minLeft}%</span>
                      )
                    }}
                  </Show>
                  <Show when={isActive()}>
                    <Badge variant="accent">{ext("acp.pool.active")}</Badge>
                  </Show>
                  <Show when={prof.coolingDown && prof.cooldownRemainingSecs !== undefined}>
                    <Badge variant="neutral">
                      {ext("acp.pool.cooling", { seconds: prof.cooldownRemainingSecs ?? 0 })}
                    </Badge>
                  </Show>
                </button>
                <Show when={prof.id !== "default"}>
                  <IconButton
                    size="small"
                    variant="ghost-muted"
                    icon={<Icon name="xmark-small" size="small" />}
                    aria-label={ext("acp.pool.remove")}
                    disabled={props.busy}
                    onClick={() => props.onRemove(prof.id)}
                  />
                </Show>
              </div>
            )
          }}
        </For>
      </div>

      <Show when={adding()}>
        <div class="flex flex-wrap items-center gap-2 border-t border-v2-border-border-muted pt-2">
          <div class="min-w-[140px] flex-1">
            <TextInput
              value={newId()}
              disabled={props.busy}
              placeholder={ext("acp.pool.idPlaceholder")}
              onInput={(e) => setNewId(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault()
                  submitAdd()
                }
              }}
            />
          </div>
          <div class="min-w-[160px] flex-1">
            <TextInput
              value={newLabel()}
              disabled={props.busy}
              placeholder={ext("acp.pool.labelPlaceholder")}
              onInput={(e) => setNewLabel(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault()
                  submitAdd()
                }
              }}
            />
          </div>
          <Button
            size="small"
            variant="submit"
            disabled={props.busy || !newId().trim()}
            onClick={submitAdd}
          >
            {ext("acp.pool.create")}
          </Button>
        </div>
      </Show>
    </div>
  )
}
