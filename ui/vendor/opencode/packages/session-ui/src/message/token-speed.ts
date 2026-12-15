import type { SessionMessageAssistant } from "@opencode/client/promise"

export type AssistantOutputStats = {
  tokens: number
  exact: boolean
}

export type TurnTokenSpeed = {
  rate: number
  exact: boolean
  tokens: number
  durationMs: number
}

function estimateStreamedChars(message: SessionMessageAssistant): number {
  let chars = 0
  for (const part of message.content) {
    if (part.type === "text" || part.type === "reasoning") {
      chars += part.text.length
    } else if (part.type === "tool") {
      const input = part.state.input
      if (typeof input === "string") {
        chars += input.length
      } else if (input && typeof input === "object") {
        try {
          chars += JSON.stringify(input).length
        } catch {
          // Ignore non-serializable partial input
        }
      }
    }
  }
  return chars
}

export function assistantOutputStats(message: SessionMessageAssistant): AssistantOutputStats | undefined {
  const tokens = message.tokens
  if (tokens) {
    const exact = (tokens.output || 0) + (tokens.reasoning || 0)
    if (exact > 0) {
      return { tokens: exact, exact: true }
    }
  }

  if (message.time.completed !== undefined) return undefined

  const chars = estimateStreamedChars(message)
  const estimated = Math.floor(chars / 4)
  if (estimated < 4) return undefined

  return { tokens: estimated, exact: false }
}

export function turnTokenSpeed(
  messages: readonly SessionMessageAssistant[],
  nowMs?: number,
): TurnTokenSpeed | undefined {
  let totalTokens = 0
  let totalRawMs = 0
  let anyEstimated = false
  let anyStreaming = false

  for (const message of messages) {
    const stats = assistantOutputStats(message)
    if (!stats) continue

    const start = message.time.streamed ?? message.time.created
    const end = message.time.completed ?? nowMs
    if (end === undefined || end <= start) continue

    const rawMs = end - start
    if (rawMs <= 0) continue

    totalTokens += stats.tokens
    totalRawMs += rawMs
    if (!stats.exact) anyEstimated = true
    if (message.time.completed === undefined) anyStreaming = true
  }

  if (totalTokens <= 0 || totalRawMs < 100) return undefined

  const denomMs = Math.max(anyStreaming ? 500 : 150, totalRawMs)
  const rate = totalTokens / (denomMs / 1000)
  if (!Number.isFinite(rate) || rate <= 0) return undefined

  return {
    rate,
    exact: !anyEstimated,
    tokens: totalTokens,
    durationMs: totalRawMs,
  }
}

export function formatTokensPerSecond(rate: number, locale: string): string {
  const digits = rate >= 100 ? { maximumFractionDigits: 0 } : { minimumFractionDigits: 1, maximumFractionDigits: 1 }
  return new Intl.NumberFormat(locale, digits).format(rate)
}
