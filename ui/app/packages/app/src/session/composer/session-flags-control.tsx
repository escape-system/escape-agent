import { createMediaQuery } from "@solid-primitives/media"
import { createEffect, createSignal, For, lazy, on, onCleanup, Show, Suspense, type Accessor } from "solid-js"
import { Button } from "@escape/ui/button"
import { useDialog } from "@escape/ui/context/dialog"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitleGroup } from "@escape/ui/dialog"
import { Icon } from "@escape/ui/icon"
import { useExtText } from "@/runtime/i18n/extensions"
import { useLanguage } from "@/runtime/i18n/language"
import { showToast } from "@/shell/notifications/toast"
import { useSessionFlags, type RootToolsMode } from "./session-flags-api"
import "./session-flags-control.css"

const MobilePanelDrawer = lazy(async () => {
  const { MobilePanelDrawer } = await import("@/shell/mobile-panel-drawer")
  return { default: MobilePanelDrawer }
})

const LEVELS = [0, 1, 2, 3, 4] as const
const ROOT_TOOL_MODES: readonly RootToolsMode[] = ["full", "readonly", "orchestrator"]

const ROOT_TOOL_ICONS = {
  full: "code-slash",
  readonly: "outline-eye",
  orchestrator: "branch-out",
} as const

function ToggleSwitch(props: { checked: boolean; tone: "info" | "success" | "warning" }) {
  return (
    <span
      class="session-flags-switch"
      data-checked={props.checked ? "true" : "false"}
      data-tone={props.tone}
      aria-hidden="true"
    >
      <span class="session-flags-switch-thumb" />
    </span>
  )
}

export function SessionFlagsControl(props: {
  sessionID?: Accessor<string | undefined>
  draftID?: string
}) {
  const ext = useExtText()
  const language = useLanguage()
  const dialog = useDialog()
  const mobile = createMediaQuery("(max-width: 767px)")
  const flags = useSessionFlags(props.sessionID ?? (() => undefined), props.draftID)
  const [busy, setBusy] = createSignal(false)
  const [open, setOpen] = createSignal(false)
  let triggerRef: HTMLButtonElement | undefined
  const dialogID = `session-flags-${props.draftID ?? "session"}`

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

  const levelBadge = (lvl: number) => (lvl === 0 ? ext("flags.complex.off") : `L${lvl}`)
  const levelTier = (lvl: number) => ext(`flags.complex.tier${lvl as 0 | 1 | 2 | 3 | 4}`)
  const levelDepth = (lvl: number) => (lvl === 0 ? 1 : lvl + 1)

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
    <div class="flex shrink-0 items-center gap-1.5">
      <span
        data-testid={testId}
        class="rounded-full px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide"
        classList={{
          "border border-v2-border-border-muted bg-v2-background-bg-base text-v2-text-text-muted": source === "auto",
          "bg-v2-state-fg-info/15 text-v2-state-fg-info": source === "manual",
        }}
      >
        {source === "auto" ? ext("flags.source.auto") : ext("flags.source.manual")}
      </span>
      <Show when={source === "manual"}>
        <button
          type="button"
          disabled={busy()}
          data-testid={`${testId}-reset`}
          class="inline-flex items-center gap-1 rounded px-1 py-0.5 text-[11px] font-medium text-v2-text-text-muted transition-colors hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base disabled:opacity-50"
          onClick={onReset}
        >
          <Icon name="outline-reset" size="small" class="size-3 shrink-0" />
          <span>{ext("flags.source.reset")}</span>
        </button>
      </Show>
    </div>
  )

  const renderSummaryChips = () => (
    <div
      data-testid="flag-effective-summary"
      aria-label={summaryLine()}
      class="flex flex-wrap items-center gap-1.5 text-[11px]"
    >
      <span class="inline-flex items-center gap-1 rounded-md border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2 py-0.5 text-v2-text-text-muted">
        <span>{ext("flags.summary.root")}:</span>
        <strong class="font-semibold text-v2-text-text-base">{rootToolsLabel(eff().rootTools)}</strong>
      </span>
      <span class="inline-flex items-center gap-1 rounded-md border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2 py-0.5 tabular-nums text-v2-text-text-muted">
        <span>{ext("flags.summary.depth")}:</span>
        <strong class="font-semibold text-v2-text-text-base">{eff().maxDepth}</strong>
      </span>
      <span class="inline-flex items-center gap-1 rounded-md border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2 py-0.5 tabular-nums text-v2-text-text-muted">
        <span>{ext("flags.summary.children")}:</span>
        <strong class="font-semibold text-v2-text-text-base">{eff().maxChildren}</strong>
      </span>
      <span
        class="inline-flex items-center gap-1 rounded-md border px-2 py-0.5"
        classList={{
          "border-v2-state-fg-info/40 bg-v2-state-fg-info/12 text-v2-state-fg-info": eff().foremanEnabled,
          "border-v2-border-border-muted bg-v2-background-bg-layer-01 text-v2-text-text-muted": !eff().foremanEnabled,
        }}
      >
        <span>{ext("flags.summary.foreman")}:</span>
        <strong class="font-semibold">{eff().foremanEnabled ? ext("flags.on") : ext("flags.off")}</strong>
      </span>
      <span class="inline-flex items-center gap-1 rounded-md border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2 py-0.5 text-v2-text-text-muted">
        <span>{ext("flags.summary.heavy")}:</span>
        <strong class="font-semibold text-v2-text-text-base">{heavySummary()}</strong>
      </span>
    </div>
  )

  const panelBody = (compactMobile: boolean) => (
    <div class={compactMobile ? "flex flex-col gap-3 text-start" : "flex flex-col gap-2.5 text-start"} data-testid="session-flags-panel">
      {/* Row 1: Complexity level — full width horizontal tier cards */}
      <section class="flex flex-col gap-2 rounded-xl border border-v2-border-border-muted bg-v2-background-bg-base/70 p-3">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <span class="text-[12px] font-semibold text-v2-text-text-base">{ext("flags.complex.label")}</span>
            <span class="rounded-full bg-v2-overlay-simple-overlay-active px-2 py-0.5 text-[10px] font-semibold text-v2-text-text-base">
              {levelLabel()}
            </span>
          </div>
          <div class="flex flex-wrap items-center gap-1.5 text-[11px] tabular-nums">
            <span class="rounded-md border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2 py-0.5 text-v2-text-text-muted">
              {ext("flags.complex.depth", { depth: eff().maxDepth })}
            </span>
            <span class="rounded-md border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2 py-0.5 text-v2-text-text-muted">
              {ext("flags.complex.children", { count: eff().maxChildren })}
            </span>
            <span
              class="rounded-md border px-2 py-0.5 font-medium"
              classList={{
                "border-v2-state-fg-success/40 bg-v2-state-fg-success/10 text-v2-state-fg-success":
                  eff().organizerAllowed,
                "border-v2-border-border-muted bg-v2-background-bg-layer-01 text-v2-text-text-faint":
                  !eff().organizerAllowed,
              }}
            >
              {eff().organizerAllowed ? ext("flags.complex.organizerReady") : ext("flags.complex.organizerLocked")}
            </span>
          </div>
        </div>

        <div
          class="grid grid-cols-5 gap-1.5"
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
                  class={
                    compactMobile
                      ? "relative flex min-h-[44px] flex-col items-center justify-center gap-0.5 rounded-lg border px-1.5 py-1.5 text-center transition-all disabled:opacity-50"
                      : "relative flex min-h-[46px] flex-col items-center justify-center gap-0.5 rounded-lg border px-2 py-1.5 text-center transition-all disabled:opacity-50"
                  }
                  classList={{
                    "border-v2-state-fg-info/60 bg-v2-state-fg-info/12 text-v2-text-text-base shadow-xs": active(),
                    "border-v2-border-border-muted bg-v2-background-bg-layer-01 text-v2-text-text-muted hover:border-v2-border-border-base hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base":
                      !active(),
                  }}
                  onClick={() => selectLevel(lvl)}
                >
                  <span class="flex items-center gap-1 text-[12px] font-semibold leading-tight">
                    <span>{levelBadge(lvl)}</span>
                    <Show when={active()}>
                      <Icon name="check" size="small" class="size-3 shrink-0 text-v2-state-fg-info" />
                    </Show>
                  </span>
                  <Show when={!compactMobile}>
                    <span
                      class="max-w-full truncate text-[10px] leading-tight"
                      classList={{
                        "text-v2-state-fg-info font-medium": active(),
                        "text-v2-text-text-faint": !active(),
                      }}
                    >
                      {levelTier(lvl)} · d{levelDepth(lvl)}
                    </span>
                  </Show>
                </button>
              )
            }}
          </For>
        </div>

        <div class="flex items-start gap-2 rounded-lg border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2.5 py-1.5 text-[11px] leading-[1.35] text-v2-text-text-muted">
          <Icon name="info" size="small" class="mt-0.5 size-3.5 shrink-0 text-v2-icon-icon-muted" />
          <p class="min-w-0 flex-1">{levelHint()}</p>
        </div>
      </section>

      {/* Row 2: Balanced 2-column grid on desktop (Tools+Foreman | Heavy), stacked on mobile */}
      <div class={compactMobile ? "flex flex-col gap-3" : "grid grid-cols-1 gap-2.5 md:grid-cols-2"}>
        {/* Left: Main Agent Tools + Foreman */}
        <div class={compactMobile ? "flex flex-col gap-3" : "flex flex-col gap-2.5"}>
          {/* Main Agent Tools */}
          <section class="flex flex-col gap-2 rounded-xl border border-v2-border-border-muted bg-v2-background-bg-base/70 p-3">
            <div class="flex items-center justify-between gap-2">
              <span class="text-[12px] font-semibold text-v2-text-text-base">{ext("flags.rootTools.label")}</span>
              {renderSourceBadge(eff().rootToolsSource, "flag-root-tools-source", () =>
                void applyPatch({ rootTools: null }),
              )}
            </div>

            <div
              class="grid grid-cols-3 gap-1.5"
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
                      class="flex min-h-[48px] flex-col items-center justify-center gap-1 rounded-lg border px-2 py-1.5 text-center transition-all disabled:opacity-50"
                      classList={{
                        "border-v2-state-fg-info/60 bg-v2-state-fg-info/12 font-semibold text-v2-text-text-base shadow-xs":
                          active(),
                        "border-v2-border-border-muted bg-v2-background-bg-layer-01 text-v2-text-text-muted hover:border-v2-border-border-base hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base":
                          !active(),
                      }}
                      onClick={() => void applyPatch({ rootTools: mode })}
                    >
                      <Icon
                        name={ROOT_TOOL_ICONS[mode]}
                        size="small"
                        class={active() ? "text-v2-state-fg-info" : "text-v2-icon-icon-muted"}
                      />
                      <span class="text-[11px] leading-tight">{rootToolsLabel(mode)}</span>
                    </button>
                  )
                }}
              </For>
            </div>

            <div class="rounded-lg border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2.5 py-1.5 text-[11px] leading-[1.35] text-v2-text-text-muted">
              {rootToolsTip(eff().rootTools)}
            </div>
          </section>

          {/* Foreman */}
          <section class="flex flex-col gap-2 rounded-xl border border-v2-border-border-muted bg-v2-background-bg-base/70 p-3">
            <div class="flex items-center justify-between gap-2 px-0.5">
              <div class="flex items-center gap-1.5">
                <Icon name="outline-console" size="small" class="size-3.5 shrink-0 text-v2-icon-icon-muted" />
                <span class="text-[12px] font-semibold text-v2-text-text-base">{ext("flags.foreman.label")}</span>
              </div>
              {renderSourceBadge(eff().foremanSource, "flag-foreman-source", () =>
                void applyPatch({ foreman: { enabled: null } }),
              )}
            </div>
            <button
              type="button"
              disabled={busy()}
              data-testid="flag-foreman-enabled"
              aria-pressed={eff().foremanEnabled}
              class="flex w-full items-center justify-between gap-3 rounded-lg border px-2.5 py-2 text-start transition-all disabled:opacity-50"
              classList={{
                "border-v2-state-fg-info/55 bg-v2-state-fg-info/10": eff().foremanEnabled,
                "border-v2-border-border-muted bg-v2-background-bg-layer-01 hover:border-v2-border-border-base":
                  !eff().foremanEnabled,
              }}
              onClick={() => void applyPatch({ foreman: { enabled: !eff().foremanEnabled } })}
            >
              <span class="min-w-0 flex-1 text-[11px] leading-[1.35] text-v2-text-text-muted">
                {eff().foremanEnabled ? ext("flags.foreman.tipOn") : ext("flags.foreman.tipOff")}
              </span>
              <ToggleSwitch checked={eff().foremanEnabled} tone="info" />
            </button>
          </section>
        </div>

        {/* Right: Heavy mode */}
        <section class="flex flex-col gap-2 rounded-xl border border-v2-border-border-muted bg-v2-background-bg-base/70 p-3">
          <div class="flex items-center justify-between gap-2 px-0.5">
            <div class="flex items-center gap-1.5">
              <Icon name="file-document" size="small" class="size-3.5 shrink-0 text-v2-icon-icon-muted" />
              <span class="text-[12px] font-semibold text-v2-text-text-base">{ext("flags.heavy.section")}</span>
            </div>
            <span class="rounded-full border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2 py-0.5 text-[10px] font-semibold tabular-nums text-v2-text-text-muted">
              {heavyCount()}/2
            </span>
          </div>

          <div class="flex flex-col gap-2">
            <button
              type="button"
              disabled={busy()}
              data-testid="flag-heavy-subagent"
              aria-pressed={heavySubagent()}
              class="flex w-full items-center justify-between gap-3 rounded-lg border px-2.5 py-2 text-start transition-all disabled:opacity-50"
              classList={{
                "border-v2-state-fg-success/45 bg-v2-state-fg-success/10": heavySubagent(),
                "border-v2-border-border-muted bg-v2-background-bg-layer-01 hover:border-v2-border-border-base":
                  !heavySubagent(),
              }}
              onClick={() => void applyPatch({ heavy: { enabled: !heavySubagent() } })}
            >
              <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                <span class="text-[12px] font-medium leading-tight text-v2-text-text-base">
                  {ext("flags.heavy.subagent")}
                </span>
                <span class="text-[11px] leading-[1.35] text-v2-text-text-muted">
                  {ext("flags.heavy.subagentTip")}
                </span>
              </div>
              <ToggleSwitch checked={heavySubagent()} tone="success" />
            </button>

            <button
              type="button"
              disabled={busy()}
              data-testid="flag-heavy-primary"
              aria-pressed={heavyPrimary()}
              class="flex w-full items-center justify-between gap-3 rounded-lg border px-2.5 py-2 text-start transition-all disabled:opacity-50"
              classList={{
                "border-v2-state-fg-warning/45 bg-v2-state-bg-warning/15": heavyPrimary(),
                "border-v2-border-border-muted bg-v2-background-bg-layer-01 hover:border-v2-border-border-base":
                  !heavyPrimary(),
              }}
              onClick={() => void applyPatch({ heavy: { primary: !heavyPrimary() } })}
            >
              <div class="flex min-w-0 flex-1 flex-col gap-0.5">
                <span class="text-[12px] font-medium leading-tight text-v2-text-text-base">
                  {ext("flags.heavy.main")}
                </span>
                <span class="text-[11px] leading-[1.35] text-v2-text-text-muted">
                  {ext("flags.heavy.mainTip")}
                </span>
              </div>
              <ToggleSwitch checked={heavyPrimary()} tone="warning" />
            </button>

            <Show when={heavyPrimary() && eff().rootTools === "orchestrator"}>
              <div
                data-testid="flag-heavy-orchestrator-note"
                class="flex items-start gap-1.5 rounded-lg border border-v2-state-fg-warning/35 bg-v2-state-bg-warning/10 px-2.5 py-1.5 text-[11px] leading-[1.35] text-v2-state-fg-warning"
              >
                <Icon name="outline-hexagonal-warning" size="small" class="mt-0.5 size-3.5 shrink-0" />
                <span>{ext("flags.heavy.orchestratorNote")}</span>
              </div>
            </Show>
          </div>
        </section>
      </div>

      {/* Mobile-only summary footer inside the drawer */}
      <Show when={compactMobile}>
        <div class="flex flex-col gap-1.5 rounded-lg border border-v2-border-border-muted bg-v2-background-bg-base px-2.5 py-2">
          <div class="text-[10px] font-semibold uppercase tracking-wide text-v2-text-text-faint">
            {ext("flags.summary.label")}
          </div>
          {renderSummaryChips()}
        </div>
      </Show>
    </div>
  )

  const triggerContent = () => (
    <>
      <Icon name="sliders" size="small" class="shrink-0 text-v2-text-text-faint" />
      <span class="font-medium text-v2-text-text-base">{levelBadge(currentLevel())}</span>
      <span class="h-3 w-px bg-v2-border-border-muted/80" aria-hidden="true" />
      <span class="text-v2-text-text-muted">{rootToolsShort(eff().rootTools)}</span>
      <Show when={eff().foremanEnabled}>
        <span
          class="rounded-[5px] bg-v2-state-fg-info/15 px-1 py-px text-[10px] font-semibold leading-none text-v2-state-fg-info"
          aria-hidden="true"
        >
          {ext("flags.foreman.short")}
        </span>
      </Show>
      <Show when={heavyCount() > 0}>
        <span class="inline-flex items-center gap-1 text-v2-text-text-muted">
          <span
            class="size-1.5 shrink-0 rounded-full"
            classList={{
              "bg-v2-state-fg-warning": heavyPrimary(),
              "bg-v2-state-fg-success": !heavyPrimary() && heavySubagent(),
            }}
            aria-hidden="true"
          />
          <span class="tabular-nums">H{heavyCount()}</span>
        </span>
      </Show>
    </>
  )

  const openDesktopDialog = () => {
    if (open()) {
      dialog.close(dialogID)
      return
    }
    setOpen(true)
    dialog.show(
      () => (
        <Dialog fit containerClass="session-flags-dialog" class="session-flags-dialog-content">
          <DialogHeader>
            <div class="flex min-w-0 flex-1 items-center gap-3">
              <div class="flex size-8 shrink-0 items-center justify-center rounded-lg border border-v2-border-border-muted bg-v2-background-bg-base text-v2-icon-icon-base">
                <Icon name="outline-sliders" size="small" />
              </div>
              <div class="min-w-0 flex-1">
                <DialogTitleGroup title={ext("flags.title")} description={ext("flags.subtitle")} />
              </div>
              <span
                class="hidden shrink-0 rounded-full border border-v2-border-border-muted bg-v2-background-bg-base px-2 py-0.5 text-[10px] font-medium sm:inline-flex"
                classList={{
                  "text-v2-state-fg-info border-v2-state-fg-info/40": busy(),
                  "text-v2-text-text-faint": !busy(),
                }}
              >
                {busy() ? ext("flags.saving") : ext("flags.autoSaved")}
              </span>
            </div>
          </DialogHeader>
          <DialogBody class="session-flags-body">{panelBody(false)}</DialogBody>
          <DialogFooter>
            <div class="min-w-0 flex-1">{renderSummaryChips()}</div>
            <Button variant="neutral" size="normal" onClick={() => dialog.close(dialogID)}>
              {language.t("common.close")}
            </Button>
          </DialogFooter>
        </Dialog>
      ),
      () => setOpen(false),
      dialogID,
    )
  }

  createEffect(
    on(
      mobile,
      () => {
        if (open()) {
          dialog.close(dialogID)
          setOpen(false)
        }
      },
      { defer: true },
    ),
  )

  onCleanup(() => {
    if (open()) dialog.close(dialogID)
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
            class="inline-flex h-8 min-h-[32px] items-center gap-1.5 whitespace-nowrap rounded-[10px] border-[0.5px] border-v2-border-border-muted bg-v2-background-bg-base px-2.5 text-[12px] font-[450] leading-none text-v2-text-text-base shadow-[var(--v2-elevation-raised)] transition-colors hover:bg-v2-overlay-simple-overlay-hover active:scale-[0.98]"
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
                <div class="pb-4 pt-1">{panelBody(true)}</div>
              </MobilePanelDrawer>
            </Suspense>
          </Show>
        </div>
      }
    >
      <div data-component="session-flags-control" class="pointer-events-auto inline-flex shrink-0">
        <button
          ref={triggerRef}
          type="button"
          disabled={busy()}
          data-testid="session-flags-trigger"
          aria-haspopup="dialog"
          aria-expanded={open()}
          aria-label={`${ext("flags.title")}: ${summaryLine()}`}
          class="inline-flex h-7 items-center gap-1.5 whitespace-nowrap rounded-[10px] border-[0.5px] border-v2-border-border-muted bg-v2-background-bg-base px-2.5 text-[12px] font-[450] leading-none text-v2-text-text-base shadow-[var(--v2-elevation-raised)] transition-colors duration-150 hover:border-v2-border-border-base hover:bg-v2-background-bg-layer-01 disabled:opacity-50"
          onClick={openDesktopDialog}
        >
          {triggerContent()}
        </button>
      </div>
    </Show>
  )
}
