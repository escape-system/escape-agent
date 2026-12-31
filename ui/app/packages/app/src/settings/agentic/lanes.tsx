import { createSignal, For, onCleanup, Show, type Component } from "solid-js"
import { Button } from "@escape/ui/button"
import { useQuery } from "@tanstack/solid-query"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerSDK } from "@/runtime/server/client"
import { showToast } from "@/shell/notifications/toast"
import { SettingsList } from "@/settings/list"
import { SettingsRow } from "@/settings/row"
import { createAgenticConfig, isConfigObject, serverMessage, useAgenticRequest } from "./config"
import { InlineError, NumberField, RestartNotice } from "./fields"
import "./agentic.css"

import { parseLaneTicket, type LaneTicket } from "@/session/agent-panels/agent-wire"

type LaneStatus = {
  lane: string
  concurrency: number
  running: number
  queued: number
}

type LaneResult = {
  unavailable: boolean
  message?: string
  lanes: LaneStatus[]
  jobs: LaneTicket[]
  terminalCount: number
}

const TERMINAL_JOB_STATES = new Set<LaneTicket["state"]>(["succeeded", "failed", "cancelled", "merged"])

const LANES = [
  { key: "cargo", fallback: 1 },
  { key: "node", fallback: 1 },
  { key: "network", fallback: 4 },
  { key: "gpu", fallback: 1 },
  { key: "default", fallback: 8 },
] as const

export const SettingsLanes: Component = () => {
  const language = useLanguage()
  const config = createAgenticConfig()
  const sdk = useServerSDK()
  const request = useAgenticRequest()

  const section = () => config.section("lanes")
  const concurrency = (key: string) =>
    typeof section()[key] === "number" ? (section()[key] as number) : undefined
  const commit = (changes: Record<string, unknown>) => void config.save("lanes", changes)
  const knownLaneKeys = new Set<string>(LANES.map((item) => item.key))
  const customLaneKeys = () => {
    const keys = new Set<string>()
    for (const key of Object.keys(section())) {
      if (key !== "max_queue" && !knownLaneKeys.has(key) && typeof section()[key] === "number") {
        keys.add(key)
      }
    }
    for (const item of status.data?.lanes ?? []) {
      if (!knownLaneKeys.has(item.lane)) {
        keys.add(item.lane)
      }
    }
    return [...keys].sort()
  }

  const status = useQuery(() => ({
    queryKey: [sdk.scope, "settings-lane-status"],
    queryFn: async (): Promise<LaneResult> => {
      const response = await request("/api/job")

      if (response.status === 503) {
        return { unavailable: true, message: await serverMessage(response), lanes: [], jobs: [], terminalCount: 0 }
      }

      if (!response.ok) throw new Error(await serverMessage(response))
      const body: unknown = await response.json()
      const data = isConfigObject(body) && Array.isArray(body.data) ? body.data : []
      const rawJobs = isConfigObject(body) && Array.isArray(body.jobs) ? body.jobs : []
      const jobs = rawJobs
        .flatMap((row) => {
          const parsed = parseLaneTicket(row)
          return parsed ? [parsed] : []
        })
        .filter((job) => !TERMINAL_JOB_STATES.has(job.state))
      const terminalCount =
        isConfigObject(body) && typeof body.terminalCount === "number" ? Math.max(0, body.terminalCount) : 0

      return { unavailable: false, lanes: data.filter(isLaneStatus), jobs, terminalCount }
    },
    staleTime: 30_000,
    retry: false,
  }))

  const [actionError, setActionError] = createSignal<string>()

  const jobStateLabel = (state: LaneTicket["state"]) => {
    switch (state) {
      case "queued":
        return language.t("settings.lanes.job.state.queued")
      case "running":
        return language.t("settings.lanes.job.state.running")
      case "held":
        return language.t("settings.lanes.job.state.held")
      case "scheduled":
        return language.t("settings.lanes.job.state.scheduled")
      case "waiting_dep":
        return language.t("settings.lanes.job.state.waitingDep")
      case "pending_restart":
        return language.t("settings.lanes.job.state.pendingRestart")
      case "succeeded":
        return language.t("settings.lanes.job.state.succeeded")
      case "failed":
        return language.t("settings.lanes.job.state.failed")
      case "cancelled":
        return language.t("settings.lanes.job.state.cancelled")
      case "merged":
        return language.t("settings.lanes.job.state.merged")
      default:
        return state
    }
  }

  const stopEvents = sdk.event.listen((raw) => {
    const type = (raw as { type?: string }).type
    if (!type) return
    if (type.startsWith("job.") || type.startsWith("lane.")) {
      void status.refetch()
    }
  })
  onCleanup(stopEvents)

  const jobAction = async (id: string, action: "hold" | "release" | "cancel") => {
    setActionError(undefined)
    try {
      const res = await request(`/api/job/${encodeURIComponent(id)}/${action}`, { method: "POST" })
      if (!res.ok) {
        const message = await serverMessage(res)
        setActionError(message)
        showToast({ variant: "error", title: language.t("common.requestFailed"), description: message })
        return
      }
      await status.refetch()
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause)
      setActionError(message)
      showToast({ variant: "error", title: language.t("common.requestFailed"), description: message })
    }
  }

  const cleanupFinished = async () => {
    setActionError(undefined)
    try {
      const res = await request("/api/job/cleanup", { method: "POST" })
      if (!res.ok) {
        const message = await serverMessage(res)
        setActionError(message)
        showToast({ variant: "error", title: language.t("common.requestFailed"), description: message })
        return
      }
      await status.refetch()
    } catch (cause) {
      const message = cause instanceof Error ? cause.message : String(cause)
      setActionError(message)
      showToast({ variant: "error", title: language.t("common.requestFailed"), description: message })
    }
  }

  return (
    <>
      <div class="settings-tab-header">
        <div class="settings-tab-header-row">
          <div class="flex flex-col gap-1">
            <h2 class="settings-tab-title">{language.t("settings.tab.lanes")}</h2>
            <span class="text-11-regular text-v2-text-text-muted">{language.t("settings.lanes.description")}</span>
          </div>
        </div>
      </div>

      <div class="settings-tab-body">
        <RestartNotice show={config.restart()} />
        <InlineError message={config.error() ?? actionError()} />
        <div class="settings-section">
          <SettingsList>
            <For each={LANES}>
              {(item) => (
                <SettingsRow
                  title={language.t(`settings.lanes.row.${item.key}.title`)}
                  description={language.t(`settings.lanes.row.${item.key}.description`)}
                >
                  <NumberField
                    label={language.t(`settings.lanes.row.${item.key}.title`)}
                    testid={`settings-lanes-${item.key}`}
                    value={concurrency(item.key)}
                    fallback={item.fallback}
                    onCommit={(value) => commit({ [item.key]: value })}
                  />
                </SettingsRow>
              )}
            </For>
            <For each={customLaneKeys()}>
              {(key) => (
                <SettingsRow title={key} description={language.t("settings.lanes.description")}>
                  <NumberField
                    label={key}
                    testid={`settings-lanes-${key}`}
                    value={concurrency(key)}
                    fallback={1}
                    onCommit={(value) => commit({ [key]: value })}
                  />
                </SettingsRow>
              )}
            </For>
          </SettingsList>
        </div>

        <div class="settings-section">
          <div class="flex items-center justify-between gap-3">
            <div class="settings-section-title">{language.t("settings.lanes.status.title")}</div>
            <div class="flex items-center gap-2">
              <Show when={(status.data?.terminalCount ?? 0) > 0}>
                <Button
                  variant="ghost-muted"
                  size="small"
                  data-testid="settings-lanes-cleanup"
                  onClick={() => void cleanupFinished()}
                >
                  {language.t("settings.lanes.status.clearFinished", {
                    count: status.data?.terminalCount ?? 0,
                  })}
                </Button>
              </Show>
              <Button
                variant="ghost-muted"
                size="small"
                data-testid="settings-lanes-refresh"
                onClick={() => void status.refetch()}
              >
                {language.t("settings.lanes.status.refresh")}
              </Button>
            </div>
          </div>

          <Show when={status.data?.unavailable}>
            <div
              role="status"
              data-testid="settings-lanes-unavailable"
              class="rounded-md border border-v2-border-border-base px-3 py-2"
            >
              <div class="text-12-medium">{language.t("settings.lanes.unavailable.title")}</div>
              <div class="text-11-regular text-v2-text-text-muted">{language.t("settings.lanes.unavailable.description")}</div>
              <Show when={status.data?.message}>
                {(message) => <div class="text-11-regular text-v2-text-text-faint">{message()}</div>}
              </Show>
            </div>
          </Show>

          <Show when={status.isPending}>
            <div class="text-12-regular text-v2-text-text-muted">{language.t("settings.lanes.status.loading")}</div>
          </Show>
          <Show when={status.isError}>
            <div role="alert" class="text-12-regular text-v2-state-fg-danger">
              {status.error instanceof Error ? status.error.message : language.t("settings.agentic.loadFailed")}
            </div>
          </Show>

          <Show when={!status.data?.unavailable && !status.isPending && !status.isError}>
            <Show
              when={status.data?.lanes.length}
              fallback={<div class="text-12-regular text-v2-text-text-muted">{language.t("settings.lanes.status.empty")}</div>}
            >
              <table class="w-full text-left text-12-regular" data-testid="settings-lanes-status">
                <thead class="text-11-regular text-v2-text-text-muted">
                  <tr>
                    <th class="py-1 font-normal">{language.t("settings.lanes.status.lane")}</th>
                    <th class="py-1 font-normal">{language.t("settings.lanes.status.concurrency")}</th>
                    <th class="py-1 font-normal">{language.t("settings.lanes.status.running")}</th>
                    <th class="py-1 font-normal">{language.t("settings.lanes.status.queued")}</th>
                  </tr>
                </thead>
                <tbody>
                  <For each={status.data?.lanes ?? []}>
                    {(lane) => (
                      <tr class="border-t border-v2-border-border-base">
                        <td class="py-1 font-mono">{lane.lane}</td>
                        <td class="py-1 tabular-nums">{lane.concurrency}</td>
                        <td class="py-1 tabular-nums">{lane.running}</td>
                        <td class="py-1 tabular-nums">{lane.queued}</td>
                      </tr>
                    )}
                  </For>
                </tbody>
              </table>
            </Show>
          </Show>

          <Show when={(status.data?.jobs.length ?? 0) > 0}>
            <div class="mt-4 flex flex-col gap-2" data-testid="settings-jobs-list">
              <For each={status.data?.jobs ?? []}>
                {(job) => (
                  <div class="flex items-center justify-between gap-2 rounded-md border border-v2-border-border-base px-2.5 py-1.5 text-12-regular">
                    <div class="flex min-w-0 flex-col gap-0.5">
                      <div class="flex items-center gap-2">
                        <span class="font-mono text-11-medium text-v2-text-text-strong">{job.id}</span>
                        <span class="text-11-regular text-v2-text-text-muted">{job.lane}</span>
                        <span class="rounded bg-v2-background-bg-layer-01 px-1.5 py-0.5 text-10-medium text-v2-text-text-strong">
                          {jobStateLabel(job.state)}
                        </span>
                      </div>
                      <Show when={job.command}>
                        <span class="truncate font-mono text-11-regular text-v2-text-text-faint">{job.command}</span>
                      </Show>
                    </div>
                    <div class="flex shrink-0 items-center gap-1">
                      <Show when={job.state === "queued" || job.state === "scheduled" || job.state === "waiting_dep"}>
                        <Button variant="ghost-muted" size="small" onClick={() => void jobAction(job.id, "hold")}>
                          {language.t("settings.lanes.job.hold")}
                        </Button>
                      </Show>
                      <Show when={job.state === "held"}>
                        <Button variant="ghost-muted" size="small" onClick={() => void jobAction(job.id, "release")}>
                          {language.t("settings.lanes.job.release")}
                        </Button>
                      </Show>
                      <Show when={job.state === "queued" || job.state === "held" || job.state === "scheduled" || job.state === "waiting_dep" || job.state === "running"}>
                        <Button variant="ghost-muted" size="small" onClick={() => void jobAction(job.id, "cancel")}>
                          {language.t("settings.lanes.job.cancel")}
                        </Button>
                      </Show>
                    </div>
                  </div>
                )}
              </For>
            </div>
          </Show>
        </div>
      </div>
    </>
  )
}

function isLaneStatus(value: unknown): value is LaneStatus {
  return isConfigObject(value) && typeof value.lane === "string"
}
