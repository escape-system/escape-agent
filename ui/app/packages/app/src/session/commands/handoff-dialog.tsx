import { createSignal, For, Show } from "solid-js"
import { useNavigate } from "@solidjs/router"
import { Button } from "@escape/ui/button"
import { useDialog } from "@escape/ui/context/dialog"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitleGroup } from "@escape/ui/dialog"
import { Icon } from "@escape/ui/icon"
import { useExtText } from "@/runtime/i18n/extensions"
import { useLanguage } from "@/runtime/i18n/language"
import { useData, useServer } from "@/runtime/server/current"
import { isConfigObject, serverMessage, useAgenticRequest } from "@/settings/agentic/config"
import { showToast } from "@/shell/notifications/toast"
import { sessionHref } from "@/shell/routes/session"
import "./handoff-dialog.css"
import "@/session/composer/session-flags-control.css"

export type HandoffLevel = "low" | "mid" | "max"

export type HandoffModelRef = {
  id: string
  providerID: string
  variant?: string
  credentialID?: string
}

const LEVELS: readonly HandoffLevel[] = ["low", "mid", "max"]

export function parseHandoffLevel(raw?: string): HandoffLevel | undefined {
  const normalized = raw?.trim().toLowerCase()
  if (!normalized) return undefined
  if (normalized === "low" || normalized === "min" || normalized === "minimal") return "low"
  if (normalized === "mid" || normalized === "medium" || normalized === "standard") return "mid"
  if (normalized === "max" || normalized === "high" || normalized === "full") return "max"
  return undefined
}

export function DialogHandoff(props: {
  sessionID: string
  model?: HandoffModelRef
  initialLevel?: HandoffLevel
}) {
  const ext = useExtText()
  const language = useLanguage()
  const dialog = useDialog()
  const request = useAgenticRequest()
  const data = useData()
  const server = useServer()
  const navigate = useNavigate()

  const [level, setLevel] = createSignal<HandoffLevel>(props.initialLevel ?? "mid")
  const [note, setNote] = createSignal("")
  const [copyBoxes, setCopyBoxes] = createSignal(true)
  const [busy, setBusy] = createSignal(false)
  const [error, setError] = createSignal<string | undefined>()

  const storedModel = () => {
    const info = data.session.get(props.sessionID)
    return info?.model
  }

  const effectiveModel = (): HandoffModelRef | undefined => {
    if (props.model) return props.model
    const m = storedModel()
    if (!m) return undefined
    return {
      id: m.id,
      providerID: m.providerID,
      ...(m.variant ? { variant: m.variant } : {}),
    }
  }

  const modelLabel = () => {
    const m = effectiveModel()
    return m ? `${m.providerID}/${m.id}` : "—"
  }

  const thinkingLabel = () => {
    const variant = effectiveModel()?.variant?.trim()
    if (!variant || variant.toLowerCase() === "default") return ext("handoff.meta.thinkingDefault")
    return variant
  }

  const levelTitle = (value: HandoffLevel) => ext(`handoff.level.${value}`)
  const levelTier = (value: HandoffLevel) => ext(`handoff.level.${value}Tier`)
  const levelDesc = (value: HandoffLevel) => ext(`handoff.level.${value}Desc`)

  const submit = async () => {
    if (busy()) return
    setBusy(true)
    setError(undefined)
    try {
      const model = effectiveModel()
      const trimmedNote = note().trim()
      const body: Record<string, unknown> = {
        level: level(),
        copyExistingBoxes: copyBoxes(),
        ...(trimmedNote ? { note: trimmedNote } : {}),
        ...(model ? { model } : {}),
      }
      const res = await request(`/api/session/${encodeURIComponent(props.sessionID)}/handoff`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(body),
      })
      if (!res.ok) {
        const msg = (await serverMessage(res)) || language.t("common.requestFailed")
        setError(msg)
        return
      }
      const json: unknown = await res.json().catch(() => undefined)
      const payload = isConfigObject(json) && isConfigObject(json.data) ? json.data : undefined
      const created = payload?.session
      if (!isConfigObject(created) || typeof created.id !== "string" || !created.id) {
        setError(language.t("common.requestFailed"))
        return
      }
      const handoffInfo = isConfigObject(payload?.handoff) ? payload.handoff : undefined
      const boxCount = Array.isArray(handoffInfo?.boxes) ? handoffInfo.boxes.length : 0
      data.session.remember(created as Parameters<typeof data.session.remember>[0])
      dialog.close()
      showToast({
        variant: "success",
        icon: "circle-check",
        title:
          boxCount > 0
            ? ext("handoff.toast.openedBoxes", { level: levelTitle(level()), count: boxCount })
            : ext("handoff.toast.opened", { level: levelTitle(level()) }),
      })
      navigate(sessionHref(server.key, created.id))
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog fit containerClass="handoff-dialog" class="handoff-dialog-content">
      <DialogHeader>
        <div class="flex min-w-0 flex-1 items-center gap-3">
          <div class="flex size-8 shrink-0 items-center justify-center rounded-lg border border-v2-border-border-muted bg-v2-background-bg-base text-v2-icon-icon-base">
            <Icon name="branch-out" size="small" />
          </div>
          <div class="min-w-0 flex-1">
            <DialogTitleGroup title={ext("handoff.title")} description={ext("handoff.subtitle")} />
          </div>
          <span class="hidden shrink-0 rounded-full border border-v2-border-border-muted bg-v2-background-bg-base px-2 py-0.5 text-[10px] font-medium text-v2-text-text-faint sm:inline-flex">
            {ext("handoff.meta.preserved")}
          </span>
        </div>
      </DialogHeader>

      <DialogBody class="handoff-dialog-body">
        <div class="flex flex-col gap-3 text-start" data-testid="handoff-dialog-panel">
          <section class="flex flex-col gap-2 rounded-xl border border-v2-border-border-muted bg-v2-background-bg-base/70 p-3">
            <div class="flex items-center justify-between gap-2">
              <span class="text-[12px] font-semibold text-v2-text-text-base">{ext("handoff.level.label")}</span>
              <span class="rounded-full bg-v2-overlay-simple-overlay-active px-2 py-0.5 text-[10px] font-semibold text-v2-text-text-base">
                {levelTitle(level())} · {levelTier(level())}
              </span>
            </div>

            <div class="grid grid-cols-1 gap-2 sm:grid-cols-3" role="group" aria-label={ext("handoff.level.label")}>
              <For each={LEVELS}>
                {(item) => {
                  const active = () => level() === item
                  return (
                    <button
                      type="button"
                      disabled={busy()}
                      data-testid={`handoff-level-${item}`}
                      aria-pressed={active()}
                      class="relative flex min-h-[76px] flex-col items-start justify-start gap-1 rounded-lg border px-3 py-2.5 text-start transition-all disabled:opacity-50"
                      classList={{
                        "border-v2-state-fg-info/60 bg-v2-state-fg-info/12 text-v2-text-text-base shadow-xs": active(),
                        "border-v2-border-border-muted bg-v2-background-bg-layer-01 text-v2-text-text-muted hover:border-v2-border-border-base hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base":
                          !active(),
                      }}
                      onClick={() => setLevel(item)}
                    >
                      <span class="flex w-full items-center justify-between gap-1 text-[12px] font-semibold leading-tight">
                        <span>
                          {levelTitle(item)}{" "}
                          <span
                            class="font-normal"
                            classList={{
                              "text-v2-state-fg-info": active(),
                              "text-v2-text-text-faint": !active(),
                            }}
                          >
                            · {levelTier(item)}
                          </span>
                        </span>
                        <Show when={active()}>
                          <Icon name="check" size="small" class="size-3.5 shrink-0 text-v2-state-fg-info" />
                        </Show>
                      </span>
                      <span class="text-[11px] leading-snug text-v2-text-text-muted">{levelDesc(item)}</span>
                    </button>
                  )
                }}
              </For>
            </div>
          </section>

          <section class="flex items-center justify-between gap-3 rounded-xl border border-v2-border-border-muted bg-v2-background-bg-base/70 p-3">
            <div class="min-w-0 flex-1">
              <div class="text-[12px] font-semibold text-v2-text-text-base">{ext("handoff.boxes.label")}</div>
              <div class="text-[11px] leading-snug text-v2-text-text-muted">{ext("handoff.boxes.desc")}</div>
            </div>
            <button
              type="button"
              role="switch"
              aria-checked={copyBoxes()}
              disabled={busy()}
              data-testid="handoff-copy-boxes"
              class="session-flags-switch cursor-pointer disabled:opacity-50"
              data-checked={copyBoxes() ? "true" : "false"}
              data-tone="info"
              onClick={() => setCopyBoxes((prev) => !prev)}
            >
              <span class="session-flags-switch-thumb" />
            </button>
          </section>

          <section class="flex flex-col gap-1.5 rounded-xl border border-v2-border-border-muted bg-v2-background-bg-base/70 p-3">
            <label for="handoff-focus-note" class="text-[12px] font-semibold text-v2-text-text-base">
              {ext("handoff.note.label")}
            </label>
            <input
              id="handoff-focus-note"
              type="text"
              disabled={busy()}
              value={note()}
              onInput={(e) => setNote(e.currentTarget.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.isComposing) {
                  e.preventDefault()
                  void submit()
                }
              }}
              placeholder={ext("handoff.note.placeholder")}
              class="w-full rounded-lg border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2.5 py-2 text-[12px] text-v2-text-text-base placeholder:text-v2-text-text-faint focus:border-v2-state-fg-info/60 focus:outline-none disabled:opacity-50"
            />
          </section>

          <Show when={error()}>
            {(message) => (
              <div
                role="alert"
                class="rounded-lg border border-v2-state-fg-error/40 bg-v2-state-fg-error/10 px-3 py-2 text-[12px] text-v2-state-fg-error"
              >
                {message()}
              </div>
            )}
          </Show>
        </div>
      </DialogBody>

      <DialogFooter>
        <div class="flex min-w-0 flex-1 flex-wrap items-center gap-1.5 text-[11px]">
          <span class="inline-flex max-w-full items-center gap-1 truncate rounded-md border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2 py-0.5 text-v2-text-text-muted">
            <span>{ext("handoff.meta.model")}:</span>
            <strong class="truncate font-semibold text-v2-text-text-base">{modelLabel()}</strong>
          </span>
          <span class="inline-flex items-center gap-1 rounded-md border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2 py-0.5 text-v2-text-text-muted">
            <span>{ext("handoff.meta.thinking")}:</span>
            <strong class="font-semibold text-v2-text-text-base">{thinkingLabel()}</strong>
          </span>
          <span class="inline-flex items-center gap-1 rounded-md border border-v2-state-fg-info/40 bg-v2-state-fg-info/12 px-2 py-0.5 text-v2-state-fg-info">
            <span>{ext("handoff.meta.level")}:</span>
            <strong class="font-semibold">{levelTitle(level())}</strong>
          </span>
        </div>

        <div class="flex shrink-0 items-center gap-2">
          <Button variant="neutral" size="normal" disabled={busy()} onClick={() => dialog.close()}>
            {ext("handoff.cancel")}
          </Button>
          <Button variant="contrast" size="normal" disabled={busy()} data-testid="handoff-submit" onClick={() => void submit()}>
            {busy() ? ext("handoff.submitting") : ext("handoff.submit")}
          </Button>
        </div>
      </DialogFooter>
    </Dialog>
  )
}
