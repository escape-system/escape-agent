import { Icon } from "@escape/ui/icon"
import { ProviderIcon, resolveProviderIconId } from "@escape/ui/provider-icon"
import { createMemo, Show, type ComponentProps } from "solid-js"
import "./agent-avatar.css"

export { resolveProviderIconId }

type RoleIconName = ComponentProps<typeof Icon>["name"]

export type AgentAvatarStatus =
  | "running"
  | "busy"
  | "succeeded"
  | "completed"
  | "failed"
  | "error"
  | "interrupted"
  | "suspended"
  | "archived"
  | "idle"

export function resolveAgentRoleIcon(agent?: string): RoleIconName {
  switch ((agent ?? "").trim().toLowerCase()) {
    case "explore":
      return "magnifying-glass"
    case "heavy":
      return "outline-brain"
    case "foreman":
    case "builder":
      return "outline-console"
    case "organizer":
      return "branch"
    case "ui":
      return "monitor"
    case "docs":
      return "file-document"
    case "review":
    case "reviewer":
      return "review"
    case "architect":
    case "plan":
      return "grid-plus"
    default:
      return "code-slash"
  }
}

function normalizedStatus(status?: AgentAvatarStatus): "running" | "succeeded" | "failed" | "warning" | undefined {
  if (!status || status === "idle" || status === "archived") return undefined
  if (status === "running" || status === "busy") return "running"
  if (status === "succeeded" || status === "completed") return "succeeded"
  if (status === "failed" || status === "error") return "failed"
  return "warning"
}

export function AgentAvatar(props: {
  agent?: string
  provider?: string
  model?: string
  status?: AgentAvatarStatus
  size?: "sm" | "md"
  class?: string
}) {
  const providerIcon = createMemo(() => resolveProviderIconId(props.provider, props.model))
  const roleIcon = createMemo(() => resolveAgentRoleIcon(props.agent))
  const badge = createMemo(() => normalizedStatus(props.status))
  const size = () => props.size ?? "md"

  return (
    <span
      data-component="agent-avatar"
      data-size={size()}
      class={props.class}
      aria-hidden="true"
    >
      <span data-slot="agent-avatar-surface">
        <Show
          when={providerIcon()}
          fallback={<Icon name={roleIcon()} size="small" class="shrink-0" />}
        >
          {(id) => <ProviderIcon id={id()} class="size-3.5 shrink-0" />}
        </Show>
      </span>
      <Show when={badge()}>
        {(state) => <span data-slot="agent-avatar-badge" data-state={state()} />}
      </Show>
    </span>
  )
}
