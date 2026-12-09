import { createSignal, For, Show, type Accessor } from "solid-js"
import { Tooltip } from "@opencode/ui/tooltip"
import { useExtText } from "@/runtime/i18n/extensions"
import { useLanguage } from "@/runtime/i18n/language"
import { showToast } from "@/shell/notifications/toast"
import { useSessionFlags } from "./session-flags-api"

const LEVELS = [0, 1, 2, 3, 4] as const

export function SessionFlagsControl(props: {
  sessionID?: Accessor<string | undefined>
  draftID?: string
}) {
  const ext = useExtText()
  const language = useLanguage()
  const flags = useSessionFlags(props.sessionID ?? (() => undefined), props.draftID)
  const [busy, setBusy] = createSignal(false)

  const currentLevel = () => (flags.flags().complex.enabled ? Math.max(1, flags.flags().complex.level || 2) : 0)
  const heavySubagent = () => flags.flags().heavy.enabled
  const heavyPrimary = () => flags.flags().heavy.primary

  const applyPatch = async (patch: Parameters<typeof flags.update>[0]) => {
    if (busy()) return
    setBusy(true)
    try {
      await flags.update(patch)
    } catch (err) {
      showToast({
        title: language.t("common.requestFailed"),
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      setBusy(false)
    }
  }

  const selectLevel = (lvl: number) => {
    if (lvl === 0) {
      void applyPatch({ complex: { enabled: false, level: 0, maxDepth: null } })
      return
    }
    void applyPatch({ complex: { enabled: true, level: lvl, maxDepth: null } })
  }

  const levelBadge = (lvl: number) => {
    if (lvl === 0) return ext("flags.complex.off")
    return `L${lvl}`
  }

  const levelDescription = () => {
    const cur = currentLevel()
    const depth = flags.effective().maxDepth
    const label =
      cur === 0
        ? ext("flags.complex.off")
        : ext(`flags.complex.level${cur as 1 | 2 | 3 | 4}`)
    return `${label} · ${ext("flags.complex.depth", { depth })}`
  }

  return (
    <div
      data-component="session-flags-control"
      class="pointer-events-auto inline-flex flex-wrap items-center gap-1 rounded-full border border-v2-border-border-base bg-v2-background-bg-layer-01/95 px-2 py-0.5 shadow-sm backdrop-blur-sm transition-all duration-150"
    >
      <Tooltip value={`${ext("flags.complex.tooltip")} (${levelDescription()})`}>
        <div class="inline-flex items-center gap-0.5" role="group" aria-label={ext("flags.complex.label")}>
          <span class="px-1 text-[11px] font-medium text-v2-text-text-muted">{ext("flags.complex.label")}</span>
          <For each={LEVELS}>
            {(lvl) => {
              const active = () => currentLevel() === lvl
              return (
                <button
                  type="button"
                  disabled={busy()}
                  data-testid={`flag-complex-l${lvl}`}
                  class="rounded-full px-1.5 py-0.5 text-[11px] leading-none transition-all duration-150"
                  classList={{
                    "bg-v2-overlay-simple-overlay-active font-semibold text-v2-text-text-base": active(),
                    "text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base":
                      !active(),
                  }}
                  onClick={() => selectLevel(lvl)}
                >
                  {levelBadge(lvl)}
                </button>
              )
            }}
          </For>
        </div>
      </Tooltip>

      <span class="h-3 w-px bg-v2-border-border-muted" aria-hidden="true" />

      <Tooltip value={ext("flags.heavy.subagentTip")}>
        <button
          type="button"
          disabled={busy()}
          data-testid="flag-heavy-subagent"
          aria-pressed={heavySubagent()}
          class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] leading-none transition-all duration-150"
          classList={{
            "bg-v2-overlay-simple-overlay-active font-medium text-v2-state-fg-success": heavySubagent(),
            "text-v2-text-text-faint hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base":
              !heavySubagent(),
          }}
          onClick={() => void applyPatch({ heavy: { enabled: !heavySubagent() } })}
        >
          <span
            class="size-1.5 rounded-full transition-colors"
            classList={{
              "bg-v2-state-fg-success": heavySubagent(),
              "bg-v2-text-text-faint/40": !heavySubagent(),
            }}
          />
          {ext("flags.heavy.subagent")}
        </button>
      </Tooltip>

      <Tooltip value={ext("flags.heavy.mainTip")}>
        <button
          type="button"
          disabled={busy()}
          data-testid="flag-heavy-primary"
          aria-pressed={heavyPrimary()}
          class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] leading-none transition-all duration-150"
          classList={{
            "bg-v2-state-bg-warning/25 font-semibold text-v2-state-fg-warning": heavyPrimary(),
            "text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base":
              !heavyPrimary(),
          }}
          onClick={() => void applyPatch({ heavy: { primary: !heavyPrimary() } })}
        >
          <Show when={heavyPrimary()}>
            <span class="size-1.5 rounded-full bg-v2-state-fg-warning" />
          </Show>
          {ext("flags.heavy.main")}
        </button>
      </Tooltip>
    </div>
  )
}
