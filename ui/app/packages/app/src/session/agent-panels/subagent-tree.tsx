import { Icon } from "@escape/ui/icon"
import { useSecondNow } from "@escape/session-ui/relative-time"
import { For, Show, createMemo, createSignal } from "solid-js"
import { useExtText } from "@/runtime/i18n/extensions"
import { useLanguage } from "@/runtime/i18n/language"
import { useServer } from "@/runtime/server/current"
import { formatElapsed } from "@/session/composer/activity-chips"
import { useSessionFlags } from "@/session/composer/session-flags-api"
import { useOpenSessionRoute } from "@/session/session-identity-header"
import { sessionParentID } from "@/shell/routes/session"
import { useSubagentTreeQuery } from "./agent-queries"
import type { SubagentNode } from "./agent-wire"
import { SubagentTreeRow, type TreeRelation } from "./subagent-tree-row"
import {
  readSubagentTreeCollapsed,
  subagentCount,
  subagentCountIn,
  subagentTreeNotice,
  writeSubagentTreeCollapsed,
} from "./subagent-tree-state"

type FilterMode = "all" | "busy" | "failed" | "interrupted" | "completed"

export function SubagentTreePanel(props: { sessionID: string; inline?: boolean }) {
  const language = useLanguage()
  const ext = useExtText()
  const server = useServer()
  const open = useOpenSessionRoute()
  const tree = useSubagentTreeQuery(() => props.sessionID)
  const sessionFlags = useSessionFlags(() => props.sessionID)

  const [collapsed, setCollapsed] = createSignal(readSubagentTreeCollapsed())
  const [filter, setFilter] = createSignal<FilterMode>("all")
  const [search, setSearch] = createSignal("")
  const [expandedBranches, setExpandedBranches] = createSignal<Record<string, boolean>>({})
  const [allBranchesExpanded, setAllBranchesExpanded] = createSignal(false)

  const toggleCollapsed = () => {
    setCollapsed((val) => {
      const next = !val
      writeSubagentTreeCollapsed(next)
      return next
    })
  }

  const nodes = createMemo(() => (tree.data?.available ? tree.data.value.nodes : []))
  const now = useSecondNow(() => !collapsed() && nodes().some((node) => node.state === "busy"))
  const rootID = createMemo(() => (tree.data?.available ? tree.data.value.root : undefined))
  const byID = createMemo(() => new Map(nodes().map((node) => [node.id, node])))
  const count = createMemo(() => subagentCount(nodes(), rootID()))
  const notice = createMemo(() => subagentTreeNotice({ isError: tree.isError, error: tree.error, data: tree.data }))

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

  const hasGrandchildren = createMemo(() => nodes().some((n) => visualDepth(n) >= 2))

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

  const isBranchExpanded = (branchId: string) => {
    const explicit = expandedBranches()[branchId]
    if (explicit !== undefined) return explicit
    if (allBranchesExpanded()) return true
    return ancestors().has(branchId) || branchId === props.sessionID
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
    const end = node.state === "busy" ? now() : (info.time.idle ?? info.time.updated)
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
    const q = search().trim().toLowerCase()
    const filtering = mode !== "all" || q.length > 0
    return nodes().filter((node) => {
      if (!filtering && !isVisibleInTree(node)) return false
      if (mode === "busy" && node.state !== "busy") return false
      if (mode === "failed" && node.state !== "failed") return false
      if (mode === "interrupted" && node.state !== "interrupted") return false
      if (mode === "completed" && node.state !== "completed" && node.state !== "idle") return false
      if (!q) return true
      const t = title(node).toLowerCase()
      const a = (node.agent ?? "").toLowerCase()
      const m = (node.model ?? "").toLowerCase()
      return t.includes(q) || a.includes(q) || m.includes(q) || node.id.toLowerCase().includes(q)
    })
  })

  const filteredIds = createMemo<string[]>(
    () => filteredNodes().map((n) => n.id),
    [],
    { equals: (a, b) => a.length === b.length && a.every((v, i) => v === b[i]) },
  )

  let treeScrollRef: HTMLDivElement | undefined
  const stopTreeScrollIfOverflowing = (e: Event) => {
    if (treeScrollRef && treeScrollRef.scrollHeight > treeScrollRef.clientHeight) {
      e.stopPropagation()
    }
  }

  const unavailable = createMemo(() => (tree.data?.available ? undefined : notice()))
  const activeComplexLevel = () =>
    sessionFlags.flags().complex.enabled ? sessionFlags.flags().complex.level || 2 : 0

  return (
    <>
      <Show when={unavailable()}>
        {(reason) => (
          <div
            data-component="session-agent-tree-error"
            data-detail={reason().detail}
            role="status"
            class="flex items-center gap-2 border-b border-v2-border-border-base bg-v2-background-bg-base px-4 py-1.5 text-11-regular text-v2-text-text-faint md:px-6"
          >
            <Icon name="circle-exclamation" size="small" class="shrink-0 text-v2-state-fg-warning" />
            <span class="min-w-0 flex-1 truncate">{language.t("session.agentPanels.tree.unavailable")}</span>
          </div>
        )}
      </Show>
      <Show when={nodes().length > 1}>
        <div
          data-component="session-agent-tree"
          class="relative border-b border-v2-border-border-base bg-v2-background-bg-base"
        >
          <button
            type="button"
            class="flex w-full flex-wrap items-center gap-2 px-4 py-1.5 text-left text-11-regular text-v2-text-text-muted transition-colors hover:bg-v2-overlay-simple-overlay-hover md:px-6"
            aria-expanded={!collapsed()}
            aria-label={language.t(collapsed() ? "session.agentPanels.tree.expand" : "session.agentPanels.tree.collapse")}
            onClick={toggleCollapsed}
          >
            <Icon name="branch-out" size="small" class="shrink-0 text-v2-icon-icon-faint" />
            <span class="shrink-0 font-medium text-v2-text-text-base">{language.t("session.agentPanels.tree.title")}</span>
            <span class="shrink-0 rounded-full bg-v2-surface-surface-muted px-2 py-0.5 text-[11px] tabular-nums text-v2-text-text-muted">
              {language.t("session.agentPanels.tree.count", { count: String(count()) })}
            </span>
            <Show when={activeComplexLevel() > 0}>
              <span class="shrink-0 rounded-full bg-v2-overlay-simple-overlay-active px-2 py-0.5 text-[11px] font-medium text-v2-text-text-base">
                {ext("flags.tree.complexBadge", { level: activeComplexLevel() })}
              </span>
            </Show>
            <Show when={sessionFlags.effective().rootTools !== "full"}>
              <span class="shrink-0 rounded-full bg-v2-surface-surface-muted px-2 py-0.5 text-[11px] font-medium text-v2-text-text-muted">
                {ext(`flags.rootTools.${sessionFlags.effective().rootTools}Short`)}
              </span>
            </Show>
            <Show when={sessionFlags.effective().foremanEnabled}>
              <span class="shrink-0 rounded-full bg-v2-state-bg-info/20 px-2 py-0.5 text-[11px] font-medium text-v2-state-fg-info">
                {ext("flags.foreman.short")}
              </span>
            </Show>
            <Show when={sessionFlags.effective().heavyPrimaryEffective}>
              <span class="shrink-0 rounded-full bg-v2-state-bg-warning/20 px-2 py-0.5 text-[11px] font-medium text-v2-state-fg-warning">
                {ext("flags.heavy.main")}
              </span>
            </Show>
            <Show when={busyCount() > 0}>
              <span class="inline-flex shrink-0 items-center gap-1.5 rounded-full bg-v2-surface-surface-muted px-2 py-0.5 text-[11px] font-medium tabular-nums text-v2-state-fg-success">
                <span class="size-1.5 rounded-full bg-current animate-pulse" />
                {busyCount()} {language.t("session.agentPanels.state.busy")}
              </span>
            </Show>
            <Show when={failedCount() > 0}>
              <span class="inline-flex shrink-0 items-center gap-1 rounded-full bg-v2-surface-surface-muted px-2 py-0.5 text-[11px] font-medium tabular-nums text-v2-state-fg-danger">
                <span class="size-1.5 rounded-full bg-current" />
                {failedCount()} {language.t("session.agentPanels.state.failed")}
              </span>
            </Show>
            <Show when={interruptedCount() > 0}>
              <span class="inline-flex shrink-0 items-center gap-1 rounded-full bg-v2-surface-surface-muted px-2 py-0.5 text-[11px] font-medium tabular-nums text-v2-state-fg-warning">
                <span class="size-1.5 rounded-full bg-current" />
                {interruptedCount()} {language.t("session.agentPanels.state.interrupted")}
              </span>
            </Show>
            <Show when={busyCount() === 0 && completedCount() > 0}>
              <span class="hidden shrink-0 tabular-nums text-11-regular text-v2-text-text-faint sm:inline">
                · {completedCount()} {language.t("session.agentPanels.state.completed")}
              </span>
            </Show>
            <span class="flex-1" />
            <Icon name={collapsed() ? "outline-chevron-right" : "chevron-down"} size="small" class="shrink-0" />
          </button>

          <Show when={!collapsed()}>
            <div
              class="flex flex-col border-b border-v2-border-border-base bg-v2-background-bg-base"
              classList={{
                "absolute inset-x-0 top-full z-40 shadow-[0_12px_32px_rgba(0,0,0,0.35)]": !props.inline,
              }}
              onWheel={stopTreeScrollIfOverflowing}
              onTouchMove={stopTreeScrollIfOverflowing}
              onKeyDown={(event) => {
                if (event.key === "Escape" && !props.inline) {
                  event.stopPropagation()
                  toggleCollapsed()
                }
              }}
            >
              <Show when={nodes().length > 5}>
                <div class="flex flex-wrap items-center justify-between gap-2 border-b border-v2-border-border-base/60 bg-v2-background-bg-layer-01 px-4 py-1.5 md:px-6">
                  <div class="flex flex-wrap items-center gap-1">
                    <button
                      type="button"
                      class="rounded-full px-2.5 py-0.5 text-11-regular tabular-nums transition-colors"
                      classList={{
                        "bg-v2-overlay-simple-overlay-active font-medium text-v2-text-text-base": filter() === "all",
                        "text-v2-text-text-muted hover:bg-v2-overlay-simple-overlay-hover": filter() !== "all",
                      }}
                      onClick={() => setFilter("all")}
                    >
                      {language.t("session.agentPanels.tree.filterAll")} ({count()})
                    </button>
                    <Show when={busyCount() > 0 || filter() === "busy"}>
                      <button
                        type="button"
                        class="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-11-regular tabular-nums transition-colors"
                        classList={{
                          "bg-v2-overlay-simple-overlay-active font-medium text-v2-state-fg-success":
                            filter() === "busy",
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
                        class="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-11-regular tabular-nums transition-colors"
                        classList={{
                          "bg-v2-overlay-simple-overlay-active font-medium text-v2-state-fg-danger":
                            filter() === "failed",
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
                        class="inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-11-regular tabular-nums transition-colors"
                        classList={{
                          "bg-v2-overlay-simple-overlay-active font-medium text-v2-state-fg-warning":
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
                        class="rounded-full px-2.5 py-0.5 text-11-regular tabular-nums transition-colors"
                        classList={{
                          "bg-v2-overlay-simple-overlay-active font-medium text-v2-text-text-base":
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
                        class="rounded-full border border-v2-border-border-base px-2.5 py-0.5 text-11-regular text-v2-text-text-muted transition-colors hover:bg-v2-overlay-simple-overlay-hover hover:text-v2-text-text-base"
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
                  <div class="relative flex min-w-[180px] max-w-[260px] flex-1 items-center">
                    <input
                      type="search"
                      value={search()}
                      placeholder={language.t("session.agentPanels.tree.search")}
                      onInput={(e) => setSearch(e.currentTarget.value)}
                      class="h-6 w-full rounded-md border border-v2-border-border-base bg-v2-background-bg-base px-2.5 text-11-regular text-v2-text-text-base placeholder:text-v2-text-text-faint focus:border-v2-border-border-focus focus:outline-none"
                    />
                  </div>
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
                              onToggleBranch={() => toggleBranch(item().id)}
                              onOpen={() => {
                                setCollapsed(true)
                                open(props.sessionID, item().id)
                              }}
                            />
                          )
                        }}
                      </Show>
                    )
                  }}
                </For>
              </div>
            </div>
          </Show>
        </div>
      </Show>
    </>
  )
}
