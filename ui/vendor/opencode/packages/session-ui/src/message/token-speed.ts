import type { SessionMessageAssistant } from "@opencode/client/promise"

export type AssistantOutputStats = {
  tokens: number
  exact: boolean
}

export type TurnTokenSpeed = {
  rate: number
  exact: boolean
  tokens: number
  /** Active model decode time (`streamEnded - streamed`), never TTFT or tool wall time. */
  durationMs: number
  /** Sum of request TTFTs (`streamed - created`) for the covered requests, when known. */
  ttftMs?: number
  /** Number of model requests represented by this rate. */
  requests?: number
}

export type RequestSpeedSummary = {
  /** Weighted average decode rate across completed model requests. */
  averageRate: number
  requests: number
  tokens: number
  decodeMs: number
  ttftMs?: number
  avgTtftMs?: number
  toolMs?: number
  avgToolMs?: number
  wallMs?: number
  avgWallMs?: number
  /** Most recent completed request's true decode speed. */
  last: TurnTokenSpeed
  lastToolMs?: number
  lastWallMs?: number
}

export type StreamDeltaSample = {
  /** Event creation timestamp (epoch ms). */
  at: number
  /** Estimated tokens represented by this delta chunk. */
  tokens: number
}

export type DecodeTiming = {
  /** Time spent receiving model output after the first token. */
  decodeMs: number
  /** Time-to-first-token, when the streamed/created stamps are usable. */
  ttftMs?: number
  /** Time spent after the stream closed (normally tool execution). */
  toolMs?: number
  /** Whole request wall time (`completed - created`), when completed. */
  wallMs?: number
}

/** Rolling live-rate window and idle tolerance for model delta chunks. */
export const LIVE_STREAM_WINDOW_MS = 1_500
export const LIVE_STREAM_IDLE_MS = 1_000
const MIN_LIVE_SPAN_MS = 100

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

/** Split a request into TTFT, active decode, and post-stream tool wall time. */
export function assistantDecodeTiming(message: Pick<SessionMessageAssistant, "time">): DecodeTiming | undefined {
  const created = message.time.created
  const streamed = message.time.streamed
  const streamEnded = message.time.streamEnded
  if (streamed === undefined || streamEnded === undefined) return undefined
  const decodeMs = streamEnded - streamed
  if (!Number.isFinite(decodeMs) || decodeMs <= 0) return undefined

  const completed = message.time.completed
  const ttftMs = streamed >= created ? streamed - created : undefined
  const toolMs = completed !== undefined && completed >= streamEnded ? completed - streamEnded : undefined
  const wallMs = completed !== undefined && completed >= created ? completed - created : undefined
  return {
    decodeMs,
    ...(ttftMs !== undefined ? { ttftMs } : {}),
    ...(toolMs !== undefined ? { toolMs } : {}),
    ...(wallMs !== undefined ? { wallMs } : {}),
  }
}

/**
 * True per-request decode speed: `(output + reasoning) / (streamEnded - streamed)`.
 * TTFT (`streamed - created`) and tool wall time (`completed - streamEnded`) are excluded.
 */
export function requestTokenSpeed(message: SessionMessageAssistant): TurnTokenSpeed | undefined {
  const tokens = (message.tokens?.output ?? 0) + (message.tokens?.reasoning ?? 0)
  if (tokens <= 0) return undefined
  const timing = assistantDecodeTiming(message)
  if (!timing) return undefined
  const rate = tokens / (timing.decodeMs / 1000)
  if (!Number.isFinite(rate) || rate <= 0) return undefined
  return {
    rate,
    exact: true,
    tokens,
    durationMs: timing.decodeMs,
    ...(timing.ttftMs !== undefined ? { ttftMs: timing.ttftMs } : {}),
    requests: 1,
  }
}

/** Aggregate decode speed across completed LLM requests in the supplied sequence. */
export function turnTokenSpeed(
  messages: readonly SessionMessageAssistant[],
  _nowMs?: number,
): TurnTokenSpeed | undefined {
  let totalTokens = 0
  let totalDecodeMs = 0
  let totalTtftMs = 0
  let ttftKnown = true
  let requests = 0

  for (const message of messages) {
    const speed = requestTokenSpeed(message)
    if (!speed) continue
    totalTokens += speed.tokens
    totalDecodeMs += speed.durationMs
    if (speed.ttftMs === undefined) ttftKnown = false
    else totalTtftMs += speed.ttftMs
    requests += 1
  }

  if (totalTokens <= 0 || totalDecodeMs <= 0 || requests === 0) return undefined
  const rate = totalTokens / (totalDecodeMs / 1000)
  if (!Number.isFinite(rate) || rate <= 0) return undefined
  return {
    rate,
    exact: true,
    tokens: totalTokens,
    durationMs: totalDecodeMs,
    ...(ttftKnown ? { ttftMs: totalTtftMs } : {}),
    requests,
  }
}

/** Advanced per-session TPS stats over completed model requests. */
export function summarizeRequestSpeeds(
  messages: readonly SessionMessageAssistant[],
): RequestSpeedSummary | undefined {
  let requests = 0
  let tokens = 0
  let decodeMs = 0
  let ttftTotal = 0
  let ttftCount = 0
  let toolTotal = 0
  let toolCount = 0
  let wallTotal = 0
  let wallCount = 0
  let last: TurnTokenSpeed | undefined
  let lastToolMs: number | undefined
  let lastWallMs: number | undefined

  for (const message of messages) {
    const speed = requestTokenSpeed(message)
    if (!speed) continue
    const timing = assistantDecodeTiming(message)
    requests += 1
    tokens += speed.tokens
    decodeMs += speed.durationMs
    if (timing?.ttftMs !== undefined) {
      ttftTotal += timing.ttftMs
      ttftCount += 1
    }
    if (timing?.toolMs !== undefined) {
      toolTotal += timing.toolMs
      toolCount += 1
    }
    if (timing?.wallMs !== undefined) {
      wallTotal += timing.wallMs
      wallCount += 1
    }
    last = speed
    lastToolMs = timing?.toolMs
    lastWallMs = timing?.wallMs
  }

  if (!last || requests === 0 || tokens <= 0 || decodeMs <= 0) return undefined
  const averageRate = tokens / (decodeMs / 1000)
  if (!Number.isFinite(averageRate) || averageRate <= 0) return undefined
  return {
    averageRate,
    requests,
    tokens,
    decodeMs,
    ...(ttftCount > 0 ? { ttftMs: ttftTotal, avgTtftMs: ttftTotal / ttftCount } : {}),
    ...(toolCount > 0 ? { toolMs: toolTotal, avgToolMs: toolTotal / toolCount } : {}),
    ...(wallCount > 0 ? { wallMs: wallTotal, avgWallMs: wallTotal / wallCount } : {}),
    last,
    ...(lastToolMs !== undefined ? { lastToolMs } : {}),
    ...(lastWallMs !== undefined ? { lastWallMs } : {}),
  }
}

/**
 * Live rolling decode rate from model delta chunks only.
 *
 * Returns undefined as soon as deltas stop arriving for `idleMs`, so tool execution,
 * permission waits, retries and compaction never keep counting time against a frozen
 * token count.
 */
export function rollingTokenSpeed(
  samples: readonly StreamDeltaSample[],
  nowMs: number,
  windowMs = LIVE_STREAM_WINDOW_MS,
  idleMs = LIVE_STREAM_IDLE_MS,
): TurnTokenSpeed | undefined {
  if (samples.length === 0) return undefined
  const eligible = samples.filter((sample) => sample.at <= nowMs)
  if (eligible.length === 0) return undefined
  const last = eligible.at(-1)!
  if (!Number.isFinite(last.at) || nowMs - last.at > idleMs) return undefined

  const active = eligible.filter((sample) => sample.at >= nowMs - windowMs)
  if (active.length < 2) return undefined
  const first = active[0]!
  const final = active.at(-1)!
  const span = final.at - first.at
  if (span < MIN_LIVE_SPAN_MS) return undefined

  const tokens = active.reduce((sum, sample) => sum + sample.tokens, 0)
  const durationMs = Math.max(span, MIN_LIVE_SPAN_MS)
  const rate = tokens / (durationMs / 1000)
  if (!Number.isFinite(rate) || rate <= 0) return undefined
  return {
    rate,
    exact: false,
    tokens,
    durationMs,
    requests: 1,
  }
}

export function formatTokensPerSecond(rate: number, locale: string): string {
  const digits = rate >= 100 ? { maximumFractionDigits: 0 } : { minimumFractionDigits: 1, maximumFractionDigits: 1 }
  return new Intl.NumberFormat(locale, digits).format(rate)
}
