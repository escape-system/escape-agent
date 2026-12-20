import { Button } from "@escape/ui/button"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitleGroup } from "@escape/ui/dialog"
import { createMemo, createSignal, For, Show } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { sessionLabel } from "@/session/title"
import type {
  AutomationAction,
  AutomationInfo,
  AutomationTrigger,
  CreateAutomationInput,
  UpdateAutomationInput,
} from "./api"
import { triggerLabel } from "./format"
import type { AutomationConnection } from "./source"

type TriggerKind = "cron" | "every" | "at" | "event"
type ActionKind = "prompt" | "shell" | "code"
type PromptTargetKind = "session" | "subagent"

const CRON_PRESETS = [
  { labelKey: "automations.form.preset.every15m", value: "*/15 * * * *" },
  { labelKey: "automations.form.preset.hourly", value: "0 * * * *" },
  { labelKey: "automations.form.preset.daily9", value: "0 9 * * *" },
  { labelKey: "automations.form.preset.weekdays9", value: "0 9 * * 1-5" },
] as const

const INTERVAL_PRESETS = ["15 minutes", "30 minutes", "1 hour", "6 hours", "1 day"] as const

const COMMON_TIMEZONES = [
  "UTC",
  "America/New_York",
  "America/Chicago",
  "America/Denver",
  "America/Los_Angeles",
  "Europe/London",
  "Europe/Berlin",
  "Europe/Paris",
  "Asia/Tokyo",
  "Asia/Seoul",
  "Asia/Singapore",
  "Asia/Kolkata",
  "Australia/Sydney",
]

function localTimeZone() {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC"
  } catch {
    return "UTC"
  }
}

function epochToDateTimeLocal(ms: number | undefined): string {
  if (ms === undefined || !Number.isFinite(ms)) return ""
  const date = new Date(ms)
  const pad = (value: number) => String(value).padStart(2, "0")

  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}`
}

function isoToDateTimeLocal(value: string): string {
  if (/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}/.test(value)) return value.slice(0, 16)
  const parsed = Date.parse(value)

  return Number.isNaN(parsed) ? "" : epochToDateTimeLocal(parsed)
}

export function AutomationFormDialog(props: {
  connection: AutomationConnection
  existing?: AutomationInfo
  defaultDirectory?: string
  onSave: (input: { id?: string; create?: CreateAutomationInput; update?: UpdateAutomationInput }) => Promise<unknown>
  onClose: () => void
}) {
  const language = useLanguage()
  const t = language.t
  const existing = props.existing
  const isEdit = !!existing

  const [name, setName] = createSignal(existing?.name ?? "")
  const [directory, setDirectory] = createSignal(
    existing?.directory ?? props.defaultDirectory ?? props.connection.directories[0] ?? "",
  )
  const [triggerKind, setTriggerKind] = createSignal<TriggerKind>(existing?.trigger.type ?? "cron")
  const [cronExpr, setCronExpr] = createSignal(existing?.trigger.type === "cron" ? existing.trigger.cron : "0 9 * * 1-5")
  const [everyExpr, setEveryExpr] = createSignal(existing?.trigger.type === "every" ? existing.trigger.every : "1 hour")
  const [atExpr, setAtExpr] = createSignal(existing?.trigger.type === "at" ? isoToDateTimeLocal(existing.trigger.at) : "")
  const [tz, setTz] = createSignal(existing?.tz ?? localTimeZone())
  const [expires, setExpires] = createSignal(epochToDateTimeLocal(existing?.expires))
  const [clearExpires, setClearExpires] = createSignal(false)

  const [actionKind, setActionKind] = createSignal<ActionKind>(existing?.action.type ?? "prompt")
  const [promptText, setPromptText] = createSignal(existing?.action.type === "prompt" ? existing.action.prompt : "")
  const [targetKind, setTargetKind] = createSignal<PromptTargetKind>(
    existing?.action.type === "prompt" && existing.action.to.subagent ? "subagent" : "session",
  )
  const [targetSession, setTargetSession] = createSignal(
    existing?.action.type === "prompt" && existing.action.to.session ? existing.action.to.session : "",
  )
  const [targetSubagent, setTargetSubagent] = createSignal(
    existing?.action.type === "prompt" && existing.action.to.subagent ? existing.action.to.subagent : "general",
  )
  const [targetModel, setTargetModel] = createSignal(
    existing?.action.type === "prompt" && existing.action.to.model ? existing.action.to.model : "",
  )
  const [shellCommand, setShellCommand] = createSignal(existing?.action.type === "shell" ? existing.action.command : "")

  const [saving, setSaving] = createSignal(false)
  const [error, setError] = createSignal<string>()

  const sessions = createMemo(() => props.connection.ctx.data.session.list().slice(0, 40))

  const timezoneOptions = createMemo(() => {
    const local = localTimeZone()

    return [...new Set([local, tz().trim(), ...COMMON_TIMEZONES].filter(Boolean))]
  })

  const candidateTrigger = createMemo<AutomationTrigger>(() => {
    const zone = tz().trim() || undefined

    if (triggerKind() === "event" && existing?.trigger.type === "event") {
      return existing.trigger
    }

    if (triggerKind() === "at") {
      return { type: "at", at: atExpr().trim(), ...(zone ? { tz: zone } : {}) }
    }

    if (triggerKind() === "every") {
      return { type: "every", every: everyExpr().trim(), ...(zone ? { tz: zone } : {}) }
    }

    return { type: "cron", cron: cronExpr().trim(), ...(zone ? { tz: zone } : {}) }
  })

  const previewSummary = createMemo(() => {
    const trig = candidateTrigger()

    if (trig.type === "cron" && !trig.cron) return ""

    if (trig.type === "every" && !trig.every) return ""

    if (trig.type === "at" && !trig.at) return ""

    return triggerLabel({ trigger: trig, tz: tz().trim() || localTimeZone() }, language)
  })

  const buildAction = (): AutomationAction | string => {
    if (actionKind() === "code") {
      if (existing?.action.type === "code") return existing.action

      return t("automations.form.unsupportedCode")
    }

    if (actionKind() === "shell") {
      const cmd = shellCommand().trim()

      if (!cmd) return t("automations.form.error.commandRequired")

      return { type: "shell", command: cmd }
    }

    const prompt = promptText().trim()

    if (!prompt) return t("automations.form.error.promptRequired")

    if (targetKind() === "subagent") {
      const subagent = targetSubagent().trim()

      if (!subagent) return t("automations.form.error.subagentRequired")
      const model = targetModel().trim()

      return { type: "prompt", prompt, to: { subagent, ...(model ? { model } : {}) } }
    }

    const session = targetSession().trim()

    if (!session) return t("automations.form.error.sessionRequired")

    return { type: "prompt", prompt, to: { session } }
  }

  const handleSubmit = async (event: SubmitEvent) => {
    event.preventDefault()
    setError(undefined)

    const trimmedName = name().trim()

    if (!trimmedName) {
      setError(t("automations.form.error.nameRequired"))

      return
    }

    const trigger = candidateTrigger()

    if (trigger.type === "cron" && !trigger.cron) {
      setError(t("automations.form.error.cronRequired"))

      return
    }

    if (trigger.type === "every" && !trigger.every) {
      setError(t("automations.form.error.intervalRequired"))

      return
    }

    if (trigger.type === "at" && !trigger.at) {
      setError(t("automations.form.error.atRequired"))

      return
    }

    if (triggerKind() === "event" && existing?.trigger.type !== "event") {
      setError(t("automations.form.unsupportedEvent"))

      return
    }

    const action = buildAction()

    if (typeof action === "string") {
      setError(action)

      return
    }

    const expiresText = expires().trim()
    let expiresMs: number | undefined

    if (expiresText) {
      const parsed = Date.parse(expiresText)

      if (Number.isNaN(parsed)) {
        setError(t("automations.form.error.invalidExpires"))

        return
      }

      expiresMs = parsed
    }

    setSaving(true)

    try {
      const dir = directory().trim()

      if (isEdit && existing) {
        const update: UpdateAutomationInput = {
          name: trimmedName,
          trigger,
          action,
          ...(expiresMs !== undefined ? { expires: expiresMs } : clearExpires() ? { clearExpires: true } : {}),
        }
        await props.onSave({ id: existing.id, update })
      } else {
        const create: CreateAutomationInput = {
          name: trimmedName,
          ...(dir ? { directory: dir } : {}),
          trigger,
          action,
          ...(expiresMs !== undefined ? { expires: expiresMs } : {}),
        }
        await props.onSave({ create })
      }

      props.onClose()
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setSaving(false)
    }
  }

  return (
    <Dialog containerClass="!w-[min(calc(100vw-24px),560px)] !max-h-[min(calc(100vh-24px),760px)]">
      <form class="flex min-h-0 flex-1 flex-col" onSubmit={(event) => void handleSubmit(event)}>
        <DialogHeader closeLabel={t("common.close")}>
          <DialogTitleGroup
            title={t(isEdit ? "automations.form.editTitle" : "automations.form.createTitle")}
            description={t("automations.form.description")}
          />
        </DialogHeader>

        <DialogBody class="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-5 py-4">
          <Show when={error()}>
            {(message) => (
              <div
                role="alert"
                class="rounded-[6px] border-[0.5px] border-v2-state-fg-danger/40 bg-v2-background-bg-layer-01 px-3 py-2 text-[12px] leading-5 text-v2-state-fg-danger"
              >
                {message()}
              </div>
            )}
          </Show>

          <label class="flex flex-col gap-1.5">
            <span class="text-[12px] font-medium text-v2-text-text-muted">{t("automations.form.name")}</span>
            <input
              type="text"
              class="automations-field-input"
              placeholder={t("automations.form.namePlaceholder")}
              value={name()}
              onInput={(event) => setName(event.currentTarget.value)}
              autofocus
              required
            />
          </label>

          <Show when={!isEdit}>
            <label class="flex flex-col gap-1.5">
              <span class="text-[12px] font-medium text-v2-text-text-muted">{t("automations.form.directory")}</span>
              <input
                type="text"
                class="automations-field-input font-mono text-[12px]"
                placeholder="/path/to/repo"
                value={directory()}
                onInput={(event) => setDirectory(event.currentTarget.value)}
              />
            </label>
          </Show>

          <div class="flex flex-col gap-2">
            <span class="text-[12px] font-medium text-v2-text-text-muted">{t("automations.form.trigger")}</span>
            <div class="flex flex-wrap gap-1.5" role="group" aria-label={t("automations.form.trigger")}>
              <For
                each={[
                  { id: "cron" as const, label: t("automations.form.trigger.cron"), disabled: false },
                  { id: "every" as const, label: t("automations.form.trigger.every"), disabled: false },
                  { id: "at" as const, label: t("automations.form.trigger.at"), disabled: false },
                  {
                    id: "event" as const,
                    label: t("automations.form.trigger.event"),
                    disabled: existing?.trigger.type !== "event",
                  },
                ]}
              >
                {(option) => (
                  <button
                    type="button"
                    disabled={option.disabled}
                    aria-pressed={triggerKind() === option.id}
                    onClick={() => setTriggerKind(option.id)}
                    class="rounded-[6px] border-[0.5px] px-2.5 py-1 text-[12px] font-medium transition-colors disabled:cursor-not-allowed disabled:opacity-45"
                    classList={{
                      "border-v2-border-border-focus bg-v2-background-bg-layer-03 text-v2-text-text-base":
                        triggerKind() === option.id,
                      "border-v2-border-border-muted bg-v2-background-bg-layer-01 text-v2-text-text-muted hover:text-v2-text-text-base":
                        triggerKind() !== option.id,
                    }}
                  >
                    {option.label}
                  </button>
                )}
              </For>
            </div>
            <Show when={existing?.trigger.type !== "event"}>
              <p class="text-[11px] leading-4 text-v2-text-text-faint">{t("automations.form.unsupportedEvent")}</p>
            </Show>

            <Show when={triggerKind() === "cron"}>
              <div class="flex flex-col gap-2">
                <input
                  type="text"
                  class="automations-field-input font-mono text-[12px]"
                  placeholder="0 9 * * 1-5"
                  value={cronExpr()}
                  onInput={(event) => setCronExpr(event.currentTarget.value)}
                />
                <div class="flex flex-wrap gap-1.5">
                  <For each={CRON_PRESETS}>
                    {(preset) => (
                      <button
                        type="button"
                        onClick={() => setCronExpr(preset.value)}
                        class="rounded-[5px] border-[0.5px] border-v2-border-border-muted px-2 py-0.5 text-[11px] text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base"
                      >
                        {t(preset.labelKey)}
                      </button>
                    )}
                  </For>
                </div>
              </div>
            </Show>

            <Show when={triggerKind() === "every"}>
              <div class="flex flex-col gap-2">
                <input
                  type="text"
                  class="automations-field-input"
                  placeholder="15 minutes"
                  value={everyExpr()}
                  onInput={(event) => setEveryExpr(event.currentTarget.value)}
                />
                <div class="flex flex-wrap gap-1.5">
                  <For each={INTERVAL_PRESETS}>
                    {(preset) => (
                      <button
                        type="button"
                        onClick={() => setEveryExpr(preset)}
                        class="rounded-[5px] border-[0.5px] border-v2-border-border-muted px-2 py-0.5 text-[11px] text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base"
                      >
                        {preset}
                      </button>
                    )}
                  </For>
                </div>
              </div>
            </Show>

            <Show when={triggerKind() === "at"}>
              <input
                type="datetime-local"
                class="automations-field-input"
                value={atExpr()}
                onInput={(event) => setAtExpr(event.currentTarget.value)}
              />
            </Show>

            <Show when={triggerKind() === "event" && existing?.trigger.type === "event"}>
              <div class="rounded-[6px] border-[0.5px] border-v2-border-border-muted bg-v2-background-bg-layer-01 px-3 py-2 text-[12px] text-v2-text-text-muted">
                {previewSummary()} ({t("automations.form.readOnlyTrigger")})
              </div>
            </Show>

            <Show when={previewSummary() && triggerKind() !== "event"}>
              <p class="text-[12px] text-v2-text-text-muted">
                {t("automations.form.preview")}: <span class="text-v2-text-text-base">{previewSummary()}</span>
              </p>
            </Show>
          </div>

          <div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <label class="flex flex-col gap-1.5">
              <span class="text-[12px] font-medium text-v2-text-text-muted">{t("automations.form.timezone")}</span>
              <input
                type="text"
                list="automations-tz-list"
                class="automations-field-input font-mono text-[12px]"
                value={tz()}
                onInput={(event) => setTz(event.currentTarget.value)}
              />
              <datalist id="automations-tz-list">
                <For each={timezoneOptions()}>{(zone) => <option value={zone} />}</For>
              </datalist>
            </label>

            <div class="flex flex-col gap-1.5">
              <div class="flex items-center justify-between gap-2">
                <span class="text-[12px] font-medium text-v2-text-text-muted">{t("automations.form.expires")}</span>
                <Show when={expires() || (isEdit && existing?.expires !== undefined && !clearExpires())}>
                  <button
                    type="button"
                    onClick={() => {
                      setExpires("")
                      setClearExpires(true)
                    }}
                    class="text-[11px] text-v2-text-text-faint hover:text-v2-text-text-base"
                  >
                    {t("automations.form.clearExpires")}
                  </button>
                </Show>
              </div>
              <input
                type="datetime-local"
                class="automations-field-input"
                value={expires()}
                onInput={(event) => {
                  setExpires(event.currentTarget.value)
                  setClearExpires(false)
                }}
              />
            </div>
          </div>

          <div class="flex flex-col gap-2">
            <span class="text-[12px] font-medium text-v2-text-text-muted">{t("automations.action")}</span>
            <div class="flex flex-wrap gap-1.5" role="group" aria-label={t("automations.action")}>
              <For
                each={[
                  { id: "prompt" as const, label: t("automations.form.action.prompt"), disabled: false },
                  { id: "shell" as const, label: t("automations.form.action.shell"), disabled: false },
                  {
                    id: "code" as const,
                    label: t("automations.form.action.code"),
                    disabled: existing?.action.type !== "code",
                  },
                ]}
              >
                {(option) => (
                  <button
                    type="button"
                    disabled={option.disabled}
                    aria-pressed={actionKind() === option.id}
                    onClick={() => setActionKind(option.id)}
                    class="rounded-[6px] border-[0.5px] px-2.5 py-1 text-[12px] font-medium transition-colors disabled:cursor-not-allowed disabled:opacity-45"
                    classList={{
                      "border-v2-border-border-focus bg-v2-background-bg-layer-03 text-v2-text-text-base":
                        actionKind() === option.id,
                      "border-v2-border-border-muted bg-v2-background-bg-layer-01 text-v2-text-text-muted hover:text-v2-text-text-base":
                        actionKind() !== option.id,
                    }}
                  >
                    {option.label}
                  </button>
                )}
              </For>
            </div>
            <Show when={existing?.action.type !== "code"}>
              <p class="text-[11px] leading-4 text-v2-text-text-faint">{t("automations.form.unsupportedCode")}</p>
            </Show>

            <Show when={actionKind() === "prompt"}>
              <div class="flex flex-col gap-2.5">
                <div class="flex gap-1.5">
                  <button
                    type="button"
                    aria-pressed={targetKind() === "session"}
                    onClick={() => setTargetKind("session")}
                    class="rounded-[5px] border-[0.5px] px-2 py-0.5 text-[11px] font-medium"
                    classList={{
                      "border-v2-border-border-focus bg-v2-background-bg-layer-03 text-v2-text-text-base":
                        targetKind() === "session",
                      "border-v2-border-border-muted text-v2-text-text-muted": targetKind() !== "session",
                    }}
                  >
                    {t("automations.form.target.session")}
                  </button>
                  <button
                    type="button"
                    aria-pressed={targetKind() === "subagent"}
                    onClick={() => setTargetKind("subagent")}
                    class="rounded-[5px] border-[0.5px] px-2 py-0.5 text-[11px] font-medium"
                    classList={{
                      "border-v2-border-border-focus bg-v2-background-bg-layer-03 text-v2-text-text-base":
                        targetKind() === "subagent",
                      "border-v2-border-border-muted text-v2-text-text-muted": targetKind() !== "subagent",
                    }}
                  >
                    {t("automations.form.target.subagent")}
                  </button>
                </div>

                <Show when={targetKind() === "session"}>
                  <label class="flex flex-col gap-1">
                    <span class="text-[11px] text-v2-text-text-faint">{t("automations.form.sessionID")}</span>
                    <input
                      type="text"
                      list="automations-session-list"
                      class="automations-field-input font-mono text-[12px]"
                      placeholder="ses_..."
                      value={targetSession()}
                      onInput={(event) => setTargetSession(event.currentTarget.value)}
                    />
                    <datalist id="automations-session-list">
                      <For each={sessions()}>
                        {(session) => <option value={session.id}>{sessionLabel(session)}</option>}
                      </For>
                    </datalist>
                  </label>
                </Show>

                <Show when={targetKind() === "subagent"}>
                  <div class="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                    <label class="flex flex-col gap-1">
                      <span class="text-[11px] text-v2-text-text-faint">{t("automations.form.subagent")}</span>
                      <input
                        type="text"
                        class="automations-field-input font-mono text-[12px]"
                        placeholder="general"
                        value={targetSubagent()}
                        onInput={(event) => setTargetSubagent(event.currentTarget.value)}
                      />
                    </label>
                    <label class="flex flex-col gap-1">
                      <span class="text-[11px] text-v2-text-text-faint">{t("automations.form.modelOptional")}</span>
                      <input
                        type="text"
                        class="automations-field-input font-mono text-[12px]"
                        placeholder="provider/model"
                        value={targetModel()}
                        onInput={(event) => setTargetModel(event.currentTarget.value)}
                      />
                    </label>
                  </div>
                </Show>

                <textarea
                  rows={4}
                  class="automations-field-textarea"
                  placeholder={t("automations.form.promptPlaceholder")}
                  value={promptText()}
                  onInput={(event) => setPromptText(event.currentTarget.value)}
                />
              </div>
            </Show>

            <Show when={actionKind() === "shell"}>
              <textarea
                rows={3}
                class="automations-field-textarea font-mono text-[12px]"
                placeholder={t("automations.form.shellPlaceholder")}
                value={shellCommand()}
                onInput={(event) => setShellCommand(event.currentTarget.value)}
              />
            </Show>

            <Show when={actionKind() === "code" && existing?.action.type === "code"}>
              <div class="rounded-[6px] border-[0.5px] border-v2-border-border-muted bg-v2-background-bg-layer-01 px-3 py-2 text-[12px] text-v2-text-text-muted">
                {t("automations.form.readOnlyAction")}
              </div>
            </Show>
          </div>
        </DialogBody>

        <DialogFooter>
          <Button type="button" variant="ghost" disabled={saving()} onClick={props.onClose}>
            {t("common.cancel")}
          </Button>
          <Button type="submit" variant="neutral" disabled={saving()}>
            {t(saving() ? "automations.form.saving" : isEdit ? "automations.form.save" : "automations.form.create")}
          </Button>
        </DialogFooter>
      </form>
    </Dialog>
  )
}
