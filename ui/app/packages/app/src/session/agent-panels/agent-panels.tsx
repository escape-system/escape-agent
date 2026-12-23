import { Icon } from "@escape/ui/icon"
import { useSecondNow } from "@escape/session-ui/relative-time"
import { Show, createEffect, createMemo, createSignal, on, onCleanup } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { createAgentEvents } from "./agent-events"
import { useObserverStateQuery, useSubagentTreeQuery } from "./agent-queries"
import { ObserverRepairsContent } from "./observer-repairs"
import { SubagentTreeContent } from "./subagent-tree"
import {
  cappedTargetsCount,
  formatCompactDuration,
  mergeObserverRepairs,
  resolveObserverBudgetStatus,
  subagentCount,
  subagentCountIn,
  subagentTreeNotice,
} from "./subagent-tree-state"

type ActivePopover = "subagents" | "observer" | null

/**
 * Unified compact Agent Control Bar under the session title header (`docs/13-ui.md`).
 *
 * Replaces stacked collapsible strips with a single ~36px bar hosting mutually-exclusive
 * popovers for Subagents and Observer. Stays completely hidden on clean single-agent
 * sessions with no retries, jobs, or observer activity.
 */
export function SessionAgentPanels(props: { sessionID: string }) {
  const language = useLanguage()
  const tree = useSubagentTreeQuery(() => props.sessionID)

  // Latch the tree root once resolved so transient refetches never flip query keys.
  const [resolvedRoot, setResolvedRoot] = createSignal<string>()
  createEffect(() => {
    const next = tree.data?.available ? tree.data.value.root : undefined
    if (next) setResolvedRoot(next)
  })
  const root = () => resolvedRoot() ?? props.sessionID

  const events = createAgentEvents({ sessionID: () => props.sessionID, root })
  const observer = useObserverStateQuery(root, root)

  // Clear stale escalation latches whenever fresh observer state reports non-exhausted root budget.
  createEffect(
    on(
      () => observer.dataUpdatedAt,
      () => {
        if (observer.data?.available && observer.data.value.budget?.exhausted === false) {
          events.clearEscalation()
        }
      },
    ),
  )

  // Default CLOSED on initial load.
  const [openPanel, setOpenPanel] = createSignal<ActivePopover>(null)
  const [modelPickerOpen, setModelPickerOpen] = createSignal(false)
  let barRef: HTMLDivElement | undefined
  let subagentsTrigger: HTMLButtonElement | undefined
  let observerTrigger: HTMLButtonElement | undefined

  const closePopover = (restoreFocus = false) => {
    const prev = openPanel()
    setOpenPanel(null)
    setModelPickerOpen(false)
    if (!restoreFocus) return
    queueMicrotask(() => {
      if (prev === "subagents") subagentsTrigger?.focus()
      else if (prev === "observer") observerTrigger?.focus()
    })
  }

  const togglePanel = (panel: Exclude<ActivePopover, null>) => {
    setModelPickerOpen(false)
    setOpenPanel((current) => (current === panel ? null : panel))
  }

  // Close open popover on outside pointerdown or Escape.
  createEffect(() => {
    if (!openPanel()) return

    const onPointerDown = (event: PointerEvent) => {
      const target = event.target
      if (target instanceof Node && barRef?.contains(target)) return
      closePopover(false)
    }

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing) return
      if (modelPickerOpen()) return
      event.preventDefault()
      event.stopPropagation()
      closePopover(true)
    }

    document.addEventListener("pointerdown", onPointerDown, true)
    document.addEventListener("keydown", onKeyDown, true)
    onCleanup(() => {
      document.removeEventListener("pointerdown", onPointerDown, true)
      document.removeEventListener("keydown", onKeyDown, true)
    })
  })

  const nodes = createMemo(() => (tree.data?.available ? tree.data.value.nodes : []))
  const rootID = createMemo(() => (tree.data?.available ? tree.data.value.root : undefined))
  const retries = createMemo(() => (tree.data?.available ? (tree.data.value.retries ?? []) : []))
  const waitingUser = createMemo(() => (tree.data?.available ? tree.data.value.waitingUser === true : false))
  const treeError = createMemo(() =>
    tree.data?.available ? undefined : subagentTreeNotice({ isError: tree.isError, error: tree.error, data: tree.data }),
  )

  const count = createMemo(() => subagentCount(nodes(), rootID()))
  const busyCount = createMemo(() => subagentCountIn(nodes(), ["busy"], rootID()))
  const failedCount = createMemo(() => subagentCountIn(nodes(), ["failed"], rootID()))
  const interruptedCount = createMemo(() => subagentCountIn(nodes(), ["interrupted"], rootID()))
  const suspendedCount = createMemo(() => subagentCountIn(nodes(), ["suspended"], rootID()))

  const observerState = createMemo(() => (observer.data?.available ? observer.data.value : undefined))
  const budget = createMemo(() => observerState()?.budget)
  const repairs = createMemo(() => mergeObserverRepairs(observerState()?.repairs ?? [], events.repairs(), 20))
  const observerStatus = createMemo(() =>
    resolveObserverBudgetStatus({
      budget: budget(),
      escalation: events.escalation(),
      repairCount: repairs().length,
      activeStrips: observerState()?.activeStrips,
    }),
  )
  const cappedCount = createMemo(() => cappedTargetsCount(budget()))

  const [resetDeadline, setResetDeadline] = createSignal<number | undefined>()
  createEffect(
    on(
      () => [observer.dataUpdatedAt, budget()?.nextResetMs] as const,
      ([updatedAt, nextResetMs]) => {
        if (nextResetMs !== undefined && nextResetMs > 0) {
          const base = updatedAt > 0 ? updatedAt : Date.now()
          setResetDeadline(base + nextResetMs)
        } else {
          setResetDeadline(undefined)
        }
      },
    ),
  )

  const now = useSecondNow(() => observerStatus() === "exhausted" && Boolean(resetDeadline()))
  const remainingResetMs = createMemo(() => {
    const deadline = resetDeadline()
    return deadline ? Math.max(0, deadline - now()) : 0
  })

  const windowLabel = createMemo(() => {
    const ms = budget()?.windowMs
    return ms && ms > 0 ? formatCompactDuration(ms, language.locale()) : undefined
  })

  const showSubagents = createMemo(() => nodes().length > 1 || retries().length > 0 || Boolean(treeError()))
  const hasObserverSignal = createMemo(() => observerStatus() !== "idle")
  const hasActiveJobs = createMemo(() => events.activeTickets().length > 0)

  const barVisible = createMemo(() => showSubagents() || hasObserverSignal() || hasActiveJobs())
  const showObserverTrigger = createMemo(() => hasObserverSignal() || (barVisible() && observerState()?.enabled === true))

  return (
    <Show when={barVisible()}>
      <div
        ref={barRef}
        data-component="session-agent-control-bar"
        role="region"
        aria-label={language.t("session.agentPanels.bar.ariaLabel")}
        class="relative border-b border-v2-border-border-base bg-v2-background-bg-base"
      >
        <div class="flex h-9 items-center justify-between gap-2 px-4 md:px-6">
          {/* Left cluster: Subagents trigger & live status dots */}
          <div class="flex min-w-0 items-center gap-1.5">
            <Show when={showSubagents()}>
              <Show
                when={nodes().length > 1 || retries().length > 0}
                fallback={
                  <Show when={treeError()}>
                    {(reason) => (
                      <div
                        data-component="session-agent-tree-error"
                        data-detail={reason().detail}
                        role="status"
                        class="flex items-center gap-1.5 text-[11px] leading-4 text-v2-text-text-faint"
                      >
                        <Icon name="circle-exclamation" size="small" class="size-3.5 shrink-0 text-v2-state-fg-warning" />
                        <span class="truncate">{language.t("session.agentPanels.tree.unavailable")}</span>
                      </div>
                    )}
                  </Show>
                }
              >
                <button
                  ref={subagentsTrigger}
                  type="button"
                  data-testid="agent-bar-subagents-trigger"
                  aria-haspopup="true"
                  aria-expanded={openPanel() === "subagents"}
                  class="inline-flex h-7 min-w-0 items-center gap-1.5 rounded-md px-2 text-left text-[12px] leading-4 text-v2-text-text-muted transition-colors hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-v2-border-border-focus"
                  classList={{
                    "bg-v2-overlay-simple-overlay-pressed text-v2-text-text-base": openPanel() === "subagents",
                  }}
                  onClick={() => togglePanel("subagents")}
                >
                  <Icon name="branch-out" size="small" class="size-3.5 shrink-0 text-v2-icon-icon-muted" />
                  <span class="shrink-0 font-medium text-v2-text-text-base">
                    {language.t("session.agentPanels.tree.title")}
                  </span>
                  <span class="shrink-0 rounded-full bg-v2-background-bg-layer-02 px-1.5 py-px text-[11px] leading-4 tabular-nums text-v2-text-text-muted">
                    {count()}
                  </span>

                  <Show when={busyCount() > 0}>
                    <span
                      class="inline-flex shrink-0 items-center gap-1 text-[11px] font-medium leading-4 tabular-nums text-v2-state-fg-success"
                      title={`${busyCount()} ${language.t("session.agentPanels.state.busy")}`}
                    >
                      <span class="size-1.5 rounded-full bg-current animate-pulse" />
                      {busyCount()}
                    </span>
                  </Show>

                  <Show when={waitingUser() || suspendedCount() > 0}>
                    <span
                      class="inline-flex shrink-0 items-center gap-1 text-[11px] leading-4 tabular-nums text-v2-state-fg-warning"
                      title={language.t("session.agentPanels.tree.waitingUser")}
                    >
                      <span class="size-1.5 rounded-full bg-current" />
                      <Show when={suspendedCount() > 0}>{suspendedCount()}</Show>
                    </span>
                  </Show>

                  <Show when={retries().length > 0}>
                    <span
                      class="inline-flex shrink-0 items-center gap-1 rounded-full bg-v2-state-bg-warning px-1.5 py-px text-[10px] font-medium leading-4 tabular-nums text-v2-state-fg-warning"
                      title={language.t("session.agentPanels.tree.retryingCount", { count: String(retries().length) })}
                    >
                      <Icon name="clock" size="small" class="size-3 shrink-0" />
                      {retries().length}
                    </span>
                  </Show>

                  <Show when={failedCount() > 0}>
                    <span
                      class="inline-flex shrink-0 items-center gap-1 text-[11px] font-medium leading-4 tabular-nums text-v2-state-fg-danger"
                      title={`${failedCount()} ${language.t("session.agentPanels.state.failed")}`}
                    >
                      <span class="size-1.5 rounded-full bg-current" />
                      {failedCount()}
                    </span>
                  </Show>

                  <Show when={interruptedCount() > 0}>
                    <span
                      class="hidden shrink-0 items-center gap-1 text-[11px] leading-4 tabular-nums text-v2-state-fg-warning sm:inline-flex"
                      title={`${interruptedCount()} ${language.t("session.agentPanels.state.interrupted")}`}
                    >
                      <span class="size-1.5 rounded-full bg-current" />
                      {interruptedCount()}
                    </span>
                  </Show>

                  <Icon
                    name="chevron-down"
                    size="small"
                    class={`size-3.5 shrink-0 text-v2-icon-icon-faint transition-transform ${
                      openPanel() === "subagents" ? "rotate-180" : ""
                    }`}
                  />
                </button>
              </Show>
            </Show>

            {/* Compact active job indicator when jobs exist */}
            <Show when={events.activeTickets()[0]}>
              {(ticket) => (
                <span
                  class="hidden h-6 max-w-[180px] items-center gap-1 truncate rounded-md border border-v2-border-border-muted bg-v2-background-bg-layer-01 px-2 text-[11px] leading-4 text-v2-text-text-muted md:inline-flex"
                  title={ticket().command || ticket().lane}
                >
                  <Icon name="outline-console" size="small" class="size-3 shrink-0 text-v2-icon-icon-faint" />
                  <span class="truncate font-mono text-v2-text-text-base">{ticket().lane.split(":")[0]}</span>
                  <span class="shrink-0 text-v2-text-text-faint">
                    {language.t(`session.agentPanels.lane.state.${ticket().state}`)}
                  </span>
                </span>
              )}
            </Show>
          </div>

          {/* Right cluster: Observer semantic pill trigger */}
          <div class="flex shrink-0 items-center gap-1.5">
            <Show when={showObserverTrigger()}>
              <button
                ref={observerTrigger}
                type="button"
                data-testid="agent-bar-observer-trigger"
                data-status={observerStatus()}
                aria-haspopup="true"
                aria-expanded={openPanel() === "observer"}
                class="inline-flex h-7 items-center gap-1.5 rounded-md px-2 text-[11px] leading-4 transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-v2-border-border-focus"
                classList={{
                  "border border-v2-state-border-danger bg-v2-state-bg-danger font-medium text-v2-state-fg-danger":
                    observerStatus() === "exhausted",
                  "border border-v2-state-border-warning bg-v2-state-bg-warning font-medium text-v2-state-fg-warning":
                    observerStatus() === "target_capped",
                  "border border-v2-border-border-muted bg-v2-background-bg-layer-01 text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base":
                    observerStatus() === "active" && openPanel() !== "observer",
                  "text-v2-text-text-faint hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base":
                    observerStatus() === "idle" && openPanel() !== "observer",
                  "bg-v2-overlay-simple-overlay-pressed text-v2-text-text-base":
                    (observerStatus() === "active" || observerStatus() === "idle") && openPanel() === "observer",
                }}
                onClick={() => togglePanel("observer")}
              >
                <Show
                  when={observerStatus() === "exhausted" || observerStatus() === "target_capped"}
                  fallback={<Icon name="outline-brain" size="small" class="size-3.5 shrink-0 text-v2-icon-icon-muted" />}
                >
                  <Icon name="circle-exclamation" size="small" class="size-3.5 shrink-0" />
                </Show>

                {/* Root exhausted pill */}
                <Show when={observerStatus() === "exhausted"}>
                  <span class="tabular-nums">
                    {budget()
                      ? language.t("session.agentPanels.observer.pill.exhausted", {
                          used: String(budget()!.used),
                          limit: String(budget()!.limit),
                        })
                      : language.t("session.agentPanels.observer.pill.exhaustedShort")}
                  </span>
                  <Show when={remainingResetMs() > 0}>
                    <span class="hidden tabular-nums opacity-85 sm:inline">
                      · {formatCompactDuration(remainingResetMs(), language.locale())}
                    </span>
                  </Show>
                </Show>

                {/* Per-target cap pill (root budget still has room) */}
                <Show when={observerStatus() === "target_capped"}>
                  <span class="tabular-nums">
                    {language.t("session.agentPanels.observer.pill.targetCapped", {
                      count: String(cappedCount()),
                    })}
                  </span>
                  <Show when={budget()}>
                    {(b) => (
                      <span class="hidden tabular-nums opacity-85 sm:inline">
                        · {b().used}/{b().limit}
                        <Show when={windowLabel()}>{(w) => ` · ${w()}`}</Show>
                      </span>
                    )}
                  </Show>
                </Show>

                {/* Normal active observer chip */}
                <Show when={observerStatus() === "active"}>
                  <span class="font-medium text-v2-text-text-base">
                    {language.t("session.agentPanels.observer.shortTitle")}
                  </span>
                  <Show when={budget() && budget()!.limit > 0}>
                    <span class="tabular-nums text-v2-text-text-muted">
                      · {budget()!.used}/{budget()!.limit}
                      <Show when={windowLabel()}>{(w) => ` (${w()})`}</Show>
                    </span>
                  </Show>
                  <Show when={repairs().length > 0}>
                    <span class="hidden rounded-full bg-v2-background-bg-layer-02 px-1.5 py-px text-[10px] leading-4 tabular-nums text-v2-text-text-faint sm:inline">
                      {language.t("session.agentPanels.observer.historyCount", {
                        count: String(repairs().length),
                      })}
                    </span>
                  </Show>
                </Show>

                {/* Quiet idle trigger when observer is enabled on a multi-agent tree */}
                <Show when={observerStatus() === "idle"}>
                  <span>{language.t("session.agentPanels.observer.shortTitle")}</span>
                </Show>

                <Icon
                  name="chevron-down"
                  size="small"
                  class={`size-3.5 shrink-0 opacity-70 transition-transform ${
                    openPanel() === "observer" ? "rotate-180" : ""
                  }`}
                />
              </button>
            </Show>
          </div>
        </div>

        {/* Mutually-exclusive Subagents Popover */}
        <Show when={openPanel() === "subagents"}>
          <div
            data-testid="agent-bar-subagents-popover"
            class="absolute inset-x-3 top-[calc(100%+4px)] z-40 overflow-hidden rounded-xl border border-v2-border-border-base bg-v2-background-bg-base shadow-[var(--v2-elevation-floating)] md:start-6 md:end-auto md:w-[min(780px,calc(100%-48px))]"
          >
            <SubagentTreeContent
              sessionID={props.sessionID}
              tree={tree}
              onSelectSession={() => closePopover(false)}
              onModelPickerChange={setModelPickerOpen}
            />
          </div>
        </Show>

        {/* Mutually-exclusive Observer Popover */}
        <Show when={openPanel() === "observer"}>
          <div
            data-testid="agent-bar-observer-popover"
            class="absolute inset-x-3 top-[calc(100%+4px)] z-40 overflow-hidden rounded-xl border border-v2-border-border-base bg-v2-background-bg-base shadow-[var(--v2-elevation-floating)] md:start-auto md:end-6 md:w-[min(560px,calc(100%-48px))]"
          >
            <ObserverRepairsContent
              sessionID={props.sessionID}
              rootID={root()}
              observer={observer}
              live={events.repairs}
              escalation={events.escalation}
              onClearEscalation={events.clearEscalation}
              onSelectSession={() => closePopover(false)}
            />
          </div>
        </Show>
      </div>
    </Show>
  )
}
