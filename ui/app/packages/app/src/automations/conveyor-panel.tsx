import { Button } from "@escape/ui/button"
import { Icon } from "@escape/ui/icon"
import { Loader } from "@escape/ui/loader"
import { useQuery } from "@tanstack/solid-query"
import { createMemo, createSignal, For, Show } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { isConfigObject, serverMessage } from "@/settings/agentic/config"
import { parseLaneStatuses, parseLaneTicket, type LaneStatus, type LaneTicket } from "@/session/agent-panels/agent-wire"
import { serverRequest } from "./api"
import type { AutomationConnection } from "./source"

type ConveyorResult = {
  unavailable: boolean
  message?: string
  lanes: LaneStatus[]
  jobs: LaneTicket[]
  terminalCount: number
}

const TERMINAL_STATES = new Set<LaneTicket["state"]>(["succeeded", "failed", "cancelled", "merged"])

function kindLabel(kind: LaneTicket["kind"], t: ReturnType<typeof useLanguage>["t"]) {
  switch (kind) {
    case "prompt":
      return t("automations.conveyor.kind.prompt")
    case "restart":
      return t("automations.conveyor.kind.restart")
    case "deploy":
      return t("automations.conveyor.kind.deploy")
    default:
      return t("automations.conveyor.kind.command")
  }
}

export function ConveyorJobsPanel(props: {
  connections: AutomationConnection[]
  onOpenSession: (server: AutomationConnection["server"], sessionID: string) => void
}) {
  const language = useLanguage()
  const t = language.t
  const [selectedServer, setSelectedServer] = createSignal<string>()
  const [showFinished, setShowFinished] = createSignal(false)
  const [actionError, setActionError] = createSignal<string>()
  const [actingId, setActingId] = createSignal<string>()

  const connection = createMemo(
    () => props.connections.find((item) => item.server === selectedServer()) ?? props.connections[0],
  )

  const status = useQuery(() => {
    const conn = connection()

    return {
      queryKey: [conn?.ctx.sdk.scope ?? "none", "conveyor-jobs"] as const,
      enabled: !!conn,
      queryFn: async ({ signal }): Promise<ConveyorResult> => {
        if (!conn) return { unavailable: true, lanes: [], jobs: [], terminalCount: 0 }
        const response = await serverRequest(conn.ctx.sdk.http, "/api/job", { signal })

        if (response.status === 503 || response.status === 401 || response.status === 403) {
          return { unavailable: true, message: await serverMessage(response), lanes: [], jobs: [], terminalCount: 0 }
        }

        if (!response.ok) throw new Error(await serverMessage(response))
        const body: unknown = await response.json()
        const lanes = isConfigObject(body) ? parseLaneStatuses(body.data) : []
        const rawJobs = isConfigObject(body) && Array.isArray(body.jobs) ? body.jobs : []
        const jobs = rawJobs.flatMap((row) => {
          const parsed = parseLaneTicket(row)

          return parsed ? [parsed] : []
        })
        const terminalCount =
          isConfigObject(body) && typeof body.terminalCount === "number" ? Math.max(0, body.terminalCount) : 0

        return { unavailable: false, lanes, jobs, terminalCount }
      },
      refetchInterval: 5_000,
      retry: false,
    }
  })

  const visibleJobs = createMemo(() =>
    (status.data?.jobs ?? []).filter((job) => showFinished() || !TERMINAL_STATES.has(job.state)),
  )

  const runAction = async (id: string, action: "hold" | "release" | "cancel") => {
    const conn = connection()

    if (!conn) return
    setActionError(undefined)
    setActingId(id)

    try {
      const response = await serverRequest(conn.ctx.sdk.http, `/api/job/${encodeURIComponent(id)}/${action}`, {
        method: "POST",
      })

      if (!response.ok) {
        setActionError(await serverMessage(response))

        return
      }

      await status.refetch()
    } catch (cause) {
      setActionError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setActingId(undefined)
    }
  }

  const cleanupFinished = async () => {
    const conn = connection()

    if (!conn) return
    setActionError(undefined)
    setActingId("__cleanup__")

    try {
      const response = await serverRequest(conn.ctx.sdk.http, "/api/job/cleanup", { method: "POST" })

      if (!response.ok) {
        setActionError(await serverMessage(response))

        return
      }

      await status.refetch()
    } catch (cause) {
      setActionError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setActingId(undefined)
    }
  }

  return (
    <div data-scrollable class="flex-1 overflow-y-auto">
      <div class="automations-conveyor flex flex-col gap-6">
        <header class="flex flex-wrap items-center justify-between gap-3 border-b-[0.5px] border-v2-border-border-base pb-4">
          <div class="flex flex-col gap-0.5">
            <h2 class="text-[15px] leading-5 font-[560] tracking-[-0.13px] text-v2-text-text-base">
              {t("automations.conveyor.title")}
            </h2>
            <p class="text-[13px] leading-5 text-v2-text-text-muted">{t("automations.conveyor.description")}</p>
          </div>
          <div class="flex flex-wrap items-center gap-2">
            <Show when={props.connections.length > 1}>
              <select
                class="automations-field-select !w-auto text-[12px]"
                aria-label={t("automations.conveyor.server")}
                value={connection()?.server ?? ""}
                onChange={(event) => setSelectedServer(event.currentTarget.value)}
              >
                <For each={props.connections}>
                  {(conn) => <option value={conn.server}>{conn.ctx.sdk.http.url}</option>}
                </For>
              </select>
            </Show>
            <Show when={(status.data?.terminalCount ?? 0) > 0}>
              <Button
                type="button"
                variant="neutral"
                size="small"
                disabled={actingId() === "__cleanup__"}
                onClick={() => void cleanupFinished()}
              >
                {t("automations.conveyor.cleanup", { count: status.data?.terminalCount ?? 0 })}
              </Button>
            </Show>
            <Button
              type="button"
              variant="ghost"
              size="small"
              onClick={() => setShowFinished((value) => !value)}
            >
              {t(showFinished() ? "automations.conveyor.hideFinished" : "automations.conveyor.showFinished")}
            </Button>
            <Button type="button" variant="neutral" size="small" onClick={() => void status.refetch()}>
              <Icon name="refresh" size="small" />
              {t("automations.conveyor.refresh")}
            </Button>
          </div>
        </header>

        <Show when={actionError()}>
          {(message) => (
            <div
              role="alert"
              class="rounded-[6px] border-[0.5px] border-v2-state-fg-danger/40 bg-v2-background-bg-layer-01 px-3 py-2 text-[12px] text-v2-state-fg-danger"
            >
              {message()}
            </div>
          )}
        </Show>

        <Show
          when={!!connection()}
          fallback={
            <div class="py-12 text-center text-[13px] text-v2-text-text-muted">
              {t("automations.conveyor.noServer")}
            </div>
          }
        >
          <Show when={status.isPending}>
            <div class="flex items-center justify-center gap-2 py-12 text-[13px] text-v2-text-text-muted">
              <Loader class="size-4" />
              {t("automations.loading")}
            </div>
          </Show>

          <Show when={status.isError}>
            <div
              role="alert"
              class="rounded-[8px] border-[0.5px] border-v2-state-fg-danger/40 bg-v2-background-bg-layer-01 px-4 py-3 text-[13px] text-v2-state-fg-danger"
            >
              {status.error instanceof Error ? status.error.message : t("automations.failed")}
            </div>
          </Show>

          <Show when={status.data?.unavailable}>
            <div
              role="status"
              class="rounded-[8px] border-[0.5px] border-v2-border-border-muted bg-v2-background-bg-layer-01 px-4 py-3"
            >
              <div class="text-[13px] font-[530] text-v2-text-text-base">{t("settings.lanes.unavailable.title")}</div>
              <p class="mt-0.5 text-[12px] text-v2-text-text-muted">{t("settings.lanes.unavailable.description")}</p>
              <Show when={status.data?.message}>
                {(message) => <p class="mt-1 font-mono text-[11px] text-v2-text-text-faint">{message()}</p>}
              </Show>
            </div>
          </Show>

          <Show when={!status.isPending && !status.isError && status.data && !status.data.unavailable}>
            <section class="flex flex-col gap-2.5">
              <h3 class="text-[13px] font-[530] text-v2-text-text-base">{t("automations.conveyor.lanes")}</h3>
              <Show
                when={(status.data?.lanes.length ?? 0) > 0}
                fallback={
                  <p class="text-[12px] text-v2-text-text-muted">{t("settings.lanes.status.empty")}</p>
                }
              >
                <div class="overflow-x-auto rounded-[8px] border-[0.5px] border-v2-border-border-muted bg-v2-background-bg-layer-01">
                  <table class="w-full text-left text-[12px]">
                    <thead class="border-b-[0.5px] border-v2-border-border-muted text-v2-text-text-faint">
                      <tr>
                        <th class="px-3 py-2 font-medium">{t("settings.lanes.status.lane")}</th>
                        <th class="px-3 py-2 font-medium">{t("settings.lanes.status.concurrency")}</th>
                        <th class="px-3 py-2 font-medium">{t("settings.lanes.status.running")}</th>
                        <th class="px-3 py-2 font-medium">{t("settings.lanes.status.queued")}</th>
                      </tr>
                    </thead>
                    <tbody>
                      <For each={status.data?.lanes ?? []}>
                        {(lane) => (
                          <tr class="border-t-[0.5px] border-v2-border-border-muted first:border-t-0">
                            <td class="px-3 py-2 font-mono text-v2-text-text-base">{lane.lane}</td>
                            <td class="px-3 py-2 tabular-nums text-v2-text-text-muted">{lane.concurrency}</td>
                            <td class="px-3 py-2 tabular-nums text-v2-text-text-base">{lane.running}</td>
                            <td class="px-3 py-2 tabular-nums text-v2-text-text-muted">{lane.queued}</td>
                          </tr>
                        )}
                      </For>
                    </tbody>
                  </table>
                </div>
              </Show>
            </section>

            <section class="flex flex-col gap-2.5">
              <h3 class="text-[13px] font-[530] text-v2-text-text-base">{t("automations.conveyor.jobs")}</h3>
              <Show
                when={visibleJobs().length > 0}
                fallback={
                  <div class="rounded-[8px] border-[0.5px] border-v2-border-border-muted bg-v2-background-bg-layer-01 px-4 py-8 text-center text-[13px] text-v2-text-text-muted">
                    {t("automations.conveyor.empty")}
                  </div>
                }
              >
                <div class="flex flex-col gap-2">
                  <For each={visibleJobs()}>
                    {(job) => (
                      <div class="flex flex-wrap items-center justify-between gap-3 rounded-[8px] border-[0.5px] border-v2-border-border-muted bg-v2-background-bg-layer-01 px-3.5 py-2.5">
                        <div class="flex min-w-0 flex-1 flex-col gap-1">
                          <div class="flex flex-wrap items-center gap-2 text-[12px]">
                            <span class="rounded-[4px] border-[0.5px] border-v2-border-border-base bg-v2-background-bg-base px-1.5 py-0.5 text-[11px] font-medium text-v2-text-text-base">
                              {kindLabel(job.kind, t)}
                            </span>
                            <span class="font-mono text-[11px] text-v2-text-text-base">{job.id}</span>
                            <span class="text-[11px] text-v2-text-text-muted">{job.lane}</span>
                            <span
                              class="rounded-[4px] px-1.5 py-0.5 text-[11px] font-medium"
                              classList={{
                                "bg-v2-background-bg-layer-03 text-v2-text-text-base":
                                  job.state === "running" || job.state === "pending_restart",
                                "text-v2-state-fg-danger": job.state === "failed",
                                "text-v2-state-fg-success": job.state === "succeeded",
                                "text-v2-text-text-muted":
                                  job.state === "queued" ||
                                  job.state === "held" ||
                                  job.state === "scheduled" ||
                                  job.state === "waiting_dep" ||
                                  job.state === "cancelled" ||
                                  job.state === "merged",
                              }}
                            >
                              {job.state}
                            </span>
                            <Show when={job.owner ? connection() : undefined}>
                              {(conn) => (
                                <button
                                  type="button"
                                  onClick={() => props.onOpenSession(conn().server, job.owner!)}
                                  class="font-mono text-[11px] text-v2-text-text-muted underline decoration-v2-border-border-strong underline-offset-2 hover:text-v2-text-text-base"
                                >
                                  {job.owner}
                                </button>
                              )}
                            </Show>
                          </div>
                          <Show when={job.command}>
                            <span class="truncate font-mono text-[11px] text-v2-text-text-faint">{job.command}</span>
                          </Show>
                        </div>

                        <div class="flex shrink-0 items-center gap-1.5">
                          <Show
                            when={
                              job.state === "queued" ||
                              job.state === "scheduled" ||
                              job.state === "waiting_dep"
                            }
                          >
                            <Button
                              type="button"
                              variant="ghost"
                              size="small"
                              disabled={actingId() === job.id}
                              onClick={() => void runAction(job.id, "hold")}
                            >
                              {t("settings.lanes.job.hold")}
                            </Button>
                          </Show>
                          <Show when={job.state === "held"}>
                            <Button
                              type="button"
                              variant="neutral"
                              size="small"
                              disabled={actingId() === job.id}
                              onClick={() => void runAction(job.id, "release")}
                            >
                              {t("settings.lanes.job.release")}
                            </Button>
                          </Show>
                          <Show
                            when={
                              job.state === "queued" ||
                              job.state === "held" ||
                              job.state === "scheduled" ||
                              job.state === "waiting_dep" ||
                              job.state === "running"
                            }
                          >
                            <Button
                              type="button"
                              variant="danger"
                              size="small"
                              disabled={actingId() === job.id}
                              onClick={() => void runAction(job.id, "cancel")}
                            >
                              {t("settings.lanes.job.cancel")}
                            </Button>
                          </Show>
                        </div>
                      </div>
                    )}
                  </For>
                </div>
              </Show>
            </section>
          </Show>
        </Show>
      </div>
    </div>
  )
}
