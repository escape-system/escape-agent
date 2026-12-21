import type { ShellOutputInput } from "@escape/client/promise"
import { sameDirectory } from "@escape/util/path"
import { createMemo, createSignal, Show, type Accessor } from "solid-js"
import type { MountedSession, SessionScreen } from "@escape/plugin/gui"
import { Composer } from "@/composer/composer"
import { composerModelLabelKey, composerModelLabels, composerProviderName } from "@/composer/model-label"
import { useProviders } from "@/providers/catalog/providers"
import { useIntegrations } from "@/providers/catalog/integrations"
import { listProviderKeys, resolveIntegrationForProvider, resolveSubagentKeyLabel } from "@/providers/models/keys"
import { useLanguage } from "@/runtime/i18n/language"
import { useData } from "@/runtime/server/current"
import { useServerSDK } from "@/runtime/server/client"
import { useModelsRegistry } from "@/settings/models/api"
import { useAgenticRequest } from "@/settings/agentic/config"
import { errorMessage } from "@/shell/layout/helpers"
import { showToast } from "@/shell/notifications/toast"
import { VoiceComposer } from "@/voice/composer"
import { useWorkspaceLocation } from "@/workspaces/location"
import { createPeerFeed } from "../agent-panels/agent-events"
import { SessionGoalChip } from "../agent-panels/goal-chip"
import { SessionDeployPill, SessionJobPill } from "../agent-panels/lane-pill"
import { SessionPeerDrawer } from "../agent-panels/peer-drawer"
import type { SessionModel } from "../model"
import { useOpenSessionRoute } from "../session-identity-header"
import { SessionActivityChips, type SessionActivityItem } from "./activity-chips"
import { SessionComposerLane, useComposerLaneAlignment } from "./composer-lane"
import type { SessionComposerController } from "./controller"
import { SessionLocationMissing } from "./location-missing"
import { SessionPluginPills } from "./plugin-pills"
import { SessionQueuePanel } from "./queue-panel"
import { SessionComposerRegion } from "./session-composer-region"
import { SessionFlagsControl } from "./session-flags-control"
import { SubagentBar } from "./subagent-bar"
import { sessionTodos, todoFinished } from "./todos"
import { SessionTodoPill } from "./todo-pill"

export function ActiveSessionComposerRegion(props: {
  session: SessionModel
  /** The routed session as plugins see it, for their composer pills. */
  view: Accessor<MountedSession>
  screen: SessionScreen
  model: SessionComposerController
  suggestionBoundary: () => HTMLElement | undefined
  onReveal: (target: string) => void
}) {
  const location = useWorkspaceLocation()
  const data = useData()
  const server = useServerSDK()
  const request = useAgenticRequest()
  const language = useLanguage()
  const openRoute = useOpenSessionRoute()

  const sessionID = () => props.session.data.info()?.id
  const peerSessionID = () => (props.session.data.isChild() ? sessionID() : undefined)
  const peerFeed = createPeerFeed(peerSessionID)
  const [peersOpen, setPeersOpen] = createSignal(false)

  const missing = createMemo(() => {
    const ref = location().missing
    const info = props.session.data.info()

    if (!ref || !info || !sameDirectory(info.location.directory, ref.directory)) return

    return { directory: info.location.directory, sessionID: info.id, projectID: info.projectID }
  })

  const subagents = createMemo<SessionActivityItem[]>(() =>
    props.model.region.state.background.subagents().map((task) => {
      const child = task.sessionID ? data.session.get(task.sessionID) : undefined
      return {
        ...task,
        agent: task.agent ?? child?.agent,
        provider: child?.model?.providerID,
        model: child?.model?.id,
        key: task.id,
        target: task.partID ?? task.id,
      }
    }),
  )

  const shells = createMemo<SessionActivityItem[]>(() =>
    props.model.region.state.background
      .tasks()
      .flatMap((task) => (task.type === "shell" ? [{ ...task, key: task.id, target: task.id }] : [])),
  )

  const alignment = useComposerLaneAlignment()
  const todos = createMemo(() => sessionTodos(props.session.history.messages(), props.session.data.revertMessageID()))

  const todoEnabled = () =>
    data.location.config
      .list({ directory: location().directory })
      ?.flatMap((entry) => (entry.type === "document" && entry.info.experimental ? [entry.info.experimental] : []))
      .at(-1)?.todo === true

  const todosVisible = () =>
    todoEnabled() && props.session.data.working() && todos().length > 0 && !todos().every(todoFinished)

  const open = (item: SessionActivityItem) => {
    const current = props.session.identity.params.id
    if (!current) return
    if (item.sessionID) return openRoute(current, item.sessionID)
    props.onReveal(item.target)
  }

  const stop = (item: SessionActivityItem) => {
    const jobRequest = item.target.startsWith("job_")
      ? request(`/api/job/${encodeURIComponent(item.target)}/cancel`, { method: "POST" }).then(async (response) => {
          if (!response.ok) {
            const detail = await response.text().catch(() => "")
            throw new Error(detail || `${response.status} ${response.statusText}`)
          }
        })
      : undefined
    const pending = item.sessionID
      ? server.api.session.interrupt({ sessionID: item.sessionID })
      : (jobRequest ??
        server.api.shell.remove({
          id: item.target,
          location: { directory: data.shell.get(item.target)?.location.directory ?? location().directory },
        }))

    return pending.then(
      () => true,
      (error) => {
        showToast({
          title: language.t("common.requestFailed"),
          description: errorMessage(error, language.t("common.requestFailed")),
        })
        return false
      },
    )
  }

  const shell = {
    get directory() {
      return location().directory
    },
    output: (input: ShellOutputInput) => server.api.shell.output(input),
    ended: (id: string) =>
      server.api.shell.get({ id, location: { directory: location().directory } }).then(
        (response) => ({
          status: response.data.status === "running" ? ("killed" as const) : response.data.status,
          exit: response.data.exit,
          completed: response.data.time.completed,
        }),
        () => undefined,
      ),
  }

  const providers = useProviders(() => props.session.data.info()?.location.directory)
  const integrations = useIntegrations(() => props.session.data.info()?.location.directory)
  const registry = useModelsRegistry()

  const modelLabels = createMemo(() =>
    composerModelLabels(
      providers.all(),
      providers.connected().map((provider) => provider.id),
    ),
  )

  const subagentModel = () => {
    const ref =
      props.session.data.info()?.model ??
      props.session.history.messages().findLast((message) => message.type === "assistant")?.model

    if (!ref) return
    const label = modelLabels().get(composerModelLabelKey(ref.providerID, ref.id))
    const provider = providers.all().get(ref.providerID)
    const integration = resolveIntegrationForProvider(integrations.list(), {
      providerID: ref.providerID,
      integrationID: provider?.integrationID,
    })
    const keyHealth = registry.query.data?.available ? registry.query.data.registry.keyHealth : undefined
    const keys = listProviderKeys({
      integration,
      providerID: ref.providerID,
      providerName: provider?.name,
      keyHealth,
    })
    const key = resolveSubagentKeyLabel({ credentialID: ref.credentialID, keys })

    return {
      provider: label
        ? label.provider
        : composerProviderName(
            ref.providerID,
            providers.all(),
            providers.connected().map((provider) => provider.id),
          ),
      name: label?.model ?? ref.id,
      variant: ref.variant,
      key,
    }
  }

  const subagentStatus = () => {
    if (props.session.data.working()) return "running"
    return props.session.data.info()?.outcome
  }

  return (
    <>
      <SessionComposerRegion
        controller={props.model.region}
        subagent={
          <Show when={props.session.data.info()}>
            {(info) => (
              <SubagentBar
                agent={info().agent}
                model={subagentModel()}
                status={subagentStatus()}
                started={info().time.created}
                ended={subagentStatus() === "running" ? undefined : (info().time.idle ?? info().time.updated)}
                onBack={props.model.region.openParent}
                lane={
                  <Show when={info().id}>
                    {(id) => <SessionJobPill sessionID={id()} />}
                  </Show>
                }
                peer={{
                  count: peerFeed.unread,
                  queued: () => peerFeed.queued().length,
                  open: peersOpen,
                  onOpen: () => setPeersOpen((value) => !value),
                }}
              />
            )}
          </Show>
        }
        above={
          <>
            <Show when={!missing() && !props.session.data.isChild()}>
              <SessionComposerLane>
                <div data-slot="composer-status-rail" class="pointer-events-auto">
                  <SessionFlagsControl sessionID={sessionID} />
                  <Show when={sessionID()} keyed>
                    {(id) => (
                      <>
                        <SessionGoalChip sessionID={id} />
                        <SessionJobPill sessionID={id} />
                        <SessionDeployPill sessionID={id} />
                      </>
                    )}
                  </Show>
                  <SessionActivityChips
                    subagents={subagents()}
                    shells={shells()}
                    shell={shell}
                    onOpen={open}
                    onStop={stop}
                    onEmpty={props.model.region.focusPrompt}
                  />
                  <Show when={todosVisible()}>
                    <SessionTodoPill todos={todos()} />
                  </Show>
                </div>
                <SessionPluginPills session={props.view()} screen={props.screen} alignment={alignment} />
              </SessionComposerLane>
              <SessionQueuePanel queue={props.model.queue} hidden={props.model.region.state.blocked()} />
            </Show>
          </>
        }
        composer={
          <Show
            when={missing()}
            keyed
            fallback={
              <div class="@container">
                <VoiceComposer session={props.session.data.info()}>
                  <Composer
                    model={props.model.composer}
                    borderUnderlay
                    readOnly={props.model.queue.undoing()}
                    suggestionBoundary={props.suggestionBoundary}
                  />
                </VoiceComposer>
              </div>
            }
          >
            {(current) => (
              <SessionLocationMissing
                sessionID={current.sessionID}
                projectID={current.projectID}
                directory={current.directory}
              />
            )}
          </Show>
        }
      />
      <Show when={sessionID()} keyed>
        {(id) => (
          <SessionPeerDrawer
            sessionID={id}
            feed={peerFeed}
            open={peersOpen()}
            onClose={() => setPeersOpen(false)}
          />
        )}
      </Show>
    </>
  )
}
