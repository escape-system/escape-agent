import { createMediaQuery } from "@solid-primitives/media"
import { createSignal, For, lazy, Show, Suspense, type Accessor } from "solid-js"
import { Icon } from "@opencode/ui/icon"
import { Tooltip } from "@opencode/ui/tooltip"
import { useExtText } from "@/runtime/i18n/extensions"
import { useLanguage } from "@/runtime/i18n/language"
import { showToast } from "@/shell/notifications/toast"
import { useSessionFlags } from "./session-flags-api"

const MobilePanelDrawer = lazy(async () => {
  const { MobilePanelDrawer } = await import("@/shell/mobile-panel-drawer")
  return { default: MobilePanelDrawer }
})

const LEVELS = [0, 1, 2, 3, 4] as const

export function SessionFlagsControl(props: {
  sessionID?: Accessor<string | undefined>
  draftID?: string
}) {
  const ext = useExtText()
  const language = useLanguage()
  const mobile = createMediaQuery("(max-width: 767px)")
  const flags = useSessionFlags(props.sessionID ?? (() => undefined), props.draftID)
  const [busy, setBusy] = createSignal(false)
  const [drawerOpen, setDrawerOpen] = createSignal(false)
  let triggerRef: HTMLButtonElement | undefined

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

  const heavyCount = () => (heavySubagent() ? 1 : 0) + (heavyPrimary() ? 1 : 0)

  return (
    <Show
      when={!mobile()}
      fallback={
        <div data-component="session-flags-control" data-mode="mobile" class="pointer-events-auto inline-flex shrink-0">
          <button
            ref={triggerRef}
            type="button"
            disabled={busy()}
            data-testid="session-flags-trigger"
            aria-expanded={drawerOpen()}
            aria-label={`${ext("flags.title")}: ${levelDescription()}`}
            class="inline-flex min-h-[34px] items-center gap-1.5 whitespace-nowrap rounded-full border border-v2-border-border-base bg-v2-background-bg-base px-2.5 py-1 text-[12px] font-medium leading-none text-v2-text-text-base shadow-sm transition-colors active:scale-[0.98]"
            onClick={() => setDrawerOpen(true)}
          >
            <Icon name="sliders" size="small" class="shrink-0 text-v2-text-text-muted" />
            <span class="font-semibold">{levelBadge(currentLevel())}</span>
            <Show when={heavySubagent()}>
              <span class="size-2 shrink-0 rounded-full bg-v2-state-fg-success" aria-hidden="true" />
            </Show>
            <Show when={heavyPrimary()}>
              <span class="size-2 shrink-0 rounded-full bg-v2-state-fg-warning" aria-hidden="true" />
            </Show>
            <Show when={heavyCount() > 0}>
              <span class="text-[11px] text-v2-text-text-muted">H{heavyCount()}</span>
            </Show>
          </button>

          <Show when={drawerOpen()}>
            <Suspense>
              <MobilePanelDrawer
                title={ext("flags.title")}
                open={drawerOpen()}
                onOpenChange={setDrawerOpen}
                returnFocus={() => triggerRef}
              >
                <div class="flex flex-col gap-4 pb-4 pt-1">
                  <div class="flex flex-col gap-2">
                    <div class="flex items-center justify-between gap-2 px-1">
                      <span class="text-[13px] font-semibold text-v2-text-text-base">{ext("flags.complex.label")}</span>
                      <span class="text-[12px] text-v2-text-text-muted">{levelDescription()}</span>
                    </div>
                    <div
                      class="grid grid-cols-5 gap-1.5 rounded-xl border border-v2-border-border-muted bg-v2-background-bg-layer-01 p-1"
                      role="group"
                      aria-label={ext("flags.complex.label")}
                    >
                      <For each={LEVELS}>
                        {(lvl) => {
                          const active = () => currentLevel() === lvl
                          return (
                            <button
                              type="button"
                              disabled={busy()}
                              data-testid={`flag-complex-l${lvl}`}
                              aria-pressed={active()}
                              class="flex min-h-[44px] items-center justify-center rounded-lg px-2 text-[13px] transition-colors"
                              classList={{
                                "bg-v2-overlay-simple-overlay-active font-semibold text-v2-text-text-base shadow-xs": active(),
                                "text-v2-text-text-muted active:bg-v2-overlay-simple-overlay-hover": !active(),
                              }}
                              onClick={() => selectLevel(lvl)}
                            >
                              {levelBadge(lvl)}
                            </button>
                          )
                        }}
                      </For>
                    </div>
                    <p class="px-1 text-[12px] leading-relaxed text-v2-text-text-muted">{ext("flags.complex.tooltip")}</p>
                  </div>

                  <div class="flex flex-col gap-2">
                    <button
                      type="button"
                      disabled={busy()}
                      data-testid="flag-heavy-subagent"
                      aria-pressed={heavySubagent()}
                      class="flex min-h-[52px] w-full items-center justify-between gap-3 rounded-xl border px-3.5 py-2.5 text-start transition-colors"
                      classList={{
                        "border-v2-state-fg-success/40 bg-v2-overlay-simple-overlay-active": heavySubagent(),
                        "border-v2-border-border-muted bg-v2-background-bg-layer-01": !heavySubagent(),
                      }}
                      onClick={() => void applyPatch({ heavy: { enabled: !heavySubagent() } })}
                    >
                      <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                        <div class="flex items-center gap-2">
                          <span
                            class="size-2 shrink-0 rounded-full"
                            classList={{
                              "bg-v2-state-fg-success": heavySubagent(),
                              "bg-v2-text-text-faint/40": !heavySubagent(),
                            }}
                          />
                          <span class="text-[13px] font-semibold text-v2-text-text-base">{ext("flags.heavy.subagent")}</span>
                        </div>
                        <span class="text-[12px] leading-snug text-v2-text-text-muted">{ext("flags.heavy.subagentTip")}</span>
                      </div>
                      <span
                        class="shrink-0 rounded-full px-2 py-0.5 text-[11px] font-semibold"
                        classList={{
                          "bg-v2-state-fg-success/15 text-v2-state-fg-success": heavySubagent(),
                          "bg-v2-background-bg-base text-v2-text-text-faint": !heavySubagent(),
                        }}
                      >
                        {heavySubagent() ? ext("flags.on") : ext("flags.off")}
                      </span>
                    </button>

                    <button
                      type="button"
                      disabled={busy()}
                      data-testid="flag-heavy-primary"
                      aria-pressed={heavyPrimary()}
                      class="flex min-h-[52px] w-full items-center justify-between gap-3 rounded-xl border px-3.5 py-2.5 text-start transition-colors"
                      classList={{
                        "border-v2-state-fg-warning/40 bg-v2-state-bg-warning/15": heavyPrimary(),
                        "border-v2-border-border-muted bg-v2-background-bg-layer-01": !heavyPrimary(),
                      }}
                      onClick={() => void applyPatch({ heavy: { primary: !heavyPrimary() } })}
                    >
                      <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                        <div class="flex items-center gap-2">
                          <span
                            class="size-2 shrink-0 rounded-full"
                            classList={{
                              "bg-v2-state-fg-warning": heavyPrimary(),
                              "bg-v2-text-text-faint/40": !heavyPrimary(),
                            }}
                          />
                          <span class="text-[13px] font-semibold text-v2-text-text-base">{ext("flags.heavy.main")}</span>
                        </div>
                        <span class="text-[12px] leading-snug text-v2-text-text-muted">{ext("flags.heavy.mainTip")}</span>
                      </div>
                      <span
                        class="shrink-0 rounded-full px-2 py-0.5 text-[11px] font-semibold"
                        classList={{
                          "bg-v2-state-bg-warning/25 text-v2-state-fg-warning": heavyPrimary(),
                          "bg-v2-background-bg-base text-v2-text-text-faint": !heavyPrimary(),
                        }}
                      >
                        {heavyPrimary() ? ext("flags.on") : ext("flags.off")}
                      </span>
                    </button>
                  </div>
                </div>
              </MobilePanelDrawer>
            </Suspense>
          </Show>
        </div>
      }
    >
      <div
        data-component="session-flags-control"
        class="pointer-events-auto inline-flex items-center gap-1 whitespace-nowrap rounded-full border border-v2-border-border-base bg-v2-background-bg-layer-01/95 px-2 py-0.5 shadow-sm transition-colors duration-150"
      >
        <Tooltip inactive={mobile()} value={`${ext("flags.complex.tooltip")} (${levelDescription()})`}>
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
                    class="rounded-full px-1.5 py-0.5 text-[11px] leading-none transition-colors duration-150"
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

        <Tooltip inactive={mobile()} value={ext("flags.heavy.subagentTip")}>
          <button
            type="button"
            disabled={busy()}
            data-testid="flag-heavy-subagent"
            aria-pressed={heavySubagent()}
            class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] leading-none transition-colors duration-150"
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

        <Tooltip inactive={mobile()} value={ext("flags.heavy.mainTip")}>
          <button
            type="button"
            disabled={busy()}
            data-testid="flag-heavy-primary"
            aria-pressed={heavyPrimary()}
            class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] leading-none transition-colors duration-150"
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
    </Show>
  )
}
