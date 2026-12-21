import type { Component, JSX } from "solid-js"
import { createMemo, splitProps } from "solid-js"
import sprite from "./provider-icons/sprite.svg"
import { iconNames } from "./provider-icons/types"

const PROVIDER_ICON_SET = new Set<string>(iconNames)

/**
 * Resolves the sharpest available provider logo id.
 * Checks model family first so proxy providers (e.g. `opencode-go`) still display
 * the underlying DeepSeek / Claude / Gemini / GPT / etc. brand mark.
 */
export function resolveProviderIconId(provider?: string, model?: string): string | undefined {
  const modelText = (model ?? "").toLowerCase()
  const combined = `${modelText} ${(provider ?? "").toLowerCase()}`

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

export type ProviderIconProps = JSX.SVGElementTags["svg"] & {
  id: string
}

export const ProviderIcon: Component<ProviderIconProps> = (props) => {
  const [local, rest] = splitProps(props, ["id", "class", "classList"])
  const resolved = createMemo(() => (PROVIDER_ICON_SET.has(local.id) ? local.id : "synthetic"))

  return (
    <svg
      data-component="provider-icon"
      {...rest}
      classList={{
        ...local.classList,
        [local.class ?? ""]: !!local.class,
      }}
    >
      <use href={`${sprite}#${resolved()}`} />
    </svg>
  )
}
