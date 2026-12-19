import { Icon } from "@escape/ui/icon"
import { ProviderIcon } from "@escape/ui/provider-icon"
import { iconNames as providerIconNames } from "@escape/ui/icons/provider"
import { createMemo, Show, type ComponentProps } from "solid-js"
import "./agent-avatar.css"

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

const PROVIDER_ICON_SET = new Set<string>(providerIconNames)

/** Resolves the sharpest available provider logo (checking model family first so proxy providers like opencode-go still show DeepSeek/Claude/Gemini/GPT logos). */
export function resolveProviderIconId(provider?: string, model?: string): string | undefined {
  const combined = `${model ?? ""} ${provider ?? ""}`.toLowerCase()
  const modelText = (model ?? "").toLowerCase()

  if (modelText.includes("deepseek")) return "deepseek"
  if (modelText.includes("claude")) return "anthropic"
  if (modelText.includes("gemini")) return "google"
  if (/(^|[/:_\-\s])(gpt|o[134](?:$|-)|codex)/.test(modelText)) return "openai"
  if (modelText.includes("qwen")) return "alibaba"
  if (modelText.includes("mistral") || modelText.includes("devstral")) return "mistral"
  if (modelText.includes("kimi") || modelText.includes("moonshot")) return "moonshotai"
  if (modelText.includes("glm") || modelText.includes("zhipu")) return "zhipuai"
  if (modelText.includes("minimax")) return "minimax"
  if (modelText.includes("llama")) return "meta"
  if (modelText.includes("grok")) return "xai"

  const rawProvider = provider?.trim().toLowerCase()
  if (rawProvider && PROVIDER_ICON_SET.has(rawProvider)) return rawProvider

  const slashPrefix = model?.includes("/") ? model.split("/", 1)[0]?.trim().toLowerCase() : undefined
  if (slashPrefix && PROVIDER_ICON_SET.has(slashPrefix)) return slashPrefix

  if (combined.includes("deepseek")) return "deepseek"
  if (combined.includes("anthropic")) return "anthropic"
  if (combined.includes("openai")) return "openai"
  if (combined.includes("google")) return "google"
  return undefined
}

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
