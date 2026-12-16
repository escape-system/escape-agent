import { expect, test } from "bun:test"
import { SessionTurn } from "./session-turn.js"

type Message = {
  id: string
  type: string
  time: { created: number; streamed?: number; streamEnded?: number; completed?: number }
  tokens?: { output: number; reasoning: number }
}

test("measures turn duration from the user prompt across assistant steps", () => {
  const final = step("assistant-2", { created: 27_000, completed: 30_000 })
  const messages = [input("user-1", 1_000), step("assistant-1", { created: 8_000, completed: 11_000 }), final]

  expect(SessionTurn.duration(messages, final)).toBe(29_000)
})

test("measures request throughput from decode windows without TTFT or tool time", () => {
  // Each step: 2s decode, 4s TTFT, 10s tool wait.
  const first = step("assistant-1", { created: 6_000, streamed: 10_000, streamEnded: 12_000, completed: 22_000 }, 20, 5)
  const final = step("assistant-2", { created: 32_000, streamed: 36_000, streamEnded: 38_000, completed: 48_000 }, 30, 10)
  const messages = [input("user-1", 1_000), first, final]

  // 65 tokens / 4s of active decode.
  expect(SessionTurn.tokensPerSecond(messages, final)).toBe(16.25)
  // Per-request TPS is one request's decode window only.
  expect(SessionTurn.requestTokensPerSecond(final)).toBe(20)
  expect(SessionTurn.requestTokensPerSecond(first)).toBe(12.5)
  first.time.streamed = undefined
  expect(SessionTurn.tokensPerSecond(messages, final)).toBeUndefined()
  expect(SessionTurn.requestTokensPerSecond(first)).toBeUndefined()
})

test("omits turn throughput when a decode stream boundary is unavailable", () => {
  const final = step("assistant-1", { created: 1 }, 20)
  expect(SessionTurn.tokensPerSecond([final], final)).toBeUndefined()
  expect(SessionTurn.requestTokensPerSecond(final)).toBeUndefined()
})

test("indexed and unindexed historical reads agree", () => {
  const first = step("first-step", { created: 4_000, streamed: 5_000, streamEnded: 6_000, completed: 7_000 }, 12)
  const final = step("second-step", { created: 9_000, streamed: 10_000, streamEnded: 12_000, completed: 13_000 }, 22)
  const messages: Message[] = [input("input", 3_000), first, input("later-input", 14_000), final]

  for (const message of [first, final]) {
    const index = messages.indexOf(message)
    expect(SessionTurn.duration(messages, message)).toBe(SessionTurn.duration(messages, message, { index }))
    expect(SessionTurn.tokensPerSecond(messages, message)).toBe(
      SessionTurn.tokensPerSecond(messages, message, { index }),
    )
  }
  expect(SessionTurn.tokensPerSecond(messages, final)).toBe(11)
})

test("preserves missing-anchor fallbacks without including the absent assistant's tokens", () => {
  const absent = step("absent", { created: 8_000, streamed: 9_000, streamEnded: 10_000, completed: 10_000 }, 900)
  const stored = step("stored", { created: 6_000, streamed: 8_000, streamEnded: 9_000, completed: 9_000 }, 20)
  const prompt = input("input", 5_000)

  expect(SessionTurn.duration([prompt, stored], absent)).toBe(5_000)
  expect(SessionTurn.tokensPerSecond([prompt, stored], absent)).toBe(20)
  expect(SessionTurn.duration([stored], absent)).toBe(2_000)
  expect(SessionTurn.tokensPerSecond([stored], absent)).toBe(20)
  expect(SessionTurn.duration([], absent)).toBe(2_000)
  expect(SessionTurn.tokensPerSecond([], absent)).toBeUndefined()
})

test("measures a marker-era turn from its first prompt across steers", () => {
  const final = step("second-step", { created: 8_000, streamed: 11_000, streamEnded: 13_000, completed: 14_000 }, 20)
  const messages: Message[] = [
    input("old-input", 0),
    step("old-step", { created: 1_000, streamed: 2_000, streamEnded: 4_000, completed: 5_000 }, 5),
    { type: "idle", id: "idle-1", time: { created: 5_500 } },
    input("input", 6_000),
    step("first-step", { created: 7_000, streamed: 8_000, streamEnded: 10_000, completed: 11_000 }, 10),
    input("steer", 11_500),
    final,
  ]

  expect(SessionTurn.legacy(messages)).toBe(false)
  expect(SessionTurn.duration(messages, final)).toBe(8_000)
  // 30 tokens / (2s + 2s decode)
  expect(SessionTurn.tokensPerSecond(messages, final)).toBe(7.5)
  expect(SessionTurn.requestTokensPerSecond(final)).toBe(10)
  expect(SessionTurn.duration(messages, final, { index: 6, legacy: true })).toBe(2_500)
  expect(SessionTurn.tokensPerSecond(messages, final, { index: 6, legacy: true })).toBe(10)
})

function input(id: string, created: number): Message {
  return { type: "user", id, time: { created } }
}

function step(id: string, time: Message["time"], output?: number, reasoning = 0): Message {
  return {
    type: "assistant",
    id,
    time,
    tokens: output === undefined ? undefined : { output, reasoning },
  }
}
