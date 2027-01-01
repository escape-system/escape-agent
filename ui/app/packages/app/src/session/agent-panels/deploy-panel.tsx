import { Icon } from "@escape/ui/icon"
import { createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { apiFetch, isJsonRecord } from "@/runtime/server/api-fetch"
import { useServerSDK } from "@/runtime/server/client"
import type { DeployPhase, DeployPhaseEvent } from "./agent-events"

const PIPELINE_PHASES: readonly DeployPhase[] = [
  "pending",
  "staging",
  "staged",
  "swapping",
  "restarting",
  "verifying",
  "succeeded",
]

const DEPLOY_PHASE_SET = new Set<string>([
  ...PIPELINE_PHASES,
  "failed",
  "rolling_back",
  "rolled_back",
  "rollback_failed",
])

const ROLLBACK_OR_FAILURE = new Set<DeployPhase>(["rolling_back", "rolled_back", "failed", "rollback_failed"])

const UNAVAILABLE_STATUSES = new Set([401, 403, 404, 405, 503])

export type DeployRunView = {
  jobID: string
  serviceID: string
  repoID: string
  artifactPath: string
  targetPath: string
  artifactDigest?: string
  previousTargetPath?: string
  rollbackPath?: string
  phase: DeployPhase
  error?: string
  created: number
  updated: number
}

type HistoryState =
  | { kind: "loading" }
  | { kind: "loaded"; runs: DeployRunView[] }
  | { kind: "unavailable" }
  | { kind: "error" }

export function deployTone(phase: DeployPhase): "info" | "success" | "warning" | "danger" {
  if (phase === "succeeded") return "success"
  if (phase === "rolling_back" || phase === "rolled_back") return "warning"
  if (phase === "failed" || phase === "rollback_failed") return "danger"
  return "info"
}

function isActivePhase(phase: DeployPhase): boolean {
  return !["succeeded", "failed", "rolled_back", "rollback_failed"].includes(phase)
}

function asOptionalString(value: unknown): string | undefined {
  return typeof value === "string" && value.trim().length > 0 ? value : undefined
}

function parseDeployRun(raw: unknown): DeployRunView | undefined {
  if (!isJsonRecord(raw)) return undefined
  const jobID = asOptionalString(raw.jobID) ?? asOptionalString(raw.id)
  const serviceID = asOptionalString(raw.serviceID)
  const phase = asOptionalString(raw.phase)
  if (!jobID || !serviceID || !phase || !DEPLOY_PHASE_SET.has(phase)) return undefined
  const created = typeof raw.created === "number" && Number.isFinite(raw.created) ? raw.created : Date.now()
  const updated = typeof raw.updated === "number" && Number.isFinite(raw.updated) ? raw.updated : created
  return {
    jobID,
    serviceID,
    repoID: asOptionalString(raw.repoID) ?? "",
    artifactPath: asOptionalString(raw.artifactPath) ?? "",
    targetPath: asOptionalString(raw.targetPath) ?? "",
    artifactDigest: asOptionalString(raw.artifactDigest),
    previousTargetPath: asOptionalString(raw.previousTargetPath),
    rollbackPath: asOptionalString(raw.rollbackPath),
    phase: phase as DeployPhase,
    error: asOptionalString(raw.error),
    created,
    updated,
  }
}

function parseDeployRunsPayload(body: unknown): DeployRunView[] {
  if (!isJsonRecord(body)) return []
  const list = Array.isArray(body.runs)
    ? body.runs
    : isJsonRecord(body.data) && Array.isArray(body.data.runs)
      ? body.data.runs
      : []
  return list.flatMap((entry) => {
    const parsed = parseDeployRun(entry)
    return parsed ? [parsed] : []
  })
}

function formatRelative(timestampMs: number, locale: string): string {
  const diffSeconds = Math.round((timestampMs - Date.now()) / 1000)
  const abs = Math.abs(diffSeconds)
  try {
    const rtf = new Intl.RelativeTimeFormat(locale, { numeric: "auto" })
    if (abs < 60) return rtf.format(diffSeconds, "second")
    const diffMinutes = Math.round(diffSeconds / 60)
    if (Math.abs(diffMinutes) < 60) return rtf.format(diffMinutes, "minute")
    const diffHours = Math.round(diffMinutes / 60)
    if (Math.abs(diffHours) < 24) return rtf.format(diffHours, "hour")
    const diffDays = Math.round(diffHours / 24)
    return rtf.format(diffDays, "day")
  } catch {
    return new Date(timestampMs).toLocaleTimeString(locale)
  }
}

/**
 * Interactive Safe Deploy Stepper Panel content rendered inside the
 * `SessionDeployPill` popover. Lazily fetches `GET /api/job/deploy?limit=8`
 * on mount and cleans up pending requests on close.
 */
export function DeployPanelContent(props: { deploy: DeployPhaseEvent; onClose: () => void }) {
  const language = useLanguage()
  const sdk = useServerSDK()
  const [history, setHistory] = createSignal<HistoryState>({ kind: "loading" })

  let seq = 0
  let controller: AbortController | undefined

  const loadRuns = async () => {
    controller?.abort()
    const abort = new AbortController()
    controller = abort
    const current = ++seq
    setHistory({ kind: "loading" })
    try {
      const response = await apiFetch(
        sdk.http,
        "/api/job/deploy?limit=8",
        { signal: abort.signal },
        sdk.fetch ?? globalThis.fetch,
      )
      if (abort.signal.aborted || current !== seq) return
      if (UNAVAILABLE_STATUSES.has(response.status)) {
        setHistory({ kind: "unavailable" })
        return
      }
      if (!response.ok) {
        setHistory({ kind: "error" })
        return
      }
      const body: unknown = await response.json()
      if (abort.signal.aborted || current !== seq) return
      setHistory({ kind: "loaded", runs: parseDeployRunsPayload(body) })
    } catch {
      if (abort.signal.aborted || current !== seq) return
      setHistory({ kind: "error" })
    }
  }

  onMount(() => {
    void loadRuns()
  })

  onCleanup(() => {
    seq += 1
    controller?.abort()
  })

  const tone = createMemo(() => deployTone(props.deploy.phase))
  const isRollbackOrFailure = createMemo(() => ROLLBACK_OR_FAILURE.has(props.deploy.phase))
  const pipelineIndex = createMemo(() => PIPELINE_PHASES.indexOf(props.deploy.phase))

  const stepState = (index: number, stepPhase: DeployPhase): "done" | "active" | "success" | "upcoming" => {
    const activeIdx = pipelineIndex()
    if (props.deploy.phase === "succeeded") return "success"
    if (activeIdx === -1) {
      // Exact failing mid-step is unknown from ephemeral SSE alone; mark only `pending` as entered.
      return stepPhase === "pending" ? "done" : "upcoming"
    }
    if (index < activeIdx) return "done"
    if (index === activeIdx) return "active"
    return "upcoming"
  }

  const runs = createMemo(() => {
    const st = history()
    return st.kind === "loaded" ? st.runs : []
  })

  const activeRunDetail = createMemo(() => runs().find((run) => run.jobID === props.deploy.jobID))

  return (
    <>
      <div class="ea-deploy-header">
        <div class="ea-deploy-title-row">
          <span class="ea-deploy-title">{language.t("session.agentPanels.deploy.title")}</span>
          <span class="ea-deploy-badge" data-tone={tone()}>
            <span class="ea-deploy-dot" data-pulse={isActivePhase(props.deploy.phase) ? "true" : undefined} aria-hidden="true" />
            {language.t(`session.agentPanels.deploy.phase.${props.deploy.phase}`)}
          </span>
        </div>
        <button
          type="button"
          class="ea-deploy-close"
          aria-label={language.t("session.agentPanels.deploy.close")}
          onClick={props.onClose}
        >
          <Icon name="outline-xmark" size="small" class="size-3.5" />
        </button>
      </div>

      <span class="ea-deploy-invariant">
        <Icon name="lock" size="small" class="size-3 shrink-0" />
        <span>{language.t("session.agentPanels.deploy.invariant")}</span>
      </span>

      <div class="ea-deploy-meta">
        <div class="ea-deploy-meta-cell">
          <span class="ea-deploy-meta-label">{language.t("session.agentPanels.deploy.serviceLabel")}</span>
          <span class="ea-deploy-meta-value" title={props.deploy.serviceID}>
            {props.deploy.serviceID}
          </span>
        </div>
        <div class="ea-deploy-meta-cell">
          <span class="ea-deploy-meta-label">{language.t("session.agentPanels.deploy.jobLabel")}</span>
          <span class="ea-deploy-meta-value" title={props.deploy.jobID}>
            {props.deploy.jobID}
          </span>
        </div>
      </div>

      <div class="ea-deploy-section-label">
        <span>{language.t("session.agentPanels.deploy.pipelineLabel")}</span>
        <Show when={activeRunDetail()?.artifactDigest}>
          {(digest) => (
            <span class="ea-deploy-run-ver" title={digest()}>
              {digest().slice(0, 10)}
            </span>
          )}
        </Show>
      </div>

      <ol class="ea-deploy-stepper">
        <For each={PIPELINE_PHASES}>
          {(phase, index) => {
            const state = () => stepState(index(), phase)
            return (
              <li
                class="ea-deploy-step"
                data-state={state()}
                aria-current={state() === "active" ? "step" : undefined}
              >
                <span class="ea-deploy-step-node" aria-hidden="true">
                  <Show
                    when={state() === "done" || state() === "success"}
                    fallback={
                      <Show when={state() === "active"} fallback={<span>{index() + 1}</span>}>
                        <span class="ea-deploy-step-dot" />
                      </Show>
                    }
                  >
                    <Icon name="check" size="small" class="size-2.5" />
                  </Show>
                </span>
                <span class="ea-deploy-step-label">
                  {language.t(`session.agentPanels.deploy.phase.${phase}`)}
                </span>
              </li>
            )
          }}
        </For>
      </ol>

      <Show when={isRollbackOrFailure() || props.deploy.error}>
        <div
          class="ea-deploy-alert"
          data-tone={tone() === "warning" ? "warning" : "danger"}
          role={tone() === "danger" ? "alert" : "status"}
        >
          <Icon
            name={tone() === "warning" ? "warning" : "outline-hexagonal-warning"}
            size="small"
            class="mt-0.5 size-3.5 shrink-0"
          />
          <div class="ea-deploy-alert-body">
            <span class="ea-deploy-alert-title">
              {props.deploy.phase === "rolling_back" || props.deploy.phase === "rolled_back"
                ? language.t("session.agentPanels.deploy.rollbackNotice")
                : language.t("session.agentPanels.deploy.errorLabel")}
            </span>
            <span>
              {props.deploy.error ?? language.t(`session.agentPanels.deploy.phase.${props.deploy.phase}`)}
            </span>
          </div>
        </div>
      </Show>

      <section class="ea-deploy-history" aria-label={language.t("session.agentPanels.deploy.recentTitle")}>
        <div class="ea-deploy-section-label">
          <span>{language.t("session.agentPanels.deploy.recentTitle")}</span>
          <button
            type="button"
            class="ea-deploy-refresh"
            disabled={history().kind === "loading"}
            aria-label={language.t("session.agentPanels.deploy.refresh")}
            onClick={() => void loadRuns()}
          >
            <Icon name="outline-rotate-clockwise" size="small" class="size-3" />
          </button>
        </div>

        <Show when={history().kind === "loading"}>
          <div class="ea-deploy-runs" aria-label={language.t("session.agentPanels.deploy.historyLoading")}>
            <div class="ea-deploy-skeleton" />
            <div class="ea-deploy-skeleton" />
          </div>
        </Show>

        <Show when={history().kind === "unavailable"}>
          <div class="ea-deploy-history-note">{language.t("session.agentPanels.deploy.historyUnavailable")}</div>
        </Show>

        <Show when={history().kind === "error"}>
          <div class="ea-deploy-history-note">{language.t("session.agentPanels.deploy.historyError")}</div>
        </Show>

        <Show when={history().kind === "loaded"}>
          <Show
            when={runs().length > 0}
            fallback={
              <div class="ea-deploy-history-note">{language.t("session.agentPanels.deploy.historyEmpty")}</div>
            }
          >
            <ul class="ea-deploy-runs">
              <For each={runs()}>
                {(run) => {
                  const runTone = () => deployTone(run.phase)
                  return (
                    <li
                      class="ea-deploy-run"
                      data-current={run.jobID === props.deploy.jobID ? "true" : undefined}
                    >
                      <div class="ea-deploy-run-top">
                        <span class="ea-deploy-run-service" title={run.serviceID}>
                          {run.serviceID}
                        </span>
                        <Show when={run.artifactDigest}>
                          {(digest) => (
                            <span class="ea-deploy-run-ver" title={digest()}>
                              {digest().slice(0, 8)}
                            </span>
                          )}
                        </Show>
                        <span class="ea-deploy-run-phase" data-tone={runTone()}>
                          {language.t(`session.agentPanels.deploy.phase.${run.phase}`)}
                        </span>
                      </div>
                      <div class="ea-deploy-run-bottom">
                        <span class="ea-deploy-run-id" title={run.jobID}>
                          {run.jobID}
                        </span>
                        <span title={new Date(run.updated).toLocaleString(language.intl())}>
                          {formatRelative(run.updated, language.intl())}
                        </span>
                      </div>
                      <Show when={run.error}>
                        {(err) => <div class="ea-deploy-run-error">{err()}</div>}
                      </Show>
                    </li>
                  )
                }}
              </For>
            </ul>
          </Show>
        </Show>
      </section>
    </>
  )
}
