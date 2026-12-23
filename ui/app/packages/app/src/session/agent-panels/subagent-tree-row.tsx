import { Icon } from "@escape/ui/icon"
import { Show } from "solid-js"
import { useExtText } from "@/runtime/i18n/extensions"
import { useLanguage } from "@/runtime/i18n/language"
import { AgentAvatar } from "@/session/composer/agent-avatar"
import type { SubagentNode, SubagentRetry } from "./agent-wire"
import { formatCompactDuration, isNodeBusy } from "./subagent-tree-state"

export type TreeRelation = "current" | "parent" | "ancestor" | "sibling" | "child" | "descendant"

export function shortModelName(model: string): string {
  const afterSlash = model.includes("/") ? model.split("/").slice(1).join("/") : model
  return afterSlash.replace(/^antigravity-/, "")
}

export function SubagentTreeRow(props: {
  item: SubagentNode
  relation: TreeRelation
  rowDepth: number
  isExpandableBranch: boolean
  branchOpen: boolean
  childCount: number
  title: string
  elapsedText?: string
  retry?: SubagentRetry
  retryRemainingMs?: number
  stopping?: boolean
  onToggleBranch: () => void
  onOpen: () => void
  onStop?: () => void
  onSwitchModel?: () => void
}) {
  const language = useLanguage()
  const ext = useExtText()
  const current = () => props.relation === "current"
  const busy = () => isNodeBusy(props.item)
  const isHeavy = () => props.item.agent === "heavy"
  const isCoordinator = () => props.item.role === "coordinator"
  const isPeerRoot = () => Boolean(props.item.peerID && props.item.depth === 0)

  const stateTone = () => {
    if (busy()) return "font-medium text-v2-state-fg-success"
    if (props.item.state === "failed" || props.item.state === "interrupted") return "font-medium text-v2-state-fg-danger"
    if (props.item.state === "suspended") return "text-v2-state-fg-warning"
    return "text-v2-text-text-faint"
  }

  return (
    <div
      role="treeitem"
      aria-current={current() ? "true" : undefined}
      aria-selected={current() ? "true" : undefined}
      aria-expanded={props.isExpandableBranch ? props.branchOpen : undefined}
      data-session-id={props.item.id}
      data-relation={props.relation}
      data-busy={busy() ? "true" : undefined}
      class="group flex min-h-8 w-full items-center gap-1.5 pe-3 text-left text-12-regular transition-colors hover:bg-v2-overlay-simple-overlay-hover"
      classList={{
        "font-[530] text-v2-text-text-base bg-v2-overlay-simple-overlay-pressed/60": current(),
        "text-v2-text-text-muted": !current(),
      }}
      style={{ "padding-inline-start": `${12 + Math.min(props.rowDepth, 6) * 16}px` }}
    >
      <Show when={props.rowDepth > 0}>
        <span
          class="shrink-0 select-none font-mono text-[11px] leading-4 text-v2-text-text-faint/60"
          aria-hidden="true"
        >
          └─
        </span>
      </Show>
      <Show when={props.isExpandableBranch}>
        <button
          type="button"
          aria-label={language.t(
            props.branchOpen
              ? "session.agentPanels.tree.collapseBranches"
              : "session.agentPanels.tree.expandBranches",
          )}
          class="inline-flex h-5 shrink-0 items-center gap-0.5 rounded bg-v2-background-bg-layer-02 px-1.5 font-mono text-[10px] leading-4 tabular-nums text-v2-text-text-muted transition-colors hover:bg-v2-overlay-simple-overlay-pressed hover:text-v2-text-text-base focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-v2-border-border-focus"
          onClick={(event) => {
            event.stopPropagation()
            props.onToggleBranch()
          }}
        >
          <Icon
            name={props.branchOpen ? "chevron-down" : "outline-chevron-right"}
            size="small"
            class="shrink-0"
          />
          <span>{props.branchOpen ? props.childCount : `+${props.childCount}`}</span>
        </button>
      </Show>

      <button
        type="button"
        disabled={current()}
        title={language.t("session.agentPanels.tree.open", { title: props.title })}
        class="flex min-h-8 min-w-0 flex-1 items-center gap-1.5 py-1 text-left focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-v2-border-border-focus disabled:opacity-100"
        onClick={() => {
          if (!current()) props.onOpen()
        }}
      >
        <AgentAvatar
          size="sm"
          agent={props.item.agent}
          model={props.item.model}
          status={busy() ? "busy" : props.item.state}
          class="shrink-0"
        />

        <Show when={props.rowDepth > 0}>
          <Show
            when={isPeerRoot()}
            fallback={
              <span class="shrink-0 rounded bg-v2-background-bg-layer-02 px-1 font-mono text-[10px] leading-4 tabular-nums text-v2-text-text-faint">
                {language.t("session.agentPanels.tree.depth", { depth: String(props.item.depth) })}
              </span>
            }
          >
            <span class="shrink-0 rounded bg-v2-background-bg-layer-02 px-1.5 text-[10px] font-medium leading-4 text-v2-text-text-muted">
              {language.t("session.agentPanels.tree.peer")}
            </span>
          </Show>
        </Show>

        <span class="min-w-0 flex-1 truncate" dir="auto">
          {props.title}
        </span>

        <Show when={isCoordinator()}>
          <span class="shrink-0 rounded bg-v2-state-bg-info px-1.5 py-px text-[10px] font-medium leading-4 text-v2-state-fg-info">
            {language.t("session.agentPanels.tree.coord")}
          </span>
        </Show>

        <Show when={props.item.agent}>
          <span
            class="hidden shrink-0 rounded px-1.5 py-px text-[10px] leading-4 capitalize sm:inline-block"
            classList={{
              "bg-v2-state-bg-warning font-medium text-v2-state-fg-warning": isHeavy(),
              "bg-v2-background-bg-layer-02 text-v2-text-text-muted": !isHeavy(),
            }}
          >
            {props.item.agent}
            {isHeavy() ? ` · ${ext("flags.tree.heavyWorker")}` : ""}
          </span>
        </Show>

        <Show when={props.retry}>
          {(retry) => (
            <span
              data-slot="subagent-retry-badge"
              title={retry().message || language.t("session.agentPanels.tree.retry", { attempt: String(retry().attempt) })}
              class="inline-flex shrink-0 items-center gap-1 rounded bg-v2-state-bg-warning px-1.5 py-px text-[10px] font-medium leading-4 tabular-nums text-v2-state-fg-warning"
            >
              <Icon name="clock" size="small" class="size-3 shrink-0" />
              <span>#{retry().attempt}</span>
              <Show when={(props.retryRemainingMs ?? 0) > 0}>
                <span>· {formatCompactDuration(props.retryRemainingMs ?? 0, language.locale())}</span>
              </Show>
            </span>
          )}
        </Show>

        <span class={`shrink-0 text-end text-[11px] leading-4 ${stateTone()}`}>
          {language.t(`session.agentPanels.state.${busy() ? "busy" : props.item.state}`)}
        </span>

        <Show when={props.elapsedText}>
          {(text) => (
            <span
              data-slot="subagent-elapsed"
              class="hidden w-12 shrink-0 text-end text-[11px] leading-4 tabular-nums whitespace-nowrap text-v2-text-text-faint sm:inline-block"
            >
              {text()}
            </span>
          )}
        </Show>
      </button>

      <div data-slot="subagent-row-actions" class="flex shrink-0 items-center gap-1">
        <Show when={props.onSwitchModel}>
          {(onSwitch) => (
            <button
              type="button"
              data-action="subagent-switch-model"
              aria-label={language.t("session.agentPanels.tree.switchModelTitle", { title: props.title })}
              title={
                props.item.model
                  ? `${props.item.model} — ${language.t("session.agentPanels.tree.switchModel")}`
                  : language.t("session.agentPanels.tree.switchModel")
              }
              class="inline-flex h-6 max-w-[132px] shrink-0 items-center gap-1 rounded-md px-1.5 font-mono text-[11px] leading-4 text-v2-text-text-faint transition-colors hover:bg-v2-background-bg-layer-02 hover:text-v2-text-text-base focus-visible:bg-v2-background-bg-layer-02 focus-visible:text-v2-text-text-base focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-v2-border-border-focus"
              onClick={(event) => {
                event.stopPropagation()
                onSwitch()()
              }}
            >
              <Show
                when={props.item.model}
                fallback={<Icon name="models" size="small" class="size-3.5 shrink-0 opacity-70 group-hover:opacity-100" />}
              >
                {(model) => (
                  <>
                    <span class="truncate">{shortModelName(model())}</span>
                    <Icon
                      name="chevron-down"
                      size="small"
                      class="size-3 shrink-0 opacity-0 transition-opacity group-hover:opacity-80 group-focus-within:opacity-80"
                    />
                  </>
                )}
              </Show>
            </button>
          )}
        </Show>

        <Show when={busy() && props.onStop}>
          {(onStop) => (
            <button
              type="button"
              data-action="subagent-stop"
              disabled={props.stopping}
              aria-label={language.t("session.agentPanels.tree.stop")}
              title={language.t("session.agentPanels.tree.stop")}
              class="inline-flex h-6 shrink-0 items-center gap-1 rounded-md border border-v2-state-border-danger/70 bg-v2-state-bg-danger px-1.5 text-[11px] font-medium leading-4 text-v2-state-fg-danger transition-colors hover:brightness-95 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-v2-border-border-focus disabled:opacity-50"
              onClick={(event) => {
                event.stopPropagation()
                onStop()()
              }}
            >
              <Icon name="stop" size="small" class="size-3 shrink-0" />
              <span class="hidden sm:inline">
                {language.t(props.stopping ? "session.agentPanels.tree.stopping" : "session.agentPanels.tree.stop")}
              </span>
            </button>
          )}
        </Show>
      </div>
    </div>
  )
}
