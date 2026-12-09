import { Icon } from "@opencode/ui/icon"
import { Show } from "solid-js"
import { useExtText } from "@/runtime/i18n/extensions"
import { useLanguage } from "@/runtime/i18n/language"
import type { SubagentNode } from "./agent-wire"

export type TreeRelation = "current" | "parent" | "ancestor" | "sibling" | "child" | "descendant"

function shortModelName(model: string): string {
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
  onToggleBranch: () => void
  onOpen: () => void
}) {
  const language = useLanguage()
  const ext = useExtText()
  const current = () => props.relation === "current"
  const isHeavy = () => props.item.agent === "heavy"

  return (
    <div
      role="treeitem"
      aria-current={current() ? "true" : undefined}
      aria-selected={current() ? "true" : undefined}
      aria-expanded={props.isExpandableBranch ? props.branchOpen : undefined}
      data-session-id={props.item.id}
      data-relation={props.relation}
      class="flex h-7 w-full items-center gap-1.5 pe-4 text-left text-12-regular transition-colors hover:bg-v2-overlay-simple-overlay-hover"
      classList={{
        "font-[530] text-v2-text-text-base bg-v2-overlay-simple-overlay-active/50": current(),
        "text-v2-text-text-muted": !current(),
      }}
      style={{ "padding-inline-start": `${16 + Math.min(props.rowDepth, 6) * 18}px` }}
    >
      <Show when={props.rowDepth > 0}>
        <span
          class="shrink-0 select-none font-mono text-[11px] text-v2-text-text-faint/60"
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
          class="inline-flex h-5 shrink-0 items-center gap-0.5 rounded bg-v2-surface-surface-muted px-1.5 font-mono text-[10px] tabular-nums text-v2-text-text-muted transition-colors hover:bg-v2-overlay-simple-overlay-active hover:text-v2-text-text-base"
          onClick={(e) => {
            e.stopPropagation()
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
        class="flex h-full min-w-0 flex-1 items-center gap-2 text-left disabled:opacity-100"
        onClick={() => {
          if (!current()) props.onOpen()
        }}
      >
        <span
          class="size-1.5 shrink-0 rounded-full"
          classList={{
            "bg-v2-state-fg-success animate-pulse": props.item.state === "busy",
            "bg-v2-state-fg-danger": props.item.state === "failed" || props.item.state === "interrupted",
            "bg-v2-state-fg-warning": props.item.state === "suspended",
            "bg-v2-text-text-faint/40":
              props.item.state !== "busy" &&
              props.item.state !== "failed" &&
              props.item.state !== "interrupted" &&
              props.item.state !== "suspended",
          }}
        />
        <span
          class="w-16 shrink-0 truncate text-11-regular capitalize"
          classList={{
            "font-semibold text-v2-text-text-base": current(),
            "text-v2-text-text-faint": !current(),
          }}
        >
          {language.t(`session.agentPanels.relation.${props.relation}`)}
        </span>
        <Show when={props.rowDepth > 0}>
          <span class="shrink-0 rounded bg-v2-surface-surface-muted px-1 font-mono text-[10px] tabular-nums text-v2-text-text-faint">
            {language.t("session.agentPanels.tree.depth", { depth: String(props.item.depth) })}
          </span>
        </Show>
        <span class="min-w-0 flex-1 truncate" dir="auto">
          {props.title}
        </span>
        <Show when={props.item.agent}>
          <span
            class="hidden shrink-0 rounded px-1.5 py-0.5 text-[11px] capitalize sm:inline-block"
            classList={{
              "bg-v2-state-bg-warning/20 font-medium text-v2-state-fg-warning": isHeavy(),
              "bg-v2-surface-surface-muted text-v2-text-text-muted": !isHeavy(),
            }}
          >
            {props.item.agent}
            {isHeavy() ? ` · ${ext("flags.tree.heavyWorker")}` : ""}
          </span>
        </Show>
        <Show when={props.item.model}>
          {(model) => (
            <span
              title={model()}
              class="hidden max-w-[160px] shrink-0 truncate font-mono text-[11px] text-v2-text-text-faint md:inline-block"
            >
              {shortModelName(model())}
            </span>
          )}
        </Show>
        <span
          class="w-20 shrink-0 text-end text-11-regular"
          classList={{
            "font-medium text-v2-state-fg-success": props.item.state === "busy",
            "font-medium text-v2-state-fg-danger":
              props.item.state === "failed" || props.item.state === "interrupted",
            "text-v2-state-fg-warning": props.item.state === "suspended",
            "text-v2-text-text-faint":
              props.item.state !== "busy" &&
              props.item.state !== "failed" &&
              props.item.state !== "interrupted" &&
              props.item.state !== "suspended",
          }}
        >
          {language.t(`session.agentPanels.state.${props.item.state}`)}
        </span>
        <Show when={props.elapsedText}>
          {(text) => (
            <span class="w-16 shrink-0 text-end text-11-regular tabular-nums whitespace-nowrap text-v2-text-text-faint">
              {text()}
            </span>
          )}
        </Show>
      </button>
    </div>
  )
}
