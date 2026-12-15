import { expect, test } from "bun:test"
import type { SessionMessageAssistant } from "@opencode/client/promise"
import { assistantOutputStats, formatTokensPerSecond, turnTokenSpeed } from "./token-speed"

function makeAssistant(overrides: Partial<SessionMessageAssistant> = {}): SessionMessageAssistant {
  return {
    id: "msg_a1",
    type: "assistant",
    agent: "engineer",
    model: { id: "claude-sonnet-4", providerID: "anthropic" },
    content: [{ type: "text", text: "hello" }],
    time: { created: 1_000, completed: 5_000 },
    ...overrides,
  } as SessionMessageAssistant
}

test("returns undefined when completed message has no token count", () => {
  const msg = makeAssistant()
  expect(assistantOutputStats(msg)).toBeUndefined()
  expect(turnTokenSpeed([msg])).toBeUndefined()
})

test("computes exact output+reasoning tokens per second across turn steps", () => {
  const step1 = makeAssistant({
    id: "msg_1",
    time: { created: 1_000, streamed: 1_500, completed: 3_500 }, // 2.0s active
    tokens: { input: 100, output: 80, reasoning: 20, cache: { read: 0, write: 0 } },
  })
  const step2 = makeAssistant({
    id: "msg_2",
    time: { created: 10_000, streamed: 10_200, completed: 12_200 }, // 2.0s active (6.5s tool gap excluded!)
    tokens: { input: 200, output: 100, reasoning: 0, cache: { read: 0, write: 0 } },
  })
  const speed = turnTokenSpeed([step1, step2])
  expect(speed).toBeDefined()
  expect(speed!.exact).toBe(true)
  expect(speed!.tokens).toBe(200)
  expect(speed!.durationMs).toBe(4_000)
  expect(speed!.rate).toBeCloseTo(50.0, 2)
})

test("estimates live streaming speed from characters before step finishes", () => {
  const live = makeAssistant({
    time: { created: 1_000, streamed: 2_000 },
    content: [{ type: "text", text: "a".repeat(400) }], // ~100 tokens over 2s = ~50 tok/s
  })
  const speed = turnTokenSpeed([live], 4_000)
  expect(speed).toBeDefined()
  expect(speed!.exact).toBe(false)
  expect(speed!.tokens).toBe(100)
  expect(speed!.rate).toBeCloseTo(50.0, 2)
})

test("formats compact decimals below 100 and whole integers from 100 upward", () => {
  expect(formatTokensPerSecond(42.64, "en-US")).toBe("42.6")
  expect(formatTokensPerSecond(142.8, "en-US")).toBe("143")
})
