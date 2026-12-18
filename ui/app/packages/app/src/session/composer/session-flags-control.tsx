import { createMediaQuery } from "@solid-primitives/media"
import { createSignal, For, lazy, Show, Suspense, type Accessor, type ComponentProps } from "solid-js"
import { Icon } from "@escape/ui/icon"
import { Popover } from "@escape/ui/popover"
import { useExtText } from "@/runtime/i18n/extensions"
import { useLanguage } from "@/runtime/i18n/language"
import { showToast } from "@/shell/notifications/toast"
import { useSessionFlags, type RootToolsMode } from "./session-flags-api"

const MobilePanelDrawer = lazy(async () => {
  const { MobilePanelDrawer } = await import("@/shell/mobile-panel-drawer")
  return { default: MobilePanelDrawer }
})

const LEVELS = [0, 1, 2, 3, 4] as const
const ROOT_TOOL_MODES: readonly RootToolsMode[] = ["full", "readonly", "orchestrator"]

export function SessionFlagsControl(props: {
  sessionID?: Accessor<string | undefined>
  draftID?: string
}) {
  const ext = useExtText()
  const language = useLanguage()
  const mobile = createMediaQuery("(max-width: 767px)")
  const flags = useSessionFlags(props.sessionID ?? (() => undefined), props.draftID)
  const [busy, setBusy] = createSignal(false)
  const [open, setOpen] = createSignal(false)
  let triggerRef: HTMLButtonElement | undefined

  const currentLevel = () => (flags.flags().complex.enabled ? Math.max(1, flags.flags().complex.level || 2) : 0)
  const eff = () => flags.effective()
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

  const levelLabel = () => {
    const cur = currentLevel()
    return cur === 0 ? ext("flags.complex.off") : ext(`flags.complex.level${cur as 1 | 2 | 3 | 4}`)
  }

  const levelHint = () => ext(`flags.complex.l${currentLevel() as 0 | 1 | 2 | 3 | 4}Hint`)

  const rootToolsLabel = (mode: RootToolsMode) => ext(`flags.rootTools.${mode}`)
  const rootToolsShort = (mode: RootToolsMode) => ext(`flags.rootTools.${mode}Short`)
  const rootToolsTip = (mode: RootToolsMode) => ext(`flags.rootTools.${mode}Tip`)

  const heavySummary = () => {
    const parts: string[] = []
    if (heavySubagent()) parts.push(ext("flags.heavy.subagent"))
    if (heavyPrimary()) parts.push(ext("flags.heavy.main"))
    return parts.length > 0 ? parts.join(" + ") : ext("flags.off")
  }

  const heavyCount = () => (heavySubagent() ? 1 : 0) + (heavyPrimary() ? 1 : 0)

  const summaryLine = () =>
    ext("flags.summary.line", {
      root: rootToolsLabel(eff().rootTools),
      depth: eff().maxDepth,
      foreman: eff().foremanEnabled ? ext("flags.on") : ext("flags.off"),
      heavy: heavySummary(),
    })

  const renderSourceBadge = (
    source: "auto" | "manual",
    testId: string,
    onReset: () => void,
  ) => (
    <div class="flex items-center gap-1.5">
      <span
        data-testid={testId}
        class="rounded-full px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide"
        classList={{
          "bg-v2-background-bg-base text-v2-text-text-muted border border-v2-border-border-muted": source === "auto",
          "bg-v2-state-bg-info/20 text-v2-state-fg-info": source === "manual",
        }}
      >
        {source === "auto" ? ext("flags.source.auto") : ext("flags.source.manual")}
      </span>
      <Show when={source === "manual"}>
        <button
          type="button"
          disabled={busy()}
          data-testid={`${testId}-reset`}
          class="text-[11px] font-medium text-v2-text-text-muted underline-offset-2 transition-colors hover:text-v2-text-text-base hover:underline"
          onClick={onReset}
        >
          {ext("flags.source.reset")}
        </button>
      </Show>
    </div>
  )

  const panelBody = () => (
    <div class="flex flex-col gap-3.5 text-start" data-testid="session-flags-panel">
      {/* 1. Complexity level */}
      <div class="flex flex-col gap-1.5">
        <div class="flex items-center justify-between gap-2 px-0.5">
          <span class="text-[12px] font-semibold text-v2-text-text-base">{ext("flags.complex.label")}</span>
          <span class="text-[11px] tabular-nums text-v2-text-text-muted">
            {levelLabel()} · {ext("flags.complex.depth", { depth: eff().maxDepth })} ·{" "}
            {ext("flags.complex.children", { count: eff().maxChildren })}
          </span>
        </div>
        <div
          class="grid grid-cols-5 gap-1 rounded-xl border border-v2-border-border-muted bg-v2-background-bg-layer-01 p-1"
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
                  class="flex min-h-[34px] items-center justify-center rounded-lg px-2 text-[12px] transition-colors"
                  classList={{
                    "bg-v2-overlay-simple-overlay-active font-semibold text-v2-text-text-base shadow-xs": active(),
                    "text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base": !active(),
                  }}
                  onClick={() => selectLevel(lvl)}
                >
                  {levelBadge(lvl)}
                </button>
              )
            }}
          </For>
        </div>
        <p class="px-0.5 text-[11px] leading-relaxed text-v2-text-text-muted">{levelHint()}</p>
      </div>

      {/* 2. Main agent tool access (3-way) */}
      <div class="flex flex-col gap-1.5">
        <div class="flex items-center justify-between gap-2 px-0.5">
          <span class="text-[12px] font-semibold text-v2-text-text-base">{ext("flags.rootTools.label")}</span>
          {renderSourceBadge(eff().rootToolsSource, "flag-root-tools-source", () =>
            void applyPatch({ rootTools: null }),
          )}
        </div>
        <div
          class="grid grid-cols-3 gap-1 rounded-xl border border-v2-border-border-muted bg-v2-background-bg-layer-01 p-1"
          role="group"
          aria-label={ext("flags.rootTools.label")}
        >
          <For each={ROOT_TOOL_MODES}>
            {(mode) => {
              const active = () => eff().rootTools === mode
              return (
                <button
                  type="button"
                  disabled={busy()}
                  data-testid={`flag-root-tools-${mode}`}
                  aria-pressed={active()}
                  class="flex min-h-[34px] items-center justify-center rounded-lg px-2 text-[12px] transition-colors"
                  classList={{
                    "bg-v2-overlay-simple-overlay-active font-semibold text-v2-text-text-base shadow-xs": active(),
                    "text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base": !active(),
                  }}
                  onClick={() => void applyPatch({ rootTools: mode })}
                >
                  {rootToolsLabel(mode)}
                </button>
              )
            }}
          </For>
        </div>
        <p class="px-0.5 text-[11px] leading-relaxed text-v2-text-text-muted">{rootToolsTip(eff().rootTools)}</p>
      </div>

      {/* 3. Foreman conveyor toggle (multi-instance) */}
      <div class="flex flex-col gap-1.5">
        <div class="flex items-center justify-between gap-2 px-0.5">
          <span class="text-[12px] font-semibold text-v2-text-text-base">{ext("flags.foreman.label")}</span>
          {renderSourceBadge(eff().foremanSource, "flag-foreman-source", () =>
            void applyPatch({ foreman: { enabled: null } }),
          )}
        </div>
        <button
          type="button"
          disabled={busy()}
          data-testid="flag-foreman-enabled"
          aria-pressed={eff().foremanEnabled}
          class="flex min-h-[48px] w-full items-center justify-between gap-3 rounded-xl border px-3 py-2 text-start transition-colors"
          classList={{
            "border-v2-state-fg-info/40 bg-v2-state-bg-info/10": eff().foremanEnabled,
            "border-v2-border-border-muted bg-v2-background-bg-layer-01": !eff().foremanEnabled,
          }}
          onClick={() => void applyPatch({ foreman: { enabled: !eff().foremanEnabled } })}
        >
          <div class="flex min-w-0 flex-1 flex-col gap-0.5">
            <div class="flex items-center gap-2">
              <span
                class="size-2 shrink-0 rounded-full"
                classList={{
                  "bg-v2-state-fg-info": eff().foremanEnabled,
                  "bg-v2-text-text-faint/40": !eff().foremanEnabled,
                }}
              />
              <span class="text-[12px] font-semibold text-v2-text-text-base">{ext("flags.foreman.label")}</span>
            </div>
            <span class="text-[11px] leading-snug text-v2-text-text-muted">
              {eff().foremanEnabled ? ext("flags.foreman.tipOn") : ext("flags.foreman.tipOff")}
            </span>
          </div>
          <span
            class="shrink-0 rounded-full px-2 py-0.5 text-[11px] font-semibold"
            classList={{
              "bg-v2-state-bg-info/25 text-v2-state-fg-info": eff().foremanEnabled,
              "bg-v2-background-bg-base text-v2-text-text-faint": !eff().foremanEnabled,
            }}
          >
            {eff().foremanEnabled ? ext("flags.on") : ext("flags.off")}
          </span>
        </button>
      </div>

      {/* 4. Heavy toggles */}
      <div class="flex flex-col gap-1.5">
        <span class="px-0.5 text-[12px] font-semibold text-v2-text-text-base">{ext("flags.heavy.section")}</span>
        <div class="flex flex-col gap-2">
          <button
            type="button"
            disabled={busy()}
            data-testid="flag-heavy-subagent"
            aria-pressed={heavySubagent()}
            class="flex min-h-[48px] w-full items-center justify-between gap-3 rounded-xl border px-3 py-2 text-start transition-colors"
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
                <span class="text-[12px] font-semibold text-v2-text-text-base">{ext("flags.heavy.subagent")}</span>
              </div>
              <span class="text-[11px] leading-snug text-v2-text-text-muted">{ext("flags.heavy.subagentTip")}</span>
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
            class="flex min-h-[48px] w-full items-center justify-between gap-3 rounded-xl border px-3 py-2 text-start transition-colors"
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
                <span class="text-[12px] font-semibold text-v2-text-text-base">{ext("flags.heavy.main")}</span>
              </div>
              <span class="text-[11px] leading-snug text-v2-text-text-muted">{ext("flags.heavy.mainTip")}</span>
              <Show when={heavyPrimary() && eff().rootTools === "orchestrator"}>
                <span
                  data-testid="flag-heavy-orchestrator-note"
                  class="text-[11px] font-medium leading-snug text-v2-state-fg-warning"
                >
                  {ext("flags.heavy.orchestratorNote")}
                </span>
              </Show>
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

      {/* 5. Live effective summary */}
      <div class="rounded-lg border border-v2-border-border-muted bg-v2-background-bg-base px-2.5 py-2">
        <div class="text-[10px] font-semibold uppercase tracking-wide text-v2-text-text-faint">
          {ext("flags.summary.label")}
        </div>
        <div data-testid="flag-effective-summary" class="mt-0.5 text-[11px] font-medium text-v2-text-text-base">
          {summaryLine()}
        </div>
      </div>
    </div>
  )

  const triggerContent = () => (
    <>
      <Icon name="sliders" size="small" class="shrink-0 text-v2-text-text-muted" />
      <span class="font-semibold">{levelBadge(currentLevel())}</span>
      <span class="h-3 w-px bg-v2-border-border-muted" aria-hidden="true" />
      <span class="text-[11px] text-v2-text-text-muted">{rootToolsShort(eff().rootTools)}</span>
      <Show when={eff().foremanEnabled}>
        <span
          class="rounded bg-v2-state-bg-info/20 px-1 py-px text-[10px] font-semibold leading-none text-v2-state-fg-info"
          aria-hidden="true"
        >
          {ext("flags.foreman.short")}
        </span>
      </Show>
      <Show when={heavySubagent()}>
        <span class="size-1.5 shrink-0 rounded-full bg-v2-state-fg-success" aria-hidden="true" />
      </Show>
      <Show when={heavyPrimary()}>
        <span class="size-1.5 shrink-0 rounded-full bg-v2-state-fg-warning" aria-hidden="true" />
      </Show>
      <Show when={heavyCount() > 0}>
        <span class="text-[11px] text-v2-text-text-muted">H{heavyCount()}</span>
      </Show>
    </>
  )

  createEffect(() => {
    mobile()
    setOpen(false)
  })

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
            aria-haspopup="dialog"
            aria-expanded={open()}
            aria-label={`${ext("flags.title")}: ${summaryLine()}`}
            class="inline-flex min-h-[34px] items-center gap-1.5 whitespace-nowrap rounded-full border border-v2-border-border-base bg-v2-background-bg-base px-2.5 py-1 text-[12px] font-medium leading-none text-v2-text-text-base shadow-sm transition-colors active:scale-[0.98]"
            onClick={() => setOpen(true)}
          >
            {triggerContent()}
          </button>

          <Show when={open()}>
            <Suspense>
              <MobilePanelDrawer
                title={ext("flags.title")}
                open={open()}
                onOpenChange={setOpen}
                returnFocus={() => triggerRef}
              >
                <div class="pb-4 pt-1">{panelBody()}</div>
              </MobilePanelDrawer>
            </Suspense>
          </Show>
        </div>
      }
    >
      <div data-component="session-flags-control" class="pointer-events-auto inline-flex shrink-0">
        <Popover
          open={open()}
          onOpenChange={setOpen}
          placement="top-start"
          gutter={8}
          portal
          title={ext("flags.title")}
          class="w-[380px] max-w-[calc(100vw-24px)]"
          triggerAs="button"
          trigger={triggerContent()}
          triggerProps={
            {
              type: "button",
              disabled: busy(),
              "data-testid": "session-flags-trigger",
              "aria-label": `${ext("flags.title")}: ${summaryLine()}`,
              class:
                "inline-flex items-center gap-1.5 whitespace-nowrap rounded-full border border-v2-border-border-base bg-v2-background-bg-layer-01/95 px-2.5 py-1 text-[12px] font-medium leading-none text-v2-text-text-base shadow-sm transition-colors duration-150 hover:bg-v2-overlay-simple-overlay-hover",
            } as ComponentProps<"button"> & { "data-testid": string }
          }
        >
          <div class="pt-1">{panelBody()}</div>
        </Popover>
      </div>
    </Show>
  )
}
