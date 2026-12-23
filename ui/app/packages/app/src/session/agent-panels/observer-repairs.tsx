import { Icon } from "@escape/ui/icon"
import { useSecondNow } from "@escape/session-ui/relative-time"
import { For, Show, createEffect, createMemo, createSignal, on, type Accessor } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { useServer } from "@/runtime/server/current"
import { useOpenSessionRoute } from "@/session/session-identity-header"
import { serverMessage, useAgenticRequest } from "@/settings/agentic/config"
import { showToast } from "@/shell/notifications/toast"
import type { ObserverEscalation } from "./agent-events"
import { useObserverStateQuery } from "./agent-queries"
import type { ObserverRepair } from "./agent-wire"
import { shortModelName } from "./subagent-tree-row"
import {
  formatCompactDuration,
  formatRelativePast,
  KNOWN_REPAIR_KINDS,
  mergeObserverRepairs,
  repairKindTone,
  resolveObserverBudgetStatus,
  type RepairTone,
} from "./subagent-tree-state"

type RepairFilter = "all" | "current" | "recent"

const TONE_CLASSES: Record<RepairTone, string> = {
  info: "bg-v2-state-bg-info text-v2-state-fg-info",
  warning: "bg-v2-state-bg-warning text-v2-state-fg-warning",
  danger: "bg-v2-state-bg-danger text-v2-state-fg-danger",
  success: "bg-v2-state-bg-success text-v2-state-fg-success",
  neutral: "bg-v2-background-bg-layer-02 text-v2-text-text-base",
}

export function ObserverRepairsContent(props: {
  sessionID: string
  rootID?: string
  observer: ReturnType<typeof useObserverStateQuery>
  live: Accessor<ObserverRepair[]>
  escalation: Accessor<ObserverEscalation | undefined>
  onClearEscalation?: () => void
  onSelectSession?: () => void
  inline?: boolean
}) {
  const language = useLanguage()
  const server = useServer()
  const request = useAgenticRequest()
  const open = useOpenSessionRoute()

  const targetSessionID = () => props.rootID || props.sessionID
  const [filter, setFilter] = createSignal<RepairFilter>("all")
  const [checking, setChecking] = createSignal(false)
  const [resetting, setResetting] = createSignal(false)
  const [feedback, setFeedback] = createSignal<{ tone: "info" | "success" | "danger"; text: string }>()
  const [resetDeadline, setResetDeadline] = createSignal<number | undefined>()
  let expiredRefetchForDeadline: number | undefined

  const observerState = createMemo(() => (props.observer.data?.available ? props.observer.data.value : undefined))
  const budget = createMemo(() => observerState()?.budget)

  const rows = createMemo(() => mergeObserverRepairs(observerState()?.repairs ?? [], props.live(), 20))

  const status = createMemo(() =>
    resolveObserverBudgetStatus({
      budget: budget(),
      escalation: props.escalation(),
      repairCount: rows().length,
      activeStrips: observerState()?.activeStrips,
    }),
  )

  createEffect(
    on(
      () => [props.observer.dataUpdatedAt, budget()?.nextResetMs] as const,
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

  const now = useSecondNow(() => Boolean(resetDeadline() || rows().some((row) => row.created !== undefined)))

  const remainingResetMs = createMemo(() => {
    const deadline = resetDeadline()
    if (!deadline) return 0
    return Math.max(0, deadline - now())
  })

  // Refresh automatically once a live reset countdown hits zero.
  createEffect(() => {
    const deadline = resetDeadline()
    if (!deadline) return
    if (remainingResetMs() === 0 && expiredRefetchForDeadline !== deadline) {
      expiredRefetchForDeadline = deadline
      void props.observer.refetch()
    }
  })

  const windowMs = createMemo(() => budget()?.windowMs || 600_000)
  const windowLabel = createMemo(() => formatCompactDuration(windowMs(), language.locale()))

  const currentCount = createMemo(() => rows().filter((row) => row.target === props.sessionID).length)
  const recentCount = createMemo(() => {
    const cutoff = now() - windowMs()
    return rows().filter((row) => row.created === undefined || row.created >= cutoff).length
  })

  const filteredRows = createMemo(() => {
    const mode = filter()
    if (mode === "all") return rows()
    if (mode === "current") return rows().filter((row) => row.target === props.sessionID)
    const cutoff = now() - windowMs()
    return rows().filter((row) => row.created === undefined || row.created >= cutoff)
  })

  const canResetBudget = createMemo(() => {
    const b = budget()
    return Boolean((b && b.used > 0) || status() === "exhausted" || status() === "target_capped")
  })

  const runCheck = async () => {
    if (checking()) return
    setChecking(true)
    setFeedback(undefined)
    try {
      const response = await request("/api/experimental/observer/check", {
        method: "POST",
        body: JSON.stringify({ sessionID: targetSessionID() }),
      })
      if (!response.ok) {
        const message = await serverMessage(response)
        setFeedback({ tone: "danger", text: message })
        showToast({ variant: "error", title: language.t("common.requestFailed"), description: message })
        return
      }
      await props.observer.refetch()
      const msg = language.t("session.agentPanels.observer.action.checked")
      setFeedback({ tone: "success", text: msg })
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause)
      setFeedback({ tone: "danger", text: message })
    } finally {
      setChecking(false)
    }
  }

  const runReset = async () => {
    if (resetting()) return
    setResetting(true)
    setFeedback(undefined)
    try {
      const response = await request("/api/experimental/observer/reset", {
        method: "POST",
        body: JSON.stringify({ sessionID: targetSessionID() }),
      })
      if (!response.ok) {
        const message = await serverMessage(response)
        setFeedback({ tone: "danger", text: message })
        showToast({ variant: "error", title: language.t("common.requestFailed"), description: message })
        return
      }
      props.onClearEscalation?.()
      await props.observer.refetch()
      const msg = language.t("session.agentPanels.observer.action.resetDone")
      setFeedback({ tone: "success", text: msg })
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause)
      setFeedback({ tone: "danger", text: message })
    } finally {
      setResetting(false)
    }
  }

  const targetLabel = (target: string) => {
    const info = server.ctx.data.session.get(target)
    const raw = info?.title?.trim()
    if (raw && raw !== target) return raw
    return target.startsWith("ses_") ? target.slice(4, 12) : target
  }

  const isSessionTarget = (target: string | undefined) =>
    Boolean(target && (target.startsWith("ses_") || server.ctx.data.session.get(target)))

  const kindLabel = (kind: string) => {
    if (KNOWN_REPAIR_KINDS.has(kind as never)) {
      return language.t(`session.agentPanels.observer.kind.${kind}` as never)
    }
    return kind
  }

  const progressPercent = createMemo(() => {
    const b = budget()
    if (!b) return status() === "exhausted" ? 100 : 0
    if (b.limit <= 0) return b.exhausted ? 100 : 0
    return Math.min(100, Math.round((b.used / b.limit) * 100))
  })

  const progressColor = createMemo(() => {
    if (status() === "exhausted") return "bg-v2-state-fg-danger"
    if (status() === "target_capped" || progressPercent() >= 75) return "bg-v2-state-fg-warning"
    return "bg-v2-state-fg-info"
  })

  let repairListRef: HTMLOListElement | undefined
  const stopIfScrollable = (event: Event) => {
    if (repairListRef && repairListRef.scrollHeight > repairListRef.clientHeight) {
      event.stopPropagation()
    }
  }

  return (
    <div
      data-component="session-observer-repairs"
      class="flex flex-col bg-v2-background-bg-base"
      onWheel={stopIfScrollable}
      onTouchMove={stopIfScrollable}
    >
      {/* Header: summary metadata + crisp Check / Reset actions */}
      <div class="flex flex-wrap items-center justify-between gap-2 border-b border-v2-border-border-muted bg-v2-background-bg-layer-01 px-3 py-2">
        <div class="flex min-w-0 flex-wrap items-center gap-1.5">
          <Icon name="outline-brain" size="small" class="shrink-0 text-v2-icon-icon-muted" />
          <span class="text-12-medium text-v2-text-text-base">
            {language.t("session.agentPanels.observer.shortTitle")}
          </span>
          <Show when={observerState()?.model}>
            {(model) => (
              <span
                title={model()}
                class="max-w-[160px] truncate rounded bg-v2-background-bg-layer-02 px-1.5 py-px font-mono text-[10px] leading-4 text-v2-text-text-muted"
              >
                {shortModelName(model())}
              </span>
            )}
          </Show>
          <Show when={observerState()?.activeStrips !== undefined}>
            <span class="rounded-full bg-v2-background-bg-layer-02 px-1.5 py-px text-[10px] leading-4 tabular-nums text-v2-text-text-faint">
              {language.t("session.agentPanels.observer.strips", {
                count: String(observerState()?.activeStrips ?? 0),
              })}
            </span>
          </Show>
        </div>

        <div class="flex shrink-0 items-center gap-1.5">
          <button
            type="button"
            data-action="observer-check"
            disabled={checking()}
            class="inline-flex h-6 items-center gap-1 rounded-md border border-v2-border-border-base bg-v2-background-bg-base px-2 text-[11px] font-medium leading-4 text-v2-text-text-base transition-colors hover:bg-v2-overlay-simple-overlay-hover focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-v2-border-border-focus disabled:opacity-50"
            onClick={() => void runCheck()}
          >
            <Icon
              name="outline-rotate-clockwise"
              size="small"
              class={`size-3 shrink-0 text-v2-icon-icon-muted ${checking() ? "animate-spin" : ""}`}
            />
            <span>
              {language.t(
                checking()
                  ? "session.agentPanels.observer.action.checking"
                  : "session.agentPanels.observer.action.check",
              )}
            </span>
          </button>

          <Show when={canResetBudget()}>
            <button
              type="button"
              data-action="observer-reset"
              disabled={resetting()}
              class="inline-flex h-6 items-center gap-1 rounded-md border border-v2-border-border-base bg-v2-background-bg-base px-2 text-[11px] font-medium leading-4 text-v2-text-text-base transition-colors hover:bg-v2-overlay-simple-overlay-hover focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-v2-border-border-focus disabled:opacity-50"
              onClick={() => void runReset()}
            >
              <Icon
                name="outline-reset"
                size="small"
                class={`size-3 shrink-0 text-v2-icon-icon-muted ${resetting() ? "animate-spin" : ""}`}
              />
              <span>
                {language.t(
                  resetting()
                    ? "session.agentPanels.observer.action.resetting"
                    : "session.agentPanels.observer.action.reset",
                )}
              </span>
            </button>
          </Show>
        </div>
      </div>

      {/* Budget progress & semantic status summary */}
      <Show when={budget() || status() === "exhausted"}>
        <div
          data-testid="session-observer-budget"
          role={status() === "exhausted" ? "alert" : "status"}
          class="flex flex-col gap-1.5 border-b border-v2-border-border-muted px-3 py-2"
          classList={{
            "bg-v2-state-bg-danger/40": status() === "exhausted",
            "bg-v2-state-bg-warning/35": status() === "target_capped",
            "bg-v2-background-bg-base": status() !== "exhausted" && status() !== "target_capped",
          }}
        >
          <div class="flex flex-wrap items-center justify-between gap-2 text-[11px] leading-4">
            <div class="flex items-center gap-1.5 font-medium">
              <Show when={status() === "exhausted"}>
                <Icon name="circle-exclamation" size="small" class="size-3.5 shrink-0 text-v2-state-fg-danger" />
                <span class="text-v2-state-fg-danger">
                  {language.t("session.agentPanels.observer.budget.title")}
                </span>
              </Show>
              <Show when={status() === "target_capped"}>
                <Icon name="circle-exclamation" size="small" class="size-3.5 shrink-0 text-v2-state-fg-warning" />
                <span class="text-v2-state-fg-warning">
                  {language.t("session.agentPanels.observer.budget.targetTitle")}
                </span>
              </Show>
              <Show when={status() !== "exhausted" && status() !== "target_capped"}>
                <span class="text-v2-text-text-muted">
                  {language.t("session.agentPanels.observer.budget.label")}
                </span>
              </Show>
            </div>

            <div class="flex items-center gap-2 tabular-nums text-[11px] leading-4">
              <Show when={budget()}>
                {(b) => (
                  <>
                    <span class="font-medium text-v2-text-text-base">
                      {b().used} / {b().limit}
                    </span>
                    <Show when={b().windowMs > 0}>
                      <span class="text-v2-text-text-faint">
                        {language.t("session.agentPanels.observer.budget.window", { window: windowLabel() })}
                      </span>
                    </Show>
                  </>
                )}
              </Show>
              <Show when={remainingResetMs() > 0}>
                <span class="inline-flex items-center gap-1 text-v2-text-text-muted">
                  <Icon name="clock" size="small" class="size-3 shrink-0" />
                  {language.t("session.agentPanels.observer.budget.resetsIn", {
                    time: formatCompactDuration(remainingResetMs(), language.locale()),
                  })}
                </span>
              </Show>
            </div>
          </div>

          <div class="h-1.5 w-full overflow-hidden rounded-full bg-v2-background-bg-layer-02">
            <div
              class={`h-full rounded-full transition-[width] duration-200 ${progressColor()}`}
              style={{ width: `${progressPercent()}%` }}
            />
          </div>

          <Show when={status() === "exhausted" || status() === "target_capped"}>
            <p class="text-[11px] leading-4 text-v2-text-text-muted">
              {status() === "exhausted"
                ? props.escalation()?.reason || language.t("session.agentPanels.observer.budget.description")
                : language.t("session.agentPanels.observer.budget.targetDescription")}
            </p>
          </Show>

          <Show when={(budget()?.targets.length ?? 0) > 0}>
            <div class="flex flex-wrap items-center gap-1 pt-0.5">
              <span class="text-[10px] font-medium uppercase tracking-wide text-v2-text-text-faint">
                {language.t("session.agentPanels.observer.budget.targets")}:
              </span>
              <For each={budget()?.targets ?? []}>
                {(entry) => {
                  const capped = () => entry.limit > 0 && entry.used >= entry.limit
                  const clickable = () => isSessionTarget(entry.target) && entry.target !== props.sessionID
                  return (
                    <Show
                      when={clickable()}
                      fallback={
                        <span
                          class="inline-flex items-center gap-1 rounded px-1.5 py-px font-mono text-[10px] leading-4 tabular-nums"
                          classList={{
                            "border border-v2-state-border-warning bg-v2-state-bg-warning font-medium text-v2-state-fg-warning":
                              capped(),
                            "bg-v2-background-bg-layer-02 text-v2-text-text-muted": !capped(),
                          }}
                          title={entry.target}
                        >
                          <span class="max-w-[120px] truncate">{targetLabel(entry.target)}</span>
                          <span>
                            {entry.used}/{entry.limit}
                          </span>
                        </span>
                      }
                    >
                      <button
                        type="button"
                        class="inline-flex items-center gap-1 rounded px-1.5 py-px font-mono text-[10px] leading-4 tabular-nums transition-colors hover:underline"
                        classList={{
                          "border border-v2-state-border-warning bg-v2-state-bg-warning font-medium text-v2-state-fg-warning":
                            capped(),
                          "bg-v2-background-bg-layer-02 text-v2-text-text-muted hover:text-v2-text-text-base": !capped(),
                        }}
                        title={entry.target}
                        onClick={() => {
                          props.onSelectSession?.()
                          open(props.sessionID, entry.target)
                        }}
                      >
                        <span class="max-w-[120px] truncate">{targetLabel(entry.target)}</span>
                        <span>
                          {entry.used}/{entry.limit}
                        </span>
                      </button>
                    </Show>
                  )
                }}
              </For>
            </div>
          </Show>
        </div>
      </Show>

      <Show when={feedback()}>
        {(msg) => (
          <div
            role="status"
            class="flex items-center gap-1.5 border-b border-v2-border-border-muted px-3 py-1 text-[11px] leading-4"
            classList={{
              "bg-v2-state-bg-success/50 text-v2-state-fg-success": msg().tone === "success",
              "bg-v2-state-bg-danger/50 text-v2-state-fg-danger": msg().tone === "danger",
              "bg-v2-background-bg-layer-01 text-v2-text-text-muted": msg().tone === "info",
            }}
          >
            <Icon
              name={msg().tone === "danger" ? "circle-exclamation" : "circle-check"}
              size="small"
              class="size-3.5 shrink-0"
            />
            <span class="min-w-0 flex-1 truncate">{msg().text}</span>
          </div>
        )}
      </Show>

      {/* Filter pills */}
      <div class="flex flex-wrap items-center justify-between gap-2 border-b border-v2-border-border-muted px-3 py-1.5">
        <div class="flex items-center gap-1" role="group">
          <button
            type="button"
            class="rounded-full px-2 py-0.5 text-[11px] leading-4 tabular-nums transition-colors"
            classList={{
              "bg-v2-overlay-simple-overlay-pressed font-medium text-v2-text-text-base": filter() === "all",
              "text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover": filter() !== "all",
            }}
            onClick={() => setFilter("all")}
          >
            {language.t("session.agentPanels.observer.filter.all")} ({rows().length})
          </button>
          <button
            type="button"
            class="rounded-full px-2 py-0.5 text-[11px] leading-4 tabular-nums transition-colors"
            classList={{
              "bg-v2-overlay-simple-overlay-pressed font-medium text-v2-text-text-base": filter() === "current",
              "text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover": filter() !== "current",
            }}
            onClick={() => setFilter("current")}
          >
            {language.t("session.agentPanels.observer.filter.current")} ({currentCount()})
          </button>
          <button
            type="button"
            class="rounded-full px-2 py-0.5 text-[11px] leading-4 tabular-nums transition-colors"
            classList={{
              "bg-v2-overlay-simple-overlay-pressed font-medium text-v2-text-text-base": filter() === "recent",
              "text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover": filter() !== "recent",
            }}
            onClick={() => setFilter("recent")}
          >
            {language.t("session.agentPanels.observer.filter.recent", { window: windowLabel() })} ({recentCount()})
          </button>
        </div>

        <span class="text-[11px] leading-4 tabular-nums text-v2-text-text-faint">
          {language.t("session.agentPanels.observer.historyCount", { count: String(rows().length) })}
        </span>
      </div>

      {/* Repair rows */}
      <ol
        ref={repairListRef}
        data-scrollable={props.inline ? undefined : ""}
        data-testid="session-observer-repair-rows"
        class="py-1"
        classList={{
          "max-h-[min(260px,45vh)] overflow-y-auto": !props.inline,
        }}
      >
        <Show
          when={filteredRows().length > 0}
          fallback={
            <li class="px-4 py-4 text-center text-[11px] leading-4 text-v2-text-text-faint">
              {language.t(
                rows().length === 0
                  ? "session.agentPanels.observer.empty"
                  : "session.agentPanels.observer.emptyFilter",
              )}
            </li>
          }
        >
          <For each={filteredRows()}>
            {(row) => (
              <li
                data-repair-kind={row.kind}
                class="flex items-center gap-2 px-3 py-1.5 text-12-regular transition-colors hover:bg-v2-overlay-simple-overlay-hover/70"
              >
                <span
                  title={row.kind}
                  class={`shrink-0 rounded px-1.5 py-px font-mono text-[10px] font-medium leading-4 ${TONE_CLASSES[repairKindTone(row.kind)]}`}
                >
                  {kindLabel(row.kind)}
                </span>
                <span class="min-w-0 flex-1 truncate text-v2-text-text-muted" dir="auto" title={row.reason}>
                  {row.reason || language.t("session.agentPanels.observer.noReason")}
                </span>
                <Show when={row.target}>
                  {(target) => (
                    <Show
                      when={isSessionTarget(target()) && target() !== props.sessionID}
                      fallback={
                        <span
                          class="hidden max-w-[120px] shrink-0 truncate font-mono text-[11px] leading-4 text-v2-text-text-faint sm:inline-block"
                          dir="auto"
                          title={target()}
                        >
                          {targetLabel(target())}
                        </span>
                      }
                    >
                      <button
                        type="button"
                        class="inline-flex max-w-[130px] shrink-0 items-center gap-0.5 truncate rounded bg-v2-background-bg-layer-02 px-1.5 py-px font-mono text-[11px] leading-4 text-v2-text-text-muted transition-colors hover:bg-v2-overlay-simple-overlay-pressed hover:text-v2-text-text-base"
                        title={targetLabel(target())}
                        onClick={() => {
                          props.onSelectSession?.()
                          open(props.sessionID, target())
                        }}
                      >
                        <Icon name="outline-arrow-up-right" size="small" class="size-3 shrink-0" />
                        <span class="truncate">{targetLabel(target())}</span>
                      </button>
                    </Show>
                  )}
                </Show>
                <span class="shrink-0 rounded bg-v2-background-bg-layer-02 px-1.5 py-px text-[10px] leading-4 tabular-nums text-v2-text-text-faint">
                  #{row.attempt}
                </span>
                <Show when={row.created !== undefined}>
                  <span
                    class="hidden w-14 shrink-0 text-end text-[10px] leading-4 tabular-nums whitespace-nowrap text-v2-text-text-faint sm:inline-block"
                    title={row.created ? new Date(row.created).toLocaleTimeString() : undefined}
                  >
                    {formatRelativePast(row.created!, now(), language.locale())}
                  </span>
                </Show>
              </li>
            )}
          </For>
        </Show>
      </ol>
    </div>
  )
}

/**
 * Standalone wrapper retained for callers mounting the observer repairs directly.
 * Uses the single `useObserverStateQuery` endpoint (no double-fetch to `/repairs`).
 */
export function ObserverRepairPanel(props: {
  sessionID: string
  rootID?: string
  live: Accessor<ObserverRepair[]>
  escalation: Accessor<ObserverEscalation | undefined>
  onClearEscalation?: () => void
  inline?: boolean
}) {
  const targetSessionID = () => props.rootID || props.sessionID
  const observer = useObserverStateQuery(targetSessionID, () => props.rootID)

  return (
    <ObserverRepairsContent
      sessionID={props.sessionID}
      rootID={props.rootID}
      observer={observer}
      live={props.live}
      escalation={props.escalation}
      onClearEscalation={props.onClearEscalation}
      inline={props.inline}
    />
  )
}
