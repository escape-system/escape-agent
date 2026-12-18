import { type Component, For, createEffect, createMemo, createSignal } from "solid-js"
import { TextInput } from "@escape/ui/text-input"
import { Textarea } from "@escape/ui/textarea"
import { Schema } from "effect"
import { Persistence } from "@/runtime/persistence/schema"
import type { ModelQuota, RegistryModel } from "./api"
import { highlightRanges } from "./chain"

/** Persisted provider-fold state, shared with `runtime/persistence/consumers.test.ts`. */
export const ModelProvidersSchema = Schema.Struct({
  collapsed: Persistence.record(Persistence.fallback(Schema.Boolean, () => false)),
})

export type ModelGroup = { providerID: string; models: RegistryModel[] }

export const SYSTEM_ROLE_NAMES = ["observer", "scribe"] as const

export const parseNumber = (value: string): number | undefined => {
  if (!value) return undefined
  const parsed = Number(value)

  return Number.isFinite(parsed) && parsed >= 0 ? parsed : undefined
}

export const clearKey = (overrides: Record<string, boolean>, key: string): Record<string, boolean> => {
  const next = { ...overrides }

  delete next[key]

  return next
}

export const invalidModelRef = (message: string): string | undefined => /invalid_model:\s*(\S+)/.exec(message)?.[1]

export const percentUsed = (model: RegistryModel): number | undefined => {
  const usage = model.usage
  const quota: ModelQuota | undefined = model.quota

  if (quota?.remainingPercent !== undefined) return Math.max(0, Math.min(100, 100 - quota.remainingPercent))

  if (!usage || usage.windowHours <= 0) return undefined

  if (quota?.maxRequests !== undefined && quota.maxRequests > 0) {
    const used = quota.usedRequests ?? usage.requests

    return Math.max(0, Math.min(100, (used / quota.maxRequests) * 100))
  }

  if (quota?.maxCostUsd !== undefined && quota.maxCostUsd > 0) {
    const used = quota.usedCostUsd ?? usage.costUsd

    if (used === undefined) return undefined

    return Math.max(0, Math.min(100, (used / quota.maxCostUsd) * 100))
  }

  return undefined
}

/** A text/number field that commits on blur or Enter and never sends an untouched value. */
export const CommitInput: Component<{
  value: string
  label: string
  placeholder?: string
  numeric?: boolean
  step?: string
  disabled?: boolean
  onCommit: (value: string) => void
}> = (props) => {
  const [draft, setDraft] = createSignal(props.value)
  let focused = false

  createEffect(() => {
    const value = props.value

    if (!focused) setDraft(value)
  })

  return (
    <TextInput
      type={props.numeric ? "number" : "text"}
      numeric={props.numeric}
      min={props.numeric ? "0" : undefined}
      step={props.numeric ? (props.step ?? "0.01") : undefined}
      class="w-full"
      value={draft()}
      placeholder={props.placeholder}
      aria-label={props.label}
      disabled={props.disabled}
      spellcheck={!props.numeric}
      onInput={(event) => setDraft(event.currentTarget.value)}
      onFocus={() => (focused = true)}
      onBlur={() => {
        focused = false
        const next = draft().trim()

        if (next !== props.value) props.onCommit(next)
      }}
      onKeyDown={(event) => {
        if (event.key === "Enter") event.currentTarget.blur()
      }}
    />
  )
}

/** A free-text note that commits on blur or Cmd/Ctrl+Enter. */
export const NoteTextarea: Component<{
  value: string
  label: string
  placeholder: string
  disabled?: boolean
  onCommit: (value: string) => void
}> = (props) => {
  const [draft, setDraft] = createSignal(props.value)
  let focused = false

  createEffect(() => {
    const value = props.value

    if (!focused) setDraft(value)
  })

  const commit = () => {
    const next = draft().trim()

    if (next !== props.value) props.onCommit(next)
  }

  return (
    <Textarea
      rows={2}
      class="!w-full"
      value={draft()}
      aria-label={props.label}
      placeholder={props.placeholder}
      disabled={props.disabled}
      onFocus={() => (focused = true)}
      onInput={(event) => setDraft(event.currentTarget.value)}
      onBlur={() => {
        focused = false
        commit()
      }}
      onKeyDown={(event) => {
        if (event.key !== "Enter" || !(event.metaKey || event.ctrlKey)) return
        event.preventDefault()
        commit()
        event.currentTarget.blur()
      }}
    />
  )
}

export const Highlighted: Component<{ text: string; query: string }> = (props) => {
  const parts = createMemo(() => {
    const ranges = highlightRanges(props.text, props.query)
    const split: { text: string; match: boolean }[] = []
    let at = 0

    for (const range of ranges) {
      if (range.start > at) split.push({ text: props.text.slice(at, range.start), match: false })
      split.push({ text: props.text.slice(range.start, range.end), match: true })
      at = range.end
    }

    if (at < props.text.length) split.push({ text: props.text.slice(at), match: false })

    return split
  })

  return (
    <For each={parts()}>
      {(part) =>
        part.match ? (
          <mark class="bg-transparent text-v2-text-text-accent">{part.text}</mark>
        ) : (
          <>{part.text}</>
        )
      }
    </For>
  )
}
