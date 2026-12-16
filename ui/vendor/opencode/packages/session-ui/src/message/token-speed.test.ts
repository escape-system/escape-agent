import { expect, test } from "bun:test"
import type { SessionMessageAssistant } from "@opencode/client/promise"
import {
  assistantDecodeTiming,
  formatTokensPerSecond,
  requestTokenSpeed,
  rollingTokenSpeed,
  summarizeRequestSpeeds,
  turnTokenSpeed,
} from "./token-speed"

function makeAssistant(overrides: Partial<SessionMessageAssistant> = {}): SessionMessageAssistant {
  return {
    id: "msg_a1",
    type: "assistant",
    agent: "engineer",
    model: { id: "claude-sonnet-4", providerID: "anthropic" },
    content: [{ type: "text", text: "hello" }],
    time: { created: 1_000, streamed: 1_500, streamEnded: 3_500, completed: 5_000 },
    ...overrides,
  } as SessionMessageAssistant
}

test("returns undefined when a step has no token count or no decode boundary", () => {
  expect(requestTokenSpeed(makeAssistant())).toBeUndefined()
  expect(
    requestTokenSpeed(
      makeAssistant({
        tokens: { input: 100, output: 80, reasoning: 20, cache: { read: 0, write: 0 } },
        time: { created: 1_000, streamed: 1_500, completed: 5_000 },
      }),
    ),
  ).toBeUndefined()
})

test("per-request TPS is output+reasoning over streamEnded-streamed, excluding TTFT and tool time", () => {
  // 0.5s TTFT, 2.0s decode, 15s tool wall time: the decode speed is 200 / 2s.
  const step = makeAssistant({
    time: { created: 1_000, streamed: 1_500, streamEnded: 3_500, completed: 18_500 },
    tokens: { input: 100, output: 150, reasoning: 50, cache: { read: 0, write: 0 } },
  })
  const speed = requestTokenSpeed(step)
  expect(speed).toBeDefined()
  expect(speed!.rate).toBeCloseTo(100, 5)
  expect(speed!.tokens).toBe(200)
  expect(speed!.durationMs).toBe(2_000)
  expect(speed!.ttftMs).toBe(500)
  expect(speed!.requests).toBe(1)
  expect(assistantDecodeTiming(step)).toEqual({
    decodeMs: 2_000,
    ttftMs: 500,
    toolMs: 15_000,
    wallMs: 17_500,
  })
})

test("aggregates per-request decode durations without counting tool gaps", () => {
  const step1 = makeAssistant({
    id: "msg_1",
    time: { created: 1_000, streamed: 1_500, streamEnded: 3_500, completed: 15_000 }, // 2.0s decode
    tokens: { input: 100, output: 80, reasoning: 20, cache: { read: 0, write: 0 } },
  })
  const step2 = makeAssistant({
    id: "msg_2",
    time: { created: 20_000, streamed: 20_200, streamEnded: 22_200, completed: 40_000 }, // 2.0s decode
    tokens: { input: 200, output: 100, reasoning: 0, cache: { read: 0, write: 0 } },
  })
  const speed = turnTokenSpeed([step1, step2])
  expect(speed).toBeDefined()
  expect(speed!.exact).toBe(true)
  expect(speed!.tokens).toBe(200)
  expect(speed!.durationMs).toBe(4_000)
  expect(speed!.rate).toBeCloseTo(50, 5)
  expect(speed!.requests).toBe(2)
})

test("live rolling rate uses delta samples only and stops when deltas go idle", () => {
  const samples = [
    { at: 1_000, tokens: 25 },
    { at: 1_250, tokens: 25 },
    { at: 1_500, tokens: 25 },
  ]
  const live = rollingTokenSpeed(samples, 1_500)
  expect(live).toBeDefined()
  expect(live!.exact).toBe(false)
  expect(live!.tokens).toBe(75)
  expect(live!.rate).toBeCloseTo(150, 5)

  expect(rollingTokenSpeed(samples, 1_200)).toBeUndefined()
  expect(rollingTokenSpeed(samples, 3_000)).toBeUndefined()
})

test("summarizes weighted average, last request, TTFT and tool time", () => {
  const first = makeAssistant({
    id: "msg_1",
    time: { created: 1_000, streamed: 1_500, streamEnded: 3_500, completed: 8_500 }, // 2s decode, 0.5s ttft, 5s tool
    tokens: { input: 100, output: 80, reasoning: 20, cache: { read: 0, write: 0 } },
  })
  const last = makeAssistant({
    id: "msg_2",
    time: { created: 10_000, streamed: 10_400, streamEnded: 12_400, completed: 12_900 }, // 2s decode, 0.4s ttft
    tokens: { input: 100, output: 120, reasoning: 30, cache: { read: 0, write: 0 } },
  })
  const summary = summarizeRequestSpeeds([first, last])
  expect(summary).toBeDefined()
  expect(summary!.averageRate).toBeCloseTo(250 / 4, 5)
  expect(summary!.requests).toBe(2)
  expect(summary!.tokens).toBe(250)
  expect(summary!.decodeMs).toBe(4_000)
  expect(summary!.avgTtftMs).toBe(450)
  expect(summary!.avgToolMs).toBe(2_750)
  expect(summary!.last.rate).toBeCloseTo(75, 5)
  expect(summary!.lastToolMs).toBe(500)
  expect(summarizeRequestSpeeds([makeAssistant()])).toBeUndefined()
})

test("formats compact decimals below 100 and whole integers from 100 upward", () => {
  expect(formatTokensPerSecond(42.64, "en-US")).toBe("42.6")
  expect(formatTokensPerSecond(142.8, "en-US")).toBe("143")
})
