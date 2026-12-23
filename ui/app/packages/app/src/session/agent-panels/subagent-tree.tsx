import { Icon } from "@escape/ui/icon"
import { useSecondNow } from "@escape/session-ui/relative-time"
import { For, Show, createEffect, createMemo, createSignal } from "solid-js"
import { useProviders } from "@/providers/catalog/providers"
import {
  chainIndexOf,
  comparePickerModels,
  effectiveAgentChain,
  favoriteRefs,
  modelReference,
  normalizeModelRef,
  pickerVisible,
} from "@/providers/models/policy"
import { useLanguage } from "@/runtime/i18n/language"
import { useServerSDK } from "@/runtime/server/client"
import { useServer } from "@/runtime/server/current"
import { formatElapsed } from "@/session/composer/activity-chips"
import { useOpenSessionRoute } from "@/session/session-identity-header"
import { useModelsRegistry } from "@/settings/models/api"
import { errorMessage } from "@/shell/layout/helpers"
import { showToast } from "@/shell/notifications/toast"
import { sessionParentID } from "@/shell/routes/session"
import { useSubagentTreeQuery } from "./agent-queries"
import type { SubagentNode, SubagentRetry } from "./agent-wire"
import { shortModelName, SubagentTreeRow, type TreeRelation } from "./subagent-tree-row"
import {
  isNodeBusy,
  readSubagentTreeCollapsed,
  subagentCount,
  subagentCountIn,
  subagentTreeNotice,
  writeSubagentTreeCollapsed,
} from "./subagent-tree-state"

type FilterMode = "all" | "busy" | "failed" | "interrupted" | "completed"

type PickerOption = {
  providerID: string
  providerName: string
  id: string
  name: string
  ref: string
  favorite: boolean
}

export function SubagentTreeContent(props: {
  sessionID: string
  tree: ReturnType<typeof useSubagentTreeQuery>
  inline?: boolean
  onSelectSession?: () => void
  onModelPickerChange?: (open: boolean) => void
}) {
  const language = useLanguage()
  const server = useServer()
  const sdk = useServerSDK()
  const open = useOpenSessionRoute()

  const directory = () => server.ctx.data.session.get(props.sessionID)?.location.directory
  const providers = useProviders(directory)
  const registry = useModelsRegistry({ usage: () => false })

  const [filter, setFilter] = createSignal<FilterMode>("all")
  const [search, setSearch] = createSignal("")
  const [expandedBranches, setExpandedBranches] = createSignal<Record<string, boolean>>({})
  const [allBranchesExpanded, setAllBranchesExpanded] = createSignal(false)
  const [stoppingIDs, setStoppingIDs] = createSignal<Record<string, boolean>>({})
  const [switchingNode, setSwitchingNode] = createSignal<SubagentNode>()
  const [modelSearch, setModelSearch] = createSignal("")
  const [savingModel, setSavingModel] = createSignal<string>()
  let modelSearchInput: HTMLInputElement | undefined

  const openModelPicker = (node: SubagentNode) => {
    setModelSearch("")
    setSwitchingNode(node)
    props.onModelPickerChange?.(true)
    queueMicrotask(() => modelSearchInput?.focus())
  }

  const closeModelPicker = () => {
    setSwitchingNode(undefined)
    setModelSearch("")
    props.onModelPickerChange?.(false)
  }

  createEffect(() => {
    if (!switchingNode()) return
    // Close picker if target node disappears from tree.
    if (!nodes().some((item) => item.id === switchingNode()?.id)) closeModelPicker()
  })

  const nodes = createMemo(() => (props.tree.data?.available ? props.tree.data.value.nodes : []))
  const retries = createMemo<SubagentRetry[]>(() =>
    props.tree.data?.available ? (props.tree.data.value.retries ?? []) : [],
  )
  const retriesBySession = createMemo(() => new Map(retries().map((retry) => [retry.sessionID, retry])))
  const now = useSecondNow(() => nodes().some(isNodeBusy) || retries().length > 0)
  const rootID = createMemo(() => (props.tree.data?.available ? props.tree.data.value.root : undefined))
  const byID = createMemo(() => new Map(nodes().map((node) => [node.id, node])))
  const count = createMemo(() => subagentCount(nodes(), rootID()))
  const notice = createMemo(() =>
    subagentTreeNotice({ isError: props.tree.isError, error: props.tree.error, data: props.tree.data }),
  )

  const visualParent = (node: SubagentNode) => node.parentID ?? node.peerID
  const visualDepth = (node: SubagentNode) => (node.peerID ? Math.max(node.depth, 1) : node.depth)

  const childCountByParent = createMemo(() => {
    const counts = new Map<string, number>()
    for (const node of nodes()) {
      const parent = visualParent(node)
      if (parent) counts.set(parent, (counts.get(parent) ?? 0) + 1)
    }
    return counts
  })

  const hasGrandchildren = createMemo(() => nodes().some((node) => visualDepth(node) >= 2))

  const ancestors = createMemo(() => {
    const map = byID()
    const path = new Set<string>()
    const currentNode = map.get(props.sessionID)
    let id =
      sessionParentID(server.ctx.data.session.get(props.sessionID)) ??
      (currentNode ? visualParent(currentNode) : undefined)
    for (let depth = 0; id && depth < 64 && !path.has(id); depth++) {
      path.add(id)
      const parent = map.get(id)
      id = parent ? visualParent(parent) : undefined
    }
    return path
  })

  // Auto-expand any branch that has running, failed, or retrying descendants.
  const activeBranches = createMemo(() => {
    const map = byID()
    const retryMap = retriesBySession()
    const branches = new Set<string>()
    for (const node of nodes()) {
      if (!isNodeBusy(node) && node.state !== "failed" && !retryMap.has(node.id)) continue
      let parentId = visualParent(node)
      for (let step = 0; parentId && step < 64; step++) {
        if (branches.has(parentId)) break
        branches.add(parentId)
        const parent = map.get(parentId)
        parentId = parent ? visualParent(parent) : undefined
      }
    }
    return branches
  })

  const isBranchExpanded = (branchId: string) => {
    const explicit = expandedBranches()[branchId]
    if (explicit !== undefined) return explicit
    if (allBranchesExpanded()) return true
    return ancestors().has(branchId) || branchId === props.sessionID || activeBranches().has(branchId)
  }

  const toggleBranch = (branchId: string) => {
    const current = isBranchExpanded(branchId)
    setExpandedBranches((prev) => ({ ...prev, [branchId]: !current }))
  }

  const toggleAllBranches = () => {
    const next = !allBranchesExpanded()
    setAllBranchesExpanded(next)
    setExpandedBranches({})
  }

  const isVisibleInTree = (node: SubagentNode) => {
    if (visualDepth(node) <= 1) return true
    const map = byID()
    let parentId = visualParent(node)
    for (let step = 0; parentId && step < 64; step++) {
      const parent = map.get(parentId)
      if (!parent || visualDepth(parent) === 0) break
      if (!isBranchExpanded(parent.id)) return false
      parentId = visualParent(parent)
    }
    return true
  }

  const relation = (node: SubagentNode): TreeRelation => {
    if (node.id === props.sessionID) return "current"
    const current = byID().get(props.sessionID)
    const selfParent =
      sessionParentID(server.ctx.data.session.get(props.sessionID)) ??
      (current ? visualParent(current) : undefined)
    if (ancestors().has(node.id)) return selfParent === node.id ? "parent" : "ancestor"
    if (visualParent(node) === props.sessionID) return "child"
    if (selfParent && visualParent(node) === selfParent) return "sibling"
    return "descendant"
  }

  const elapsed = (node: SubagentNode) => {
    const info = server.ctx.data.session.get(node.id)
    if (!info) return undefined
    const end = isNodeBusy(node) ? now() : (info.time.idle ?? info.time.updated)
    return Math.max(0, end - info.time.created)
  }

  const title = (node: SubagentNode) => {
    const info = server.ctx.data.session.get(node.id)
    const raw = info?.title?.trim()
    if (raw && raw !== node.id) return raw
    const shortId = node.id.startsWith("ses_") ? node.id.slice(4, 12) : node.id.slice(0, 8)
    return node.agent ? `${node.agent} · ${shortId}` : node.id
  }

  const elapsedLabel = (ms: number) => formatElapsed(ms, (key, params) => language.t(key, params) ?? key)
  const busyCount = createMemo(() => subagentCountIn(nodes(), ["busy"], rootID()))
  const failedCount = createMemo(() => subagentCountIn(nodes(), ["failed"], rootID()))
  const interruptedCount = createMemo(() => subagentCountIn(nodes(), ["interrupted"], rootID()))
  const completedCount = createMemo(() => subagentCountIn(nodes(), ["completed", "idle"], rootID()))

  const filteredNodes = createMemo(() => {
    const mode = filter()
    const query = search().trim().toLowerCase()
    const filtering = mode !== "all" || query.length > 0
    return nodes().filter((node) => {
      if (!filtering && !isVisibleInTree(node)) return false
      if (mode === "busy" && !isNodeBusy(node)) return false
      if (mode === "failed" && node.state !== "failed") return false
      if (mode === "interrupted" && node.state !== "interrupted") return false
      if (mode === "completed" && node.state !== "completed" && node.state !== "idle") return false
      if (!query) return true
      const t = title(node).toLowerCase()
      const a = (node.agent ?? "").toLowerCase()
      const m = (node.model ?? "").toLowerCase()
      return t.includes(query) || a.includes(query) || m.includes(query) || node.id.toLowerCase().includes(query)
    })
  })

  const filteredIds = createMemo<string[]>(() => filteredNodes().map((node) => node.id), [], {
    equals: (a, b) => a.length === b.length && a.every((v, i) => v === b[i]),
  })

  const availableModels = createMemo<PickerOption[]>(() => {
    const target = switchingNode()
    if (!target) return []
    const reg = registry.query.data?.available ? registry.query.data.registry : undefined
    const regByRef = new Map((reg?.models ?? []).map((m) => [normalizeModelRef(modelReference(m)), m]))
    const favs = reg ? favoriteRefs(reg.models) : new Set<string>()
    const chain = reg ? effectiveAgentChain(reg.chains, target.agent, reg.chain) : []
    const seen = new Set<string>()
    const items: (PickerOption & { chainIndex: number })[] = []

    for (const provider of providers.connected()) {
      for (const model of Object.values(provider.models)) {
        const ref = modelReference({ providerID: provider.id, id: model.id })
        const norm = normalizeModelRef(ref)
        if (seen.has(norm)) continue
        const regModel = regByRef.get(norm)
        if (
          !pickerVisible({
            modelRef: ref,
            registryModel: regModel,
            providerConnected: true,
          })
        ) {
          continue
        }
        seen.add(norm)
        items.push({
          providerID: provider.id,
          providerName: provider.name || provider.id,
          id: model.id,
          name: model.name.replace("(latest)", "").trim() || model.id,
          ref,
          favorite: favs.has(norm),
          chainIndex: chainIndexOf(chain, ref),
        })
      }
    }

    // Fallback to visible registry entries when provider catalog hasn't hydrated yet.
    if (items.length === 0 && reg) {
      for (const model of reg.models) {
        if (!model.visible) continue
        const ref = modelReference(model)
        const norm = normalizeModelRef(ref)
        if (seen.has(norm)) continue
        seen.add(norm)
        items.push({
          providerID: model.providerID,
          providerName: model.providerID,
          id: model.id,
          name: model.name,
          ref,
          favorite: model.favorite,
          chainIndex: chainIndexOf(chain, ref),
        })
      }
    }

    items.sort(comparePickerModels)
    return items
  })

  const filteredModels = createMemo(() => {
    const query = modelSearch().trim().toLowerCase()
    if (!query) return availableModels()
    return availableModels().filter(
      (item) =>
        item.name.toLowerCase().includes(query) ||
        item.id.toLowerCase().includes(query) ||
        item.providerName.toLowerCase().includes(query) ||
        item.ref.toLowerCase().includes(query),
    )
  })

  const stopSession = async (node: SubagentNode) => {
    if (stoppingIDs()[node.id]) return
    setStoppingIDs((prev) => ({ ...prev, [node.id]: true }))
    try {
      await sdk.api.session.interrupt({ sessionID: node.id })
      showToast({
        variant: "success",
        icon: "circle-check",
        title: language.t("session.agentPanels.tree.stopped"),
        description: title(node),
      })
      void props.tree.refetch()
    } catch (cause) {
      showToast({
        variant: "error",
        title: language.t("common.requestFailed"),
        description: errorMessage(cause, language.t("common.requestFailed")),
      })
    } finally {
      setStoppingIDs((prev) => {
        const next = { ...prev }
        delete next[node.id]
        return next
      })
    }
  }

  const applyModel = async (target: SubagentNode, option: PickerOption) => {
    if (savingModel()) return
    setSavingModel(option.ref)
    try {
      await sdk.api.session.switchModel({
        sessionID: target.id,
        model: { providerID: option.providerID, id: option.id },
      })
      showToast({
        variant: "success",
        icon: "circle-check",
        title: language.t("session.agentPanels.tree.modelSwitched", { model: shortModelName(option.ref) }),
        description: title(target),
      })
      closeModelPicker()
      void props.tree.refetch()
    } catch (cause) {
      showToast({
        variant: "error",
        title: language.t("common.requestFailed"),
        description: errorMessage(cause, language.t("common.requestFailed")),
      })
    } finally {
      setSavingModel(undefined)
    }
  }

  let treeScrollRef: HTMLDivElement | undefined
  const stopTreeScrollIfOverflowing = (event: Event) => {
    if (treeScrollRef && treeScrollRef.scrollHeight > treeScrollRef.clientHeight) {
      event.stopPropagation()
    }
  }

  const unavailable = createMemo(() => (props.tree.data?.available ? undefined : notice()))

  return (
    <div
      data-component="session-agent-tree"
      class="flex flex-col bg-v2-background-bg-base"
      onWheel={stopTreeScrollIfOverflowing}
      onTouchMove={stopTreeScrollIfOverflowing}
      onKeyDown={(event) => {
        if (event.key === "Escape" && switchingNode()) {
          event.preventDefault()
          event.stopPropagation()
          closeModelPicker()
        }
      }}
    >
      <Show when={unavailable()}>
        {(reason) => (
          <div
            data-component="session-agent-tree-error"
            data-detail={reason().detail}
            role="status"
            class="flex items-center gap-2 border-b border-v2-border-border-base bg-v2-background-bg-layer-01 px-3 py-2 text-[11px] leading-4 text-v2-text-text-muted"
          >
            <Icon name="circle-exclamation" size="small" class="shrink-0 text-v2-state-fg-warning" />
            <span class="min-w-0 flex-1 truncate">{language.t("session.agentPanels.tree.unavailable")}</span>
          </div>
        )}
      </Show>

      <Show
        when={switchingNode()}
        fallback={
          <>
            <Show when={nodes().length > 3 || hasGrandchildren()}>
              <div class="flex flex-wrap items-center justify-between gap-2 border-b border-v2-border-border-muted bg-v2-background-bg-layer-01 px-3 py-1.5">
                <div class="flex flex-wrap items-center gap-1">
                  <button
                    type="button"
                    class="rounded-full px-2 py-0.5 text-[11px] leading-4 tabular-nums transition-colors"
                    classList={{
                      "bg-v2-overlay-simple-overlay-pressed font-medium text-v2-text-text-base": filter() === "all",
                      "text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover": filter() !== "all",
                    }}
                    onClick={() => setFilter("all")}
                  >
                    {language.t("session.agentPanels.tree.filterAll")} ({count()})
                  </button>
                  <Show when={busyCount() > 0 || filter() === "busy"}>
                    <button
                      type="button"
                      class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] leading-4 tabular-nums transition-colors"
                      classList={{
                        "bg-v2-overlay-simple-overlay-pressed font-medium text-v2-state-fg-success": filter() === "busy",
                        "text-v2-state-fg-success/80 hover:bg-v2-overlay-simple-overlay-hover": filter() !== "busy",
                      }}
                      onClick={() => setFilter(filter() === "busy" ? "all" : "busy")}
                    >
                      <span class="size-1.5 rounded-full bg-current animate-pulse" />
                      {language.t("session.agentPanels.state.busy")} ({busyCount()})
                    </button>
                  </Show>
                  <Show when={failedCount() > 0 || filter() === "failed"}>
                    <button
                      type="button"
                      class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] leading-4 tabular-nums transition-colors"
                      classList={{
                        "bg-v2-overlay-simple-overlay-pressed font-medium text-v2-state-fg-danger": filter() === "failed",
                        "text-v2-state-fg-danger/80 hover:bg-v2-overlay-simple-overlay-hover": filter() !== "failed",
                      }}
                      onClick={() => setFilter(filter() === "failed" ? "all" : "failed")}
                    >
                      {language.t("session.agentPanels.state.failed")} ({failedCount()})
                    </button>
                  </Show>
                  <Show when={interruptedCount() > 0 || filter() === "interrupted"}>
                    <button
                      type="button"
                      class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] leading-4 tabular-nums transition-colors"
                      classList={{
                        "bg-v2-overlay-simple-overlay-pressed font-medium text-v2-state-fg-warning":
                          filter() === "interrupted",
                        "text-v2-state-fg-warning/80 hover:bg-v2-overlay-simple-overlay-hover":
                          filter() !== "interrupted",
                      }}
                      onClick={() => setFilter(filter() === "interrupted" ? "all" : "interrupted")}
                    >
                      {language.t("session.agentPanels.state.interrupted")} ({interruptedCount()})
                    </button>
                  </Show>
                  <Show when={completedCount() > 0 || filter() === "completed"}>
                    <button
                      type="button"
                      class="rounded-full px-2 py-0.5 text-[11px] leading-4 tabular-nums transition-colors"
                      classList={{
                        "bg-v2-overlay-simple-overlay-pressed font-medium text-v2-text-text-base":
                          filter() === "completed",
                        "text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover": filter() !== "completed",
                      }}
                      onClick={() => setFilter(filter() === "completed" ? "all" : "completed")}
                    >
                      {language.t("session.agentPanels.state.completed")} ({completedCount()})
                    </button>
                  </Show>
                  <Show when={hasGrandchildren() && filter() === "all" && !search().trim()}>
                    <button
                      type="button"
                      class="rounded-full border border-v2-border-border-base px-2 py-0.5 text-[11px] leading-4 text-v2-text-text-muted transition-colors hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base"
                      onClick={toggleAllBranches}
                    >
                      {language.t(
                        allBranchesExpanded()
                          ? "session.agentPanels.tree.collapseBranches"
                          : "session.agentPanels.tree.expandBranches",
                      )}
                    </button>
                  </Show>
                </div>

                <Show when={nodes().length > 5}>
                  <div class="relative flex min-w-[150px] max-w-[230px] flex-1 items-center">
                    <input
                      type="search"
                      value={search()}
                      placeholder={language.t("session.agentPanels.tree.search")}
                      onInput={(event) => setSearch(event.currentTarget.value)}
                      class="h-6 w-full rounded-md border border-v2-border-border-base bg-v2-background-bg-base px-2 text-[11px] leading-4 text-v2-text-text-base placeholder:text-v2-text-text-faint focus:border-v2-border-border-focus focus:outline-none"
                    />
                  </div>
                </Show>
              </div>
            </Show>

            <div
              ref={treeScrollRef}
              role="tree"
              data-scrollable={props.inline ? undefined : ""}
              data-testid="session-agent-tree-nodes"
              class="py-1"
              classList={{ "max-h-[min(320px,50vh)] overflow-y-auto": !props.inline }}
            >
              <Show
                when={filteredIds().length > 0}
                fallback={
                  <div class="px-4 py-4 text-center text-[11px] leading-4 text-v2-text-text-faint">
                    {language.t("session.agentPanels.tree.emptyFilter")}
                  </div>
                }
              >
                <For each={filteredIds()}>
                  {(nodeId) => {
                    const node = () => byID().get(nodeId)
                    return (
                      <Show when={node()}>
                        {(item) => {
                          const rel = () => relation(item())
                          const rowDepth = () => visualDepth(item())
                          const childCount = () => childCountByParent().get(item().id) ?? 0
                          const ms = () => elapsed(item())
                          const retry = () => retriesBySession().get(item().id)
                          const retryRemainingMs = () => {
                            const entry = retry()
                            return entry && entry.at > 0 ? Math.max(0, entry.at - now()) : 0
                          }
                          return (
                            <SubagentTreeRow
                              item={item()}
                              relation={rel()}
                              rowDepth={rowDepth()}
                              isExpandableBranch={rowDepth() >= 1 && childCount() > 0}
                              branchOpen={isBranchExpanded(item().id)}
                              childCount={childCount()}
                              title={title(item())}
                              elapsedText={ms() !== undefined ? elapsedLabel(ms()!) : undefined}
                              retry={retry()}
                              retryRemainingMs={retryRemainingMs()}
                              stopping={Boolean(stoppingIDs()[item().id])}
                              onToggleBranch={() => toggleBranch(item().id)}
                              onOpen={() => {
                                props.onSelectSession?.()
                                open(props.sessionID, item().id)
                              }}
                              onStop={() => void stopSession(item())}
                              onSwitchModel={() => openModelPicker(item())}
                            />
                          )
                        }}
                      </Show>
                    )
                  }}
                </For>
              </Show>
            </div>
          </>
        }
      >
        {(target) => {
          const currentRef = () => (target().model ? normalizeModelRef(target().model!) : "")
          return (
            <div data-slot="subagent-model-picker" class="flex flex-col">
              <div class="flex items-center gap-2 border-b border-v2-border-border-muted bg-v2-background-bg-layer-01 px-3 py-2">
                <button
                  type="button"
                  aria-label={language.t("common.cancel")}
                  class="inline-flex size-6 shrink-0 items-center justify-center rounded-md text-v2-icon-icon-muted transition-colors hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base"
                  onClick={closeModelPicker}
                >
                  <Icon name="outline-arrow-left" size="small" />
                </button>
                <span class="min-w-0 flex-1 truncate text-12-medium text-v2-text-text-base" dir="auto">
                  {language.t("session.agentPanels.tree.switchModelTitle", { title: title(target()) })}
                </span>
                <button
                  type="button"
                  aria-label={language.t("common.close")}
                  class="inline-flex size-6 shrink-0 items-center justify-center rounded-md text-v2-icon-icon-muted transition-colors hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base"
                  onClick={closeModelPicker}
                >
                  <Icon name="outline-xmark" size="small" />
                </button>
              </div>
              <div class="border-b border-v2-border-border-muted px-3 py-1.5">
                <input
                  ref={modelSearchInput}
                  type="search"
                  value={modelSearch()}
                  placeholder={language.t("session.agentPanels.tree.searchModels")}
                  onInput={(event) => setModelSearch(event.currentTarget.value)}
                  class="h-7 w-full rounded-md border border-v2-border-border-base bg-v2-background-bg-base px-2.5 text-12-regular text-v2-text-text-base placeholder:text-v2-text-text-faint focus:border-v2-border-border-focus focus:outline-none"
                />
              </div>
              <div
                data-scrollable={props.inline ? undefined : ""}
                class="py-1"
                classList={{ "max-h-[min(260px,45vh)] overflow-y-auto": !props.inline }}
              >
                <Show
                  when={filteredModels().length > 0}
                  fallback={
                    <div class="px-4 py-4 text-center text-[11px] leading-4 text-v2-text-text-faint">
                      {language.t("session.agentPanels.tree.noModels")}
                    </div>
                  }
                >
                  <For each={filteredModels()}>
                    {(option) => {
                      const active = () => currentRef() === normalizeModelRef(option.ref)
                      const busy = () => savingModel() === option.ref
                      return (
                        <button
                          type="button"
                          disabled={Boolean(savingModel())}
                          class="flex min-h-8 w-full items-center gap-2 px-3 py-1 text-left text-12-regular transition-colors hover:bg-v2-overlay-simple-overlay-hover focus-visible:bg-v2-overlay-simple-overlay-hover focus-visible:outline-none disabled:opacity-50"
                          classList={{
                            "bg-v2-overlay-simple-overlay-pressed/50 font-medium text-v2-text-text-base": active(),
                            "text-v2-text-text-muted": !active(),
                          }}
                          onClick={() => void applyModel(target(), option)}
                        >
                          <span class="min-w-0 flex-1 truncate">{option.name}</span>
                          <span class="shrink-0 rounded bg-v2-background-bg-layer-02 px-1.5 py-px font-mono text-[10px] leading-4 text-v2-text-text-faint">
                            {option.providerName}
                          </span>
                          <Show when={active() || busy()}>
                            <Icon
                              name={busy() ? "outline-rotate-clockwise" : "check"}
                              size="small"
                              class={`shrink-0 text-v2-text-text-accent ${busy() ? "animate-spin" : ""}`}
                            />
                          </Show>
                        </button>
                      )
                    }}
                  </For>
                </Show>
              </div>
            </div>
          )
        }}
      </Show>
    </div>
  )
}

/**
 * Standalone wrapper retained for callers mounting the subagent tree directly.
 * Defaults to closed on initial load via `readSubagentTreeCollapsed()`.
 */
export function SubagentTreePanel(props: { sessionID: string; inline?: boolean }) {
  const language = useLanguage()
  const tree = useSubagentTreeQuery(() => props.sessionID)
  const [collapsed, setCollapsed] = createSignal(props.inline ? false : readSubagentTreeCollapsed())
  const nodes = createMemo(() => (tree.data?.available ? tree.data.value.nodes : []))
  const rootID = createMemo(() => (tree.data?.available ? tree.data.value.root : undefined))
  const count = createMemo(() => subagentCount(nodes(), rootID()))

  const toggle = () => {
    setCollapsed((prev) => {
      const next = !prev
      writeSubagentTreeCollapsed(next)
      return next
    })
  }

  return (
    <Show when={props.inline || nodes().length > 1}>
      <Show
        when={props.inline}
        fallback={
          <div class="relative border-b border-v2-border-border-base bg-v2-background-bg-base">
            <button
              type="button"
              class="flex w-full items-center gap-2 px-4 py-1.5 text-left text-[11px] leading-4 text-v2-text-text-muted transition-colors hover:bg-v2-overlay-simple-overlay-hover md:px-6"
              aria-expanded={!collapsed()}
              aria-label={language.t(collapsed() ? "session.agentPanels.tree.expand" : "session.agentPanels.tree.collapse")}
              onClick={toggle}
            >
              <Icon name="branch-out" size="small" class="shrink-0 text-v2-icon-icon-faint" />
              <span class="font-medium text-v2-text-text-base">{language.t("session.agentPanels.tree.title")}</span>
              <span class="rounded-full bg-v2-background-bg-layer-02 px-2 py-px text-[11px] leading-4 tabular-nums">
                {language.t("session.agentPanels.tree.count", { count: String(count()) })}
              </span>
              <span class="flex-1" />
              <Icon name={collapsed() ? "outline-chevron-right" : "chevron-down"} size="small" class="shrink-0" />
            </button>
            <Show when={!collapsed()}>
              <div class="absolute inset-x-0 top-full z-40 border-b border-v2-border-border-base shadow-[var(--v2-elevation-floating)]">
                <SubagentTreeContent
                  sessionID={props.sessionID}
                  tree={tree}
                  onSelectSession={() => setCollapsed(true)}
                />
              </div>
            </Show>
          </div>
        }
      >
        <SubagentTreeContent sessionID={props.sessionID} tree={tree} inline />
      </Show>
    </Show>
  )
}
