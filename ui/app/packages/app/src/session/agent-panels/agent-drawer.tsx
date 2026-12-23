import { Icon } from "@escape/ui/icon"
import { Show, Suspense, createEffect, createMemo, createSignal, lazy, on, type JSX } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { createAgentEvents } from "./agent-events"
import { useObserverStateQuery, useSubagentTreeQuery } from "./agent-queries"
import { ObserverRepairsContent } from "./observer-repairs"
import { SubagentTreeContent } from "./subagent-tree"
import {
  mergeObserverRepairs,
  resolveObserverBudgetStatus,
  subagentCount,
  subagentCountIn,
} from "./subagent-tree-state"

const MobilePanelDrawer = lazy(async () => {
  const { MobilePanelDrawer } = await import("@/shell/mobile-panel-drawer")

  return { default: MobilePanelDrawer }
})

type MobileTab = "subagents" | "observer"

/**
 * Mobile entry point for the agent panels (`docs/13-ui.md`).
 *
 * Subscribes to both the subagent tree and observer state so the location-bar trigger
 * reflects warnings, exhaustion, retries, and repairs accurately, and opens a bottom
 * sheet with clean segmented `Subagents | Observer` tabs.
 */
export function SessionAgentPanelsMobile(props: { sessionID: string }): JSX.Element {
  const language = useLanguage()
  const tree = useSubagentTreeQuery(() => props.sessionID)
  const [resolvedRoot, setResolvedRoot] = createSignal<string>()
  const [open, setOpen] = createSignal(false)
  const [tab, setTab] = createSignal<MobileTab>("subagents")
  let trigger: HTMLButtonElement | undefined

  createEffect(() => {
    const next = tree.data?.available ? tree.data.value.root : undefined
    if (next) setResolvedRoot(next)
  })
  const root = () => resolvedRoot() ?? props.sessionID
  const events = createAgentEvents({ sessionID: () => props.sessionID, root })
  const observer = useObserverStateQuery(root, root)

  // Clear stale escalation latches when fresh observer state reports non-exhausted root budget.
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

  const close = () => {
    setOpen(false)
    queueMicrotask(() => {
      if (trigger && document.activeElement !== trigger) trigger.focus()
    })
  }

  const nodes = createMemo(() => (tree.data?.available ? tree.data.value.nodes : []))
  const rootID = createMemo(() => (tree.data?.available ? tree.data.value.root : undefined))
  const retries = createMemo(() => (tree.data?.available ? (tree.data.value.retries ?? []) : []))
  const total = createMemo(() => subagentCount(nodes(), rootID()))
  const busy = createMemo(() => subagentCountIn(nodes(), ["busy"], rootID()))
  const failed = createMemo(() => subagentCountIn(nodes(), ["failed"], rootID()))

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

  const hasSubagents = createMemo(() => total() > 0 || retries().length > 0)
  const hasObserver = createMemo(() => observerStatus() !== "idle")
  const visible = createMemo(() => hasSubagents() || hasObserver())

  const openDrawer = () => {
    setTab(hasSubagents() ? "subagents" : "observer")
    setOpen(true)
  }

  const hasDanger = createMemo(() => observerStatus() === "exhausted" || failed() > 0)
  const hasWarning = createMemo(() => !hasDanger() && (observerStatus() === "target_capped" || retries().length > 0))

  return (
    <Show when={visible()}>
      <button
        ref={(element: HTMLButtonElement) => {
          trigger = element
        }}
        type="button"
        data-component="session-agent-panels-mobile-trigger"
        data-observer-status={observerStatus()}
        class="relative grid size-11 shrink-0 place-items-center rounded-lg text-v2-icon-icon-faint transition-colors hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base aria-expanded:bg-v2-overlay-simple-overlay-pressed"
        aria-label={language.t("session.agentPanels.openMobile")}
        aria-haspopup="dialog"
        aria-expanded={open()}
        onClick={openDrawer}
      >
        <Icon name="branch-out" />

        <Show when={hasDanger()}>
          <span
            data-testid="session-agent-panels-mobile-alert"
            class="pointer-events-none absolute end-1 top-1 flex size-4 items-center justify-center rounded-full border border-v2-state-border-danger bg-v2-state-bg-danger text-[10px] font-semibold leading-none text-v2-state-fg-danger"
          >
            !
          </span>
        </Show>

        <Show when={!hasDanger() && hasWarning()}>
          <span
            data-testid="session-agent-panels-mobile-warning"
            class="pointer-events-none absolute end-1 top-1 size-2.5 rounded-full border border-v2-state-border-warning bg-v2-state-fg-warning"
          />
        </Show>

        <Show when={!hasDanger() && !hasWarning() && busy() > 0}>
          <span
            data-testid="session-agent-panels-mobile-busy"
            class="pointer-events-none absolute end-0.5 top-0.5 min-w-4 rounded-full bg-v2-background-bg-layer-02 px-1 text-center text-[10px] leading-4 tabular-nums text-v2-state-fg-success"
          >
            {busy()}
          </span>
        </Show>

        <Show when={!hasDanger() && !hasWarning() && busy() === 0 && repairs().length > 0}>
          <span
            data-testid="session-agent-panels-mobile-repairs"
            class="pointer-events-none absolute end-0.5 top-0.5 min-w-4 rounded-full bg-v2-background-bg-layer-02 px-1 text-center text-[10px] leading-4 tabular-nums text-v2-text-text-muted"
          >
            {repairs().length}
          </span>
        </Show>
      </button>

      <Show when={open()}>
        <Suspense>
          <MobilePanelDrawer
            title={language.t("session.agentPanels.mobile.title")}
            open={open()}
            onOpenChange={(next) => {
              if (next) setOpen(true)
              else close()
            }}
            returnFocus={() => trigger}
          >
            <div
              data-component="session-agent-panels-mobile-content"
              class="flex min-h-0 flex-col"
              style={{
                "padding-bottom": "max(8px, var(--safe-area-inset-bottom, env(safe-area-inset-bottom, 0px)))",
              }}
            >
              {/* Segmented Subagents | Observer tabs */}
              <div
                data-component="session-agent-panels-mobile-tabs"
                role="tablist"
                aria-label={language.t("session.agentPanels.mobile.title")}
                class="grid grid-cols-2 gap-1 border-b border-v2-border-border-base bg-v2-background-bg-layer-01 p-1.5"
              >
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab() === "subagents"}
                  class="flex min-h-11 items-center justify-center gap-1.5 rounded-lg px-3 text-[12px] font-medium transition-colors"
                  classList={{
                    "bg-v2-background-bg-base text-v2-text-text-base shadow-[var(--v2-elevation-raised)]":
                      tab() === "subagents",
                    "text-v2-text-text-muted hover:text-v2-text-text-base": tab() !== "subagents",
                  }}
                  onClick={() => setTab("subagents")}
                >
                  <Icon name="branch-out" size="small" class="size-3.5 shrink-0" />
                  <span>{language.t("session.agentPanels.tabs.subagents")}</span>
                  <Show when={total() > 0}>
                    <span class="rounded-full bg-v2-background-bg-layer-02 px-1.5 py-px text-[11px] leading-4 tabular-nums text-v2-text-text-muted">
                      {total()}
                    </span>
                  </Show>
                  <Show when={busy() > 0}>
                    <span class="size-1.5 rounded-full bg-v2-state-fg-success animate-pulse" />
                  </Show>
                </button>

                <button
                  type="button"
                  role="tab"
                  aria-selected={tab() === "observer"}
                  class="flex min-h-11 items-center justify-center gap-1.5 rounded-lg px-3 text-[12px] font-medium transition-colors"
                  classList={{
                    "bg-v2-background-bg-base text-v2-text-text-base shadow-[var(--v2-elevation-raised)]":
                      tab() === "observer",
                    "text-v2-text-text-muted hover:text-v2-text-text-base": tab() !== "observer",
                  }}
                  onClick={() => setTab("observer")}
                >
                  <Icon name="outline-brain" size="small" class="size-3.5 shrink-0" />
                  <span>{language.t("session.agentPanels.tabs.observer")}</span>
                  <Show when={observerStatus() === "exhausted"}>
                    <span class="size-2 rounded-full bg-v2-state-fg-danger" />
                  </Show>
                  <Show when={observerStatus() === "target_capped"}>
                    <span class="size-2 rounded-full bg-v2-state-fg-warning" />
                  </Show>
                  <Show when={budget() && budget()!.limit > 0}>
                    <span class="rounded-full bg-v2-background-bg-layer-02 px-1.5 py-px text-[11px] leading-4 tabular-nums text-v2-text-text-muted">
                      {budget()!.used}/{budget()!.limit}
                    </span>
                  </Show>
                </button>
              </div>

              <Show when={tab() === "subagents"}>
                <SubagentTreeContent
                  sessionID={props.sessionID}
                  tree={tree}
                  inline
                  onSelectSession={close}
                />
              </Show>

              <Show when={tab() === "observer"}>
                <ObserverRepairsContent
                  sessionID={props.sessionID}
                  rootID={root()}
                  observer={observer}
                  live={events.repairs}
                  escalation={events.escalation}
                  onClearEscalation={events.clearEscalation}
                  onSelectSession={close}
                  inline
                />
              </Show>
            </div>
          </MobilePanelDrawer>
        </Suspense>
      </Show>
    </Show>
  )
}
