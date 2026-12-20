import { displayName } from "@escape/ui/project-avatar"
import { getFilename } from "@escape/util/path"
import { useMutation, useQueryClient } from "@tanstack/solid-query"
import { createEffect, createMemo, startTransition } from "solid-js"
import { createStore } from "solid-js/store"
import { useLanguage } from "@/runtime/i18n/language"
import { formatServerError } from "@/runtime/server/errors"
import { sessionLabel } from "@/session/title"
import { showToast } from "@/shell/notifications/toast"
import { useLayout } from "@/shell/state/layout"
import { useTabs } from "@/shell/tabs/tabs"
import {
  createAutomation,
  deleteAutomation,
  runAutomationAction,
  updateAutomation,
  type AutomationInfo,
  type CreateAutomationInput,
  type UpdateAutomationInput,
} from "./api"
import { compareAutomations, triggerLabel } from "./format"
import { useAutomationSource, type AutomationConnection, type AutomationEntry } from "./source"

export function createAutomationsController() {
  const source = useAutomationSource()
  const tabs = useTabs()
  const layout = useLayout()
  const language = useLanguage()
  const cache = useQueryClient()

  const [state, set] = createStore<{ query: string; key?: string; showDone: boolean }>({
    query: "",
    showDone: false,
  })

  const entries = createMemo(() =>
    source
      .entries()
      .map((item) => {
        const row = item.row

        const project = item.ctx.projects
          .list()
          .find(
            (project) =>
              project.id === row.projectID && (row.projectID !== "global" || project.worktree === row.directory),
          )

        const name = (id: string) => {
          const session = item.ctx.data.session.get(id)

          return session ? sessionLabel(session) : undefined
        }

        return {
          ...item,
          project,
          projectName: project ? displayName(project) : getFilename(row.directory) || row.directory,
          creator: row.sessionID && name(row.sessionID),
          recipient: row.action.type === "prompt" && row.action.to.session ? name(row.action.to.session) : undefined,
          trigger: triggerLabel(row, language),
        }
      })
      .toSorted((a, b) => compareAutomations(a.row, b.row)),
  )

  const filtered = createMemo(() => {
    const needle = state.query.trim().toLowerCase()

    return entries().filter(({ row, trigger, projectName, creator, recipient }) =>
      [
        row.name,
        row.id,
        trigger,
        projectName,
        row.directory,
        creator,
        recipient,
        row.trigger.type === "event" && row.trigger.server,
        row.action.type === "prompt" && row.action.prompt,
        row.action.type === "code" && row.action.code,
        row.action.type === "shell" && row.action.command,
      ]
        .join(" ")
        .toLowerCase()
        .includes(needle),
    )
  })

  const groups = createMemo(() =>
    statuses.flatMap((status) => {
      const items = filtered().filter((item) => item.row.status === status)

      return items.length ? [{ status, items }] : []
    }),
  )

  const multiProject = createMemo(() => new Set(entries().map((item) => item.projectName)).size > 1)

  const selected = createMemo(() => filtered().find((item) => item.key === state.key) ?? filtered()[0])

  // Pin even the default selection: pausing it may reorder the list, but must not move its inspector.
  createEffect(() => set("key", selected()?.key))
  createEffect(() => {
    const entry = selected()

    if (entry) void entry.ctx.data.location.command.sync({ directory: entry.row.directory }).catch(() => undefined)
  })

  const activeConnection = createMemo<AutomationConnection | undefined>(() => {
    const entry = selected()

    if (entry) return source.connections().find((item) => item.server === entry.server)
    const preferred = layout.home.selection().server ?? tabs.store.at(-1)?.server

    return source.connections().find((item) => item.server === preferred) ?? source.connections()[0]
  })

  const draftTarget = createMemo(() => {
    const entry = selected()

    if (entry) {
      const directory = entry.row.directory

      if (entry.ctx.data.location.command.list({ directory })?.some((command) => command.name === "automation"))
        return { server: entry.server, directory }

      return
    }

    const preferred = layout.home.selection().server ?? tabs.store.at(-1)?.server
    const target = source.enabled().find((entry) => entry.server === preferred) ?? source.enabled()[0]

    if (target) return { server: target.server, directory: target.directories[0]! }
  })

  const change = useMutation(() => ({
    mutationFn: async (input: { entry: AutomationEntry; operation: "pause" | "resume" | "run" | "delete" }) => {
      const { http } = input.entry.ctx.sdk
      const id = input.entry.row.id

      if (input.operation === "delete") {
        await deleteAutomation(http, id)

        return
      }

      await runAutomationAction(http, id, input.operation)
    },
    onSuccess: (_, { entry }) => {
      void cache.invalidateQueries({ queryKey: [entry.ctx.sdk.scope, "automations"], exact: true })
      void cache.invalidateQueries({ queryKey: [entry.ctx.sdk.scope, "automation-runs", entry.row.id], exact: true })
    },
    onError: (error) => {
      showToast({
        variant: "error",
        title: language.t("common.requestFailed"),
        description: formatServerError(error, language.t),
      })
    },
  }))

  const save = async (
    connection: AutomationConnection,
    input: { id?: string; create?: CreateAutomationInput; update?: UpdateAutomationInput },
  ): Promise<AutomationInfo> => {
    const saved = input.id
      ? await updateAutomation(connection.ctx.sdk.http, input.id, input.update ?? {})
      : await createAutomation(connection.ctx.sdk.http, input.create!)

    await cache.invalidateQueries({ queryKey: [connection.ctx.sdk.scope, "automations"], exact: true })
    set("key", `${connection.server}\0${saved.id}`)

    return saved
  }

  return {
    ...source,
    entries,
    filtered,
    groups,
    multiProject,
    selected,
    activeConnection,
    draftTarget,
    language,
    state,
    toggleDone: () => set("showDone", (value) => !value),
    setQuery: (query: string) => set("query", query),
    select: (key: string) => set("key", key),
    context: (entry: { projectName: string }) => (multiProject() ? [entry.projectName] : []),
    busy: () => change.isPending,
    running: (entry: AutomationEntry) =>
      !!entry.row.running ||
      (change.isPending && change.variables?.operation === "run" && change.variables.entry.key === entry.key),
    update: (entry: AutomationEntry, operation: "pause" | "resume" | "run" | "delete") => {
      if (!change.isPending) change.mutate({ entry, operation })
    },
    save,
    openSession(entry: AutomationEntry, sessionId: string) {
      const tab = tabs.addSessionTab({ server: entry.server, sessionId })

      if (tab.type === "session") tabs.rememberSessionRoute(tab, sessionId)
      void startTransition(() => tabs.select(tab))
    },
    openNewAutomation(prompt?: string) {
      const target = draftTarget()

      if (!target) return
      const prefix = "/automation "
      const placeholder = prompt ?? language.t("automations.placeholder")
      const text = placeholder.startsWith(prefix) ? placeholder : `${prefix}${placeholder}`
      void tabs.newDraft({ server: target.server, directory: target.directory }, text)
    },
    fixInSession(entry: AutomationEntry) {
      const row = entry.row
      const output = row.lastOutput?.trim()
      const tail = output && output.length > MAX_FIX_OUTPUT ? output.slice(-MAX_FIX_OUTPUT) : output

      const prompt = tail
        ? language.t("automations.fixPromptWithError", { name: row.name, id: row.id, error: tail })
        : language.t("automations.fixPrompt", { name: row.name, id: row.id })

      void tabs.newDraft({ server: entry.server, directory: entry.row.directory }, prompt)
    },
  }
}

const MAX_FIX_OUTPUT = 2000

const statuses: AutomationInfo["status"][] = ["active", "paused", "done"]

export type AutomationItem = ReturnType<ReturnType<typeof createAutomationsController>["entries"]>[number]
