// Regression coverage for subagent tree popover default state, observer budget
// semantics, and all 11 backend RepairKind tones.
//
// The decisions live in `subagent-tree-state.ts` as pure functions so they are
// deterministically verified under `--conditions=solid` (Solid's server build).

import { describe, expect, test } from "bun:test"
import type { ObserverBudget } from "./agent-wire"
import {
  LEGACY_SUBAGENT_TREE_STORAGE_KEY,
  SUBAGENT_TREE_STORAGE_KEY,
  cappedTargetsCount,
  formatCompactDuration,
  formatRelativePast,
  isNodeBusy,
  isObserverRootExhausted,
  mergeObserverRepairs,
  readSubagentTreeCollapsed,
  repairKindTone,
  resolveObserverBudgetStatus,
  writeSubagentTreeCollapsed,
} from "./subagent-tree-state"

/** The two storage methods the helpers touch, backed by a plain map. */
function fakeStorage(entries: Record<string, string> = {}) {
  const values = new Map(Object.entries(entries))

  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => void values.set(key, value),
    values,
  }
}

describe("readSubagentTreeCollapsed", () => {
  test("starts closed by default when nothing is stored", () => {
    expect(readSubagentTreeCollapsed(fakeStorage())).toBe(true)
  })

  test("ignores a legacy expanded value and starts closed", () => {
    const storage = fakeStorage({ [LEGACY_SUBAGENT_TREE_STORAGE_KEY]: "false" })
    expect(readSubagentTreeCollapsed(storage)).toBe(true)
  })

  test("honours an explicit current-key expansion", () => {
    const storage = fakeStorage({ [SUBAGENT_TREE_STORAGE_KEY]: "false" })
    expect(readSubagentTreeCollapsed(storage)).toBe(false)
  })

  test("honours an explicit current-key collapse", () => {
    const storage = fakeStorage({
      [SUBAGENT_TREE_STORAGE_KEY]: "true",
      [LEGACY_SUBAGENT_TREE_STORAGE_KEY]: "false",
    })
    expect(readSubagentTreeCollapsed(storage)).toBe(true)
  })

  test("starts closed without any storage at all", () => {
    expect(readSubagentTreeCollapsed(undefined)).toBe(true)
  })
})

describe("writeSubagentTreeCollapsed", () => {
  test("records the choice under the current key only", () => {
    const storage = fakeStorage({ [LEGACY_SUBAGENT_TREE_STORAGE_KEY]: "false" })
    writeSubagentTreeCollapsed(false, storage)

    expect(storage.getItem(SUBAGENT_TREE_STORAGE_KEY)).toBe("false")
    expect(readSubagentTreeCollapsed(storage)).toBe(false)
  })

  test("survives a round trip for both directions", () => {
    const storage = fakeStorage()
    writeSubagentTreeCollapsed(false, storage)
    expect(readSubagentTreeCollapsed(storage)).toBe(false)

    writeSubagentTreeCollapsed(true, storage)
    expect(readSubagentTreeCollapsed(storage)).toBe(true)
  })

  test("tolerates a missing storage", () => {
    expect(() => writeSubagentTreeCollapsed(true, undefined)).not.toThrow()
  })
})

describe("observer budget semantics", () => {
  const baseBudget: ObserverBudget = {
    used: 3,
    limit: 5,
    exhausted: false,
    targetExhausted: false,
    windowMs: 600_000,
    targets: [],
  }

  test("ignores stale escalation when fresh budget reports exhausted: false", () => {
    expect(isObserverRootExhausted(baseBudget, { reason: "old escalation", budget: 5 })).toBe(false)
    expect(
      resolveObserverBudgetStatus({
        budget: baseBudget,
        escalation: { reason: "old escalation", budget: 5 },
        repairCount: 3,
      }),
    ).toBe("active")
  })

  test("distinguishes per-target cap from root exhaustion (never shows exhausted at 3/5)", () => {
    const targetCapped: ObserverBudget = {
      ...baseBudget,
      exhausted: false,
      targetExhausted: true,
      targets: [{ target: "ses_worker", used: 3, limit: 3 }],
    }

    expect(isObserverRootExhausted(targetCapped, undefined)).toBe(false)
    expect(cappedTargetsCount(targetCapped)).toBe(1)
    expect(resolveObserverBudgetStatus({ budget: targetCapped, repairCount: 3 })).toBe("target_capped")
  })

  test("reports exhausted only when root budget or escalation is exhausted", () => {
    const rootExhausted: ObserverBudget = {
      ...baseBudget,
      used: 5,
      limit: 5,
      exhausted: true,
      targetExhausted: true,
    }
    expect(isObserverRootExhausted(rootExhausted, undefined)).toBe(true)
    expect(resolveObserverBudgetStatus({ budget: rootExhausted, repairCount: 5 })).toBe("exhausted")

    // When no budget snapshot exists yet, an object escalation uses its exhausted flag.
    expect(isObserverRootExhausted(undefined, { reason: "target cap", budget: { ...baseBudget, exhausted: false } })).toBe(false)
    expect(isObserverRootExhausted(undefined, { reason: "root cap", budget: rootExhausted })).toBe(true)
    expect(isObserverRootExhausted(undefined, { reason: "legacy", budget: 5 })).toBe(true)
  })

  test("reports idle when there is no budget usage, strips, repairs, or exhaustion", () => {
    expect(
      resolveObserverBudgetStatus({
        budget: { ...baseBudget, used: 0 },
        repairCount: 0,
        activeStrips: 0,
      }),
    ).toBe("idle")
    expect(
      resolveObserverBudgetStatus({
        budget: { ...baseBudget, used: 0 },
        repairCount: 0,
        activeStrips: 2,
      }),
    ).toBe("active")
  })
})

describe("repair kind tones and helpers", () => {
  test("maps all 11 backend RepairKind values accurately", () => {
    expect(repairKindTone("notify")).toBe("info")
    expect(repairKindTone("steer")).toBe("info")
    expect(repairKindTone("checkpoint")).toBe("info")
    expect(repairKindTone("requeue")).toBe("warning")
    expect(repairKindTone("retry_tool")).toBe("warning")
    expect(repairKindTone("repost")).toBe("warning")
    expect(repairKindTone("compact_context")).toBe("warning")
    expect(repairKindTone("cancel_tool")).toBe("danger")
    expect(repairKindTone("restart_subagent")).toBe("danger")
    expect(repairKindTone("switch_model")).toBe("danger")
    expect(repairKindTone("request_budget_extension")).toBe("success")
    expect(repairKindTone("unknown_future_kind")).toBe("neutral")
  })

  test("dedupes live repairs on top of fetched rows", () => {
    const merged = mergeObserverRepairs(
      [{ id: "obr_1", kind: "steer", reason: "stalled", target: "ses_a", attempt: 1 }],
      [
        { kind: "steer", reason: "stalled", target: "ses_a", attempt: 1 },
        { kind: "notify", reason: "fresh", target: "ses_b", attempt: 1 },
      ],
    )
    expect(merged.map((r) => r.kind)).toEqual(["notify", "steer"])
  })

  test("detects node busy from either state or runtime busy flag", () => {
    expect(isNodeBusy({ state: "busy" })).toBe(true)
    expect(isNodeBusy({ state: "idle", busy: true })).toBe(true)
    expect(isNodeBusy({ state: "idle", busy: false })).toBe(false)
  })

  test("formats compact durations and relative past timestamps in EN and TR", () => {
    expect(formatCompactDuration(600_000, "tr")).toBe("10dk")
    expect(formatCompactDuration(600_000, "en")).toBe("10m")
    expect(formatCompactDuration(75_000, "tr")).toBe("1dk 15sn")
    expect(formatCompactDuration(75_000, "en")).toBe("1m 15s")
    expect(formatRelativePast(100_000, 102_000, "tr")).toBe("şimdi")
    expect(formatRelativePast(100_000, 102_000, "en")).toBe("now")
    expect(formatRelativePast(0, 180_000, "tr")).toBe("3dk önce")
    expect(formatRelativePast(0, 180_000, "en")).toBe("3m ago")
  })
})
