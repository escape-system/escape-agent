import { Icon } from "@escape/ui/icon"
import { Show, createMemo } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { createAgentEvents } from "./agent-events"
import { useJobSnapshotQuery } from "./agent-queries"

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
              class="pointer-events-auto flex h-6 items-center gap-1.5 rounded-full border border-v2-border-border-base bg-v2-background-bg-layer-01 px-2.5 text-11-regular text-v2-text-text-faint"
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
          class="pointer-events-auto flex h-6 max-w-[min(360px,55vw)] items-center gap-1.5 rounded-full border border-v2-border-border-weak bg-v2-background-bg-layer-01 px-2.5 text-11-regular text-v2-text-text-muted transition-colors hover:border-v2-border-border-base hover:bg-v2-background-bg-layer-02"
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
