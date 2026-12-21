import { Icon } from "@escape/ui/icon"
import { Show, createEffect, createMemo, onCleanup } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { createAgentEvents, type DeployPhase } from "./agent-events"
import { useJobSnapshotQuery } from "./agent-queries"

const TERMINAL_DEPLOY_PHASES = new Set<DeployPhase>(["succeeded", "failed", "rolled_back", "rollback_failed"])

const DEPLOY_PHASE_LABELS: Record<DeployPhase, string> = {
  pending: "pending",
  staging: "staging",
  staged: "staged",
  swapping: "swapping",
  restarting: "restarting",
  verifying: "verifying",
  succeeded: "succeeded",
  failed: "failed",
  rolling_back: "rolling back",
  rolled_back: "rolled back",
  rollback_failed: "rollback failed",
}

/**
 * Live Safe Deploy phase pill (`job.deploy.phase` ephemeral SSE).
 * Shows active phases (`staging` -> `swapping` -> `restarting` -> `verifying`)
 * and keeps failure/rollback results visible until dismissed; `succeeded`
 * clears itself after 12 seconds.
 */
export function SessionDeployPill(props: { sessionID: string }) {
  const events = createAgentEvents({ sessionID: () => props.sessionID, root: () => props.sessionID })
  const current = createMemo(() => events.deploy())
  const isTerminal = createMemo(() => {
    const phase = current()?.phase
    return phase ? TERMINAL_DEPLOY_PHASES.has(phase) : false
  })
  const tone = createMemo<"info" | "success" | "warning" | "danger">(() => {
    const phase = current()?.phase
    if (!phase) return "info"
    if (phase === "succeeded") return "success"
    if (phase === "rolling_back" || phase === "rolled_back") return "warning"
    if (phase === "failed" || phase === "rollback_failed") return "danger"
    return "info"
  })

  createEffect(() => {
    const item = current()
    if (!item || item.phase !== "succeeded") return
    const timer = window.setTimeout(() => events.clearDeploy(), 12_000)
    onCleanup(() => window.clearTimeout(timer))
  })

  return (
    <Show when={current()}>
      {(deploy) => (
        <span
          data-component="session-deploy-pill"
          data-phase={deploy().phase}
          data-tone={tone()}
          class="pointer-events-auto flex h-7 min-w-0 max-w-[min(320px,45vw)] shrink items-center gap-1.5 overflow-hidden rounded-[10px] border-[0.5px] border-v2-border-border-muted bg-v2-background-bg-base px-2.5 text-[12px] font-[450] leading-none text-v2-text-text-muted shadow-[var(--v2-elevation-raised)]"
          title={deploy().error ? `${deploy().serviceID}: ${deploy().error}` : `${deploy().serviceID} (${deploy().jobID})`}
        >
          <span
            class="size-1.5 shrink-0 rounded-full"
            classList={{
              "bg-v2-state-fg-info animate-pulse": tone() === "info",
              "bg-v2-state-fg-success": tone() === "success",
              "bg-v2-state-fg-warning animate-pulse": deploy().phase === "rolling_back",
              "bg-v2-state-fg-warning": deploy().phase === "rolled_back",
              "bg-v2-state-fg-danger": tone() === "danger",
            }}
            aria-hidden="true"
          />
          <span class="shrink-0 font-mono text-[11px] text-v2-text-text-base">{deploy().serviceID}</span>
          <span
            class="truncate"
            classList={{
              "text-v2-state-fg-success": tone() === "success",
              "text-v2-state-fg-warning": tone() === "warning",
              "text-v2-state-fg-danger": tone() === "danger",
            }}
          >
            {DEPLOY_PHASE_LABELS[deploy().phase]}
          </span>
          <Show when={isTerminal()}>
            <button
              type="button"
              aria-label="Dismiss deploy status"
              class="ms-0.5 inline-flex shrink-0 items-center justify-center rounded text-v2-text-text-faint transition-colors hover:text-v2-text-text-base"
              onClick={() => events.clearDeploy()}
            >
              <Icon name="close" size="small" class="size-3" />
            </button>
          </Show>
        </span>
      )}
    </Show>
  )
}

/**
 * Conveyor pill (`docs/33-jobs.md`): displays this session's active/held/scheduled
 * job alongside its lane queue depth, falling back cleanly when the service is unavailable.
 */
export function SessionJobPill(props: { sessionID: string }) {
  const language = useLanguage()
  const snapshot = useJobSnapshotQuery()
  const events = createAgentEvents({ sessionID: () => props.sessionID, root: () => props.sessionID })

  const ticket = createMemo(() => events.activeTickets()[0])
  // `cargo:/path/to/worktree` is shown by the resource the queue serialises.
  const laneName = createMemo(() => ticket()?.lane.split(":")[0] ?? "")
  const queueDepth = createMemo(() => {
    const current = ticket()
    if (!current || !snapshot.data?.available) return undefined

    return snapshot.data.value.find((item) => item.lane === current.lane)?.queued
  })
  const unavailable = createMemo(() => (snapshot.data && !snapshot.data.available ? snapshot.data.reason : undefined))

  return (
    <Show
      when={ticket()}
      fallback={
        <Show when={unavailable()}>
          {(reason) => (
            <span
              data-component="session-job-pill"
              data-state="unavailable"
              class="pointer-events-auto flex h-7 min-w-0 shrink items-center gap-1.5 overflow-hidden rounded-[10px] border-[0.5px] border-v2-border-border-muted bg-v2-background-bg-base px-2.5 text-[12px] font-[450] leading-none text-v2-text-text-faint shadow-[var(--v2-elevation-raised)]"
              title={reason()}
            >
              <Icon name="outline-worktree" size="small" class="shrink-0 text-v2-icon-icon-faint" />
              <span class="shrink-0">{language.t("session.agentPanels.lane.unavailable")}</span>
            </span>
          )}
        </Show>
      }
    >
      {(current) => (
        <span
          data-component="session-job-pill"
          data-state={current().state}
          class="pointer-events-auto flex h-7 min-w-0 max-w-[min(360px,55vw)] shrink items-center gap-1.5 overflow-hidden rounded-[10px] border-[0.5px] border-v2-border-border-muted bg-v2-background-bg-base px-2.5 text-[12px] font-[450] leading-none text-v2-text-text-muted shadow-[var(--v2-elevation-raised)] transition-colors hover:border-v2-border-border-base hover:bg-v2-background-bg-layer-01"
          title={current().command || current().lane}
        >
          <Icon name="outline-console" size="small" class="shrink-0 text-v2-icon-icon-faint" />
          <span class="shrink-0 font-mono text-v2-text-text-strong">{laneName()}</span>
          <span class="shrink-0">{language.t(`session.agentPanels.lane.state.${current().state}`)}</span>
          <Show when={queueDepth()}>
            {(count) => (
              <span class="shrink-0 tabular-nums text-v2-text-text-faint">
                · {language.t("session.agentPanels.lane.queue", { count: String(count()) })}
              </span>
            )}
          </Show>
          <Show when={current().command}>
            {(cmd) => (
              <span
                dir="ltr"
                class="hidden min-w-0 flex-1 overflow-hidden whitespace-nowrap font-mono text-[10.5px] text-v2-text-text-faint sm:inline-block"
                style={{
                  "-webkit-mask-image": "linear-gradient(to right, #000 calc(100% - 20px), transparent)",
                  "mask-image": "linear-gradient(to right, #000 calc(100% - 20px), transparent)",
                }}
              >
                {cmd()}
              </span>
            )}
          </Show>
        </span>
      )}
    </Show>
  )
}

export const SessionLanePill = SessionJobPill
