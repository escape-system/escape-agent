import { createSimpleContext } from "@escape/ui/context"
import { useQueries, useQueryClient } from "@tanstack/solid-query"
import { createEffect, createMemo, onCleanup } from "solid-js"
import { ServerConnection, useServers } from "@/runtime/server/registry"
import { useGlobal } from "@/runtime/server/runtime"
import { useLayout } from "@/shell/state/layout"
import { useTabs } from "@/shell/tabs/tabs"
import { listAutomations, type AutomationInfo } from "./api"

export const { use: useAutomationSource, provider: AutomationSourceProvider } = createSimpleContext({
  name: "AutomationSource",
  init: () => {
    const global = useGlobal()
    const servers = useServers()
    const layout = useLayout()
    const tabs = useTabs()
    const queryClient = useQueryClient()

    const connections = createMemo(() =>
      servers.visible.flatMap((conn) => {
        const server = ServerConnection.key(conn)
        const ctx = global.serverCtx(server)

        // Skip unlisted or unauthorized servers so we never spam rejected requests.
        if (!ctx) return []
        const selected = layout.home.selection()
        const last = tabs.store.at(-1)
        const route = layout.route()
        const open = route.type === "automations"

        const draft =
          route.type === "draft"
            ? tabs.store.find((tab) => tab.type === "draft" && tab.draftID === route.draftID)
            : undefined

        const active =
          route.type === "session" && route.server === server
            ? ctx.data.session.get(route.sessionId)?.location.directory
            : draft?.type === "draft" && draft.server === server
              ? draft.directory
              : undefined

        const directories = [
          ...new Set(
            [
              active,
              selected.server === server ? selected.directory : undefined,
              last?.server === server
                ? last.type === "draft"
                  ? last.directory
                  : ctx.data.session.get(last.routeSessionId ?? last.sessionId)?.location.directory
                : undefined,
              ...(open
                ? [
                    ...tabs.store.flatMap((tab) =>
                      tab.server !== server
                        ? []
                        : tab.type === "draft"
                          ? [tab.directory]
                          : [ctx.data.session.get(tab.routeSessionId ?? tab.sessionId)?.location.directory],
                    ),
                    ...ctx.projects.used().map((p) => p.worktree),
                  ]
                : []),
            ].filter((directory): directory is string => !!directory),
          ),
        ]

        if (!directories.length && ctx.sync.data.path.home) directories.push(ctx.sync.data.path.home)

        return [{ server, conn, ctx, directories }]
      }),
    )

    // Invalidate queries immediately when SSE reports an automation mutation or fire.
    createEffect(() => {
      const cleanups = connections().map(({ ctx }) =>
        ctx.sdk.event.listen((raw) => {
          const event = raw as unknown as { type?: string; data?: { automationID?: unknown } }

          if (event.type !== "automation.updated" && event.type !== "automation.fired") return
          void queryClient.invalidateQueries({ queryKey: [ctx.sdk.scope, "automations"], exact: true })
          const id = typeof event.data?.automationID === "string" ? event.data.automationID : undefined

          if (id) {
            void queryClient.invalidateQueries({ queryKey: [ctx.sdk.scope, "automation-runs", id], exact: true })
          }
        }),
      )

      onCleanup(() => cleanups.forEach((fn) => fn()))
    })

    // Sync command catalogs for open folders so "Ask in session" (/automation) knows where it is offered.
    createEffect(() => {
      if (layout.route().type !== "automations") return

      for (const { ctx, directories } of connections()) {
        for (const directory of directories) void ctx.data.location.command.sync({ directory }).catch(() => undefined)
      }
    })

    const enabled = createMemo(() =>
      connections().flatMap((item) => {
        const directories = item.directories.filter((directory) =>
          item.ctx.data.location.command.list({ directory })?.some((command) => command.name === "automation"),
        )

        return directories.length ? [{ ...item, directories }] : []
      }),
    )

    // REST reads do not wait on SSE "connected": start immediately once serverCtx exists.
    // Poll faster while open and any row is running, 5s open, 30s closed (if rows or /automation present).
    const queries = useQueries(() => ({
      queries: connections().map((item) => {
        const open = layout.route().type === "automations"
        const offered = enabled().some((target) => target.server === item.server)
        const interval = open ? 5_000 : 30_000

        return {
          queryKey: [item.ctx.sdk.scope, "automations"] as const,
          queryFn: ({ signal }: { signal: AbortSignal }) =>
            listAutomations(item.ctx.sdk.http, undefined, { signal }),
          select: (rows: AutomationInfo[]) => () => rows,
          retry: false,
          refetchInterval: (query: { state: { data?: AutomationInfo[] } }) =>
            open && query.state.data?.some((row) => row.running)
              ? 1_000
              : open || query.state.data?.length || offered
                ? interval
                : false,
        }
      }),
    }))

    const entries = createMemo(() =>
      connections().flatMap((item, index) => {
        const query = queries[index]

        if (!query?.isSuccess) return []

        return (query.data?.() ?? []).map((row) => ({ ...item, row, key: `${item.server}\0${row.id}` }))
      }),
    )

    const errorMessage = createMemo(() => {
      for (const query of queries) {
        if (query.isError) {
          return query.error instanceof Error ? query.error.message : String(query.error)
        }
      }

      return undefined
    })

    return {
      connections,
      enabled,
      entries,
      loading: () => connections().length > 0 && queries.some((query) => query.isPending),
      failed: () => queries.length > 0 && queries.every((query) => query.isError),
      partialError: errorMessage,
    }
  },
})

export type AutomationEntry = ReturnType<ReturnType<typeof useAutomationSource>["entries"]>[number]
export type AutomationConnection = ReturnType<ReturnType<typeof useAutomationSource>["connections"]>[number]
