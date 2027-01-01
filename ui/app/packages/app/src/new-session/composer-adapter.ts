import { base64Encode } from "@escape/util/encode"
import { Session } from "@escape/schema/session"
import { getOwner, onCleanup, startTransition } from "solid-js"
import type { NewSessionComposerAdapter } from "@/composer/adapter"
import { useComposerState } from "@/composer/persistence"
import { createComposerControls, createComposerModelSelection } from "@/composer/selection"
import { createComposerProjectControls } from "./project/controller"
import { useLanguage } from "@/runtime/i18n/language"
import { useLocal } from "@/providers/models/selection"
import { useData, useServer } from "@/runtime/server/current"
import { useServerSDK } from "@/runtime/server/client"
import { useTabs } from "@/shell/tabs/tabs"
import { useWorkspaceLocation } from "@/workspaces/location"
import { createWorktree } from "@/workspaces/create"
import { showToast } from "@/shell/notifications/toast"
import { SessionRouteKey, SessionStateKey } from "@/runtime/server/scope"
import { createSessionMessageHandoff } from "@/session/handoff"
import type { DraftMcpControls } from "./mcp"
import { flushDraftFlagsToSession } from "@/session/composer/session-flags-api"
import { useAgenticRequest } from "@/settings/agentic/config"
import {
  copyablePromptText,
  NEW_SESSION_TIMEOUTS,
  newSessionErrorMessage,
  withPhaseTimeout,
} from "./machine"

export function createNewSessionComposerAdapter(props: {
  draftID: string
  worktree: () => string
  branch: () => string | undefined
  submitted: () => void
  mcp: DraftMcpControls
}) {
  const prompt = useComposerState()
  const state = prompt.capture()
  const local = useLocal()
  const data = useData()
  const server = useServer()
  const serverSDK = useServerSDK()
  const tabs = useTabs()
  const location = useWorkspaceLocation()
  const language = useLanguage()
  const agenticRequest = useAgenticRequest()
  const model = createComposerModelSelection({ agent: () => local.agent.current() })
  const controls = createComposerControls({ model })
  const owner = getOwner()
  const handoffs = new Set<ReturnType<typeof createSessionMessageHandoff>>()

  if (owner) {
    onCleanup(() => {
      for (const handle of handoffs) handle.dispose()
      handoffs.clear()
    })
  }

  const notifyRollbackFailure = (title: string, description: string, submittedText: string, draftDirty: boolean) => {
    const copyPayload = copyablePromptText(submittedText, description)
    showToast({
      variant: "error",
      persistent: draftDirty,
      title,
      description: draftDirty
        ? `${description} (${language.t("prompt.toast.draftPreserved")})`
        : description,
      actions: draftDirty
        ? [
            {
              label: language.t("common.copy"),
              onClick: () => {
                void navigator.clipboard?.writeText(copyPayload).catch(() => undefined)
              },
            },
            { label: language.t("common.dismiss"), onClick: "dismiss" },
          ]
        : undefined,
    })
  }

  const adapter: NewSessionComposerAdapter = {
    kind: "new-session",
    state,
    ready: prompt.ready,
    controls,
    working: () => false,
    submitted: props.submitted,
    async start(selection, submission, message) {
      const draftID = props.draftID
      const currentDirectory = location().directory
      const projectDirectory =
        data.location.info({ directory: currentDirectory })?.project.canonical ?? currentDirectory
      const worktree = props.worktree()
      const branch = props.branch()
      const mcp = props.mcp.capture()
      const id = Session.ID.create()
      const submittedText = message.text

      // Show the pending session tab immediately for ALL worktree modes (main, existing, and create).
      const pending = tabs.prepareSession(
        draftID,
        { server: server.key, sessionId: id },
        { message, selection, worktree: worktree === "create" },
      )
      await pending.ready

      let rolledBack = false
      const rollback = async (nextWorktree?: string, errorTitle?: string, errorDescription?: string) => {
        if (rolledBack) return
        rolledBack = true
        if (worktree === "create") {
          data.project.invalidate()
          await data.project.sync().catch(() => undefined)
        }
        const outcome = await pending.rollback(nextWorktree)
        if (errorTitle && errorDescription) {
          notifyRollbackFailure(errorTitle, errorDescription, submittedText, outcome.draftDirty)
        }
      }

      const worktreeAbort = new AbortController()
      const sessionDirectory = await resolveSessionDirectory({
        projectDirectory,
        worktree,
        branch,
        data,
        serverSDK,
        signal: worktreeAbort.signal,
      }).catch(async (error) => {
        await rollback(
          undefined,
          language.t("prompt.toast.worktreeCreateFailed.title"),
          newSessionErrorMessage(error, language.t("common.requestFailed")),
        )
        return undefined
      })

      if (!sessionDirectory) {
        if (!rolledBack) {
          await rollback(
            undefined,
            language.t("prompt.toast.worktreeCreateFailed.title"),
            language.t("common.requestFailed"),
          )
        }
        return
      }

      // MCP toggles and session creation must not hold the composer on the draft.
      // The prompt gate below waits for both, so the first message still lands once.
      const mcpReady = withPhaseTimeout(
        props.mcp.prepare(sessionDirectory, mcp),
        NEW_SESSION_TIMEOUTS.mcpPrepareMs,
        "preparing_mcp",
      ).catch((error) => {
        showToast({
          variant: "error",
          title: language.t("session.summary.mcp.prepareFailed"),
          description: newSessionErrorMessage(error, language.t("common.requestFailed")),
        })
        return false
      })

      const created = data.session.create({
        id,
        agent: selection.agent,
        model: {
          id: selection.model.modelID,
          providerID: selection.model.providerID,
          variant: selection.variant,
          ...(selection.model.credentialID ? { credentialID: selection.model.credentialID } : {}),
        },
        location: { directory: sessionDirectory },
      })

      const sessionKey = SessionStateKey.from(
        serverSDK.scope,
        SessionRouteKey.fromRoute(base64Encode(sessionDirectory), created.id),
      )

      const handoff = createSessionMessageHandoff(sessionKey, created.id, serverSDK.event)
      handoffs.add(handoff)

      const creation = withPhaseTimeout(
        created.request,
        NEW_SESSION_TIMEOUTS.sessionCreateMs,
        "creating_session",
      ).then(
        () => ({ ok: true as const }),
        async (error) => {
          handoff.dispose()
          handoffs.delete(handoff)
          await rollback(
            sessionDirectory,
            language.t("prompt.toast.sessionCreateFailed.title"),
            newSessionErrorMessage(error, language.t("common.requestFailed")),
          )
          return { ok: false as const, error }
        },
      )

      let flagsFlushed: Promise<void> | undefined
      const flushFlagsOnce = () => {
        flagsFlushed ??= flushDraftFlagsToSession(agenticRequest, draftID, created.id).catch((error) => {
          showToast({
            variant: "error",
            title: language.t("prompt.toast.flagsSaveFailed.title"),
            description: newSessionErrorMessage(error, language.t("common.requestFailed")),
          })
        })
        return flagsFlushed
      }

      const afterCreation = async <T>(run: () => Promise<T>) => {
        const mcpOk = await mcpReady
        if (!mcpOk) {
          handoff.dispose()
          handoffs.delete(handoff)
          const createdResult = await creation
          if (createdResult.ok) {
            await data.session.remove(created.id).catch(() => undefined)
          }
          props.mcp.remember(sessionDirectory, mcp)
          await rollback(sessionDirectory)
          throw new Error(language.t("session.summary.mcp.prepareFailed"))
        }
        const result = await creation
        if (!result.ok) throw result.error
        await flushFlagsOnce()
        return run()
      }

      // Kick off flag persistence once creation resolves without blocking the initial tab transition.
      void creation.then((result) => {
        if (result.ok) void flushFlagsOnce()
      })

      const cleanupReady = startTransition(() => {
        local.session.promote(sessionDirectory, created.id, {
          agent: selection.agent,
          model: selection.model,
          variant: selection.variant ?? null,
          choices: model.remembered(),
        })

        submission.retarget(
          prompt.capture(
            { dir: base64Encode(sessionDirectory), id: created.id },
            { server: server.key, scope: serverSDK.scope },
          ),
          { preserveDraft: true },
        )
      })

      return {
        cleanupReady,
        complete: async () => {
          const result = await creation
          if (!result.ok) return
          await pending.complete(submission.target())
        },
        session: {
          id: created.id,
          directory: sessionDirectory,
          handoff,
          api: {
            command: (input) => afterCreation(() => serverSDK.api.session.command(input)),
            shell: (input) => afterCreation(() => serverSDK.api.session.shell(input)),
            switchAgent: (input) => afterCreation(() => serverSDK.api.session.switchAgent(input)),
            switchModel: (input) => afterCreation(() => serverSDK.api.session.switchModel(input)),
            revert: { commit: (input) => afterCreation(() => serverSDK.api.session.revert.commit(input)) },
          },
          data: {
            location: data.location,
            session: {
              setStatus: data.session.setStatus,
              requestStop: data.session.requestStop,
              releaseStop: data.session.releaseStop,
              prompt: (input) =>
                data.session.prompt({
                  ...input,
                  gate: Promise.all([input.gate, afterCreation(async () => undefined)]),
                }),
            },
          },
          current: () => data.session.get(created.id),
          admitted: (messageID) =>
            data.session.input.has(created.id, messageID) || !!data.session.message.get(created.id, messageID),
        },
      }
    },
  }

  return {
    adapter,
    project: createComposerProjectControls({ draftId: props.draftID, worktree: props.worktree }),
    model,
    ready: prompt.ready,
  }
}

async function resolveSessionDirectory(input: {
  projectDirectory: string
  worktree: string
  branch?: string
  data: ReturnType<typeof useData>
  serverSDK: ReturnType<typeof useServerSDK>
  signal: AbortSignal
}) {
  if (input.worktree === "main") return input.projectDirectory
  if (input.worktree !== "create") return input.worktree

  return withPhaseTimeout(
    createWorktree({
      api: input.serverSDK.api,
      data: input.data,
      directory: input.projectDirectory,
      project: input.data.location.info({ directory: input.projectDirectory })?.project,
      branch: input.branch,
      signal: input.signal,
    }),
    NEW_SESSION_TIMEOUTS.worktreeCreateMs,
    "resolving_directory",
    () => input.signal.abort(),
  )
}
