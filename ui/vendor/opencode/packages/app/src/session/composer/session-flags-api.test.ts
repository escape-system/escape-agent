import { describe, expect, test } from "bun:test"
import {
  clearDraftFlags,
  effectiveForFlags,
  getDraftFlags,
  hasCustomDraftFlags,
  parseFlagsEnvelope,
  patchDraftFlags,
} from "./session-flags-api"

describe("session-flags-api", () => {
  test("computes graded complex depths and keeps root restrictions strict at level >= 2", () => {
    expect(effectiveForFlags({ complex: { enabled: false, level: 0 }, heavy: { enabled: true, primary: false } })).toEqual({
      maxDepth: 1,
      maxChildren: 8,
      restrictsRootTools: false,
      heavySubagent: true,
      heavyPrimary: false,
    })

    expect(effectiveForFlags({ complex: { enabled: true, level: 1 }, heavy: { enabled: true, primary: false } })).toEqual({
      maxDepth: 2,
      maxChildren: 32,
      restrictsRootTools: false,
      heavySubagent: true,
      heavyPrimary: false,
    })

    expect(effectiveForFlags({ complex: { enabled: true, level: 3 }, heavy: { enabled: true, primary: false } })).toEqual({
      maxDepth: 4,
      maxChildren: 96,
      restrictsRootTools: true,
      heavySubagent: true,
      heavyPrimary: false,
    })

    expect(effectiveForFlags({ complex: { enabled: true, level: 4 }, heavy: { enabled: true, primary: true } })).toEqual({
      maxDepth: 5,
      maxChildren: 128,
      restrictsRootTools: true,
      heavySubagent: true,
      heavyPrimary: true,
    })
  })

  test("parses wire envelope and updates pre-session draft flags cleanly", () => {
    const parsed = parseFlagsEnvelope({
      flags: { complex: { enabled: true, level: 4 }, heavy: { enabled: false, primary: true } },
    })
    expect(parsed?.flags.complex.level).toBe(4)
    expect(parsed?.effective.maxDepth).toBe(5)
    expect(parsed?.effective.restrictsRootTools).toBe(true)

    clearDraftFlags("t_draft")
    expect(hasCustomDraftFlags("t_draft")).toBe(false)
    patchDraftFlags("t_draft", { complex: { enabled: true, level: 3 }, heavy: { primary: true } })
    expect(hasCustomDraftFlags("t_draft")).toBe(true)
    expect(getDraftFlags("t_draft").complex.level).toBe(3)
    expect(getDraftFlags("t_draft").heavy.primary).toBe(true)
    clearDraftFlags("t_draft")
  })
})
