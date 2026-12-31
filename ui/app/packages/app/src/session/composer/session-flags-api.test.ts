import { describe, expect, test } from "bun:test"
import {
  clearDraftFlags,
  effectiveForFlags,
  flushDraftFlagsToSession,
  getDraftFlags,
  hasCustomDraftFlags,
  parseFlagsEnvelope,
  patchDraftFlags,
} from "./session-flags-api"

describe("session-flags-api", () => {
  test("computes graded complex depths, rootTools defaults, and foreman auto defaults", () => {
    expect(effectiveForFlags({ complex: { enabled: false, level: 0 }, heavy: { enabled: true, primary: false } })).toEqual({
      maxDepth: 1,
      maxChildren: 8,
      rootTools: "full",
      rootToolsSource: "auto",
      restrictsRootTools: false,
      restrictsAllDirectTools: false,
      foremanEnabled: false,
      foremanSource: "auto",
      heavySubagent: true,
      heavyPrimary: false,
      heavyPrimaryEffective: false,
      organizerAllowed: false,
    })

    expect(effectiveForFlags({ complex: { enabled: true, level: 1 }, heavy: { enabled: true, primary: false } })).toEqual({
      maxDepth: 2,
      maxChildren: 32,
      rootTools: "full",
      rootToolsSource: "auto",
      restrictsRootTools: false,
      restrictsAllDirectTools: false,
      foremanEnabled: true,
      foremanSource: "auto",
      heavySubagent: true,
      heavyPrimary: false,
      heavyPrimaryEffective: false,
      organizerAllowed: false,
    })

    expect(effectiveForFlags({ complex: { enabled: true, level: 3 }, heavy: { enabled: true, primary: true } })).toEqual({
      maxDepth: 4,
      maxChildren: 96,
      rootTools: "readonly",
      rootToolsSource: "auto",
      restrictsRootTools: true,
      restrictsAllDirectTools: false,
      foremanEnabled: true,
      foremanSource: "auto",
      heavySubagent: true,
      heavyPrimary: true,
      heavyPrimaryEffective: true,
      organizerAllowed: false,
    })

    expect(effectiveForFlags({ complex: { enabled: true, level: 4 }, heavy: { enabled: true, primary: true } })).toEqual({
      maxDepth: 5,
      maxChildren: 128,
      rootTools: "orchestrator",
      rootToolsSource: "auto",
      restrictsRootTools: true,
      restrictsAllDirectTools: true,
      foremanEnabled: true,
      foremanSource: "auto",
      heavySubagent: true,
      heavyPrimary: true,
      heavyPrimaryEffective: false,
      organizerAllowed: true,
    })
  })

  test("parses wire envelope and preserves sticky manual draft overrides with null reset", () => {
    const parsed = parseFlagsEnvelope({
      flags: {
        complex: { enabled: true, level: 4 },
        heavy: { enabled: false, primary: true },
        rootTools: "readonly",
        foreman: { enabled: false },
      },
    })
    expect(parsed?.flags.complex.level).toBe(4)
    expect(parsed?.effective.maxDepth).toBe(5)
    expect(parsed?.effective.rootTools).toBe("readonly")
    expect(parsed?.effective.rootToolsSource).toBe("manual")
    expect(parsed?.effective.restrictsRootTools).toBe(true)
    expect(parsed?.effective.restrictsAllDirectTools).toBe(false)
    expect(parsed?.effective.foremanEnabled).toBe(false)
    expect(parsed?.effective.foremanSource).toBe("manual")
    expect(parsed?.effective.heavyPrimaryEffective).toBe(true)
    expect(parsed?.effective.organizerAllowed).toBe(true)

    clearDraftFlags("t_draft")
    expect(hasCustomDraftFlags("t_draft")).toBe(false)
    patchDraftFlags("t_draft", {
      complex: { enabled: true, level: 3 },
      heavy: { primary: true },
      rootTools: "orchestrator",
      foreman: { enabled: false },
    })
    expect(hasCustomDraftFlags("t_draft")).toBe(true)
    expect(getDraftFlags("t_draft").rootTools).toBe("orchestrator")
    expect(getDraftFlags("t_draft").foreman?.enabled).toBe(false)

    // Level change preserves manual overrides.
    patchDraftFlags("t_draft", { complex: { enabled: true, level: 1 } })
    const sticky = effectiveForFlags(getDraftFlags("t_draft"))
    expect(sticky.rootTools).toBe("orchestrator")
    expect(sticky.rootToolsSource).toBe("manual")
    expect(sticky.foremanEnabled).toBe(false)
    expect(sticky.foremanSource).toBe("manual")

    // Null resets back to auto.
    patchDraftFlags("t_draft", { rootTools: null, foreman: { enabled: null } })
    const reset = effectiveForFlags(getDraftFlags("t_draft"))
    expect(reset.rootTools).toBe("full")
    expect(reset.rootToolsSource).toBe("auto")
    expect(reset.foremanEnabled).toBe(true)
    expect(reset.foremanSource).toBe("auto")
    clearDraftFlags("t_draft")
  })

  test("flushDraftFlagsToSession omits auto fields and sends explicit overrides cleanly", async () => {
    clearDraftFlags("t_flush")
    const calls: Array<{ path: string; body: Record<string, unknown> }> = []
    const fakeReq = async (path: string, init?: RequestInit) => {
      calls.push({ path, body: JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown> })
      return new Response("{}", { status: 200 })
    }

    await flushDraftFlagsToSession(fakeReq, "t_flush", "ses_1")
    expect(calls).toHaveLength(0)

    patchDraftFlags("t_flush", {
      complex: { enabled: true, level: 4 },
      rootTools: "readonly",
      foreman: { enabled: false },
    })
    await flushDraftFlagsToSession(fakeReq, "t_flush", "ses_1")
    expect(calls).toHaveLength(1)
    expect(calls[0]?.path).toBe("/api/session/ses_1/flags")
    expect(calls[0]?.body).toEqual({
      complex: { enabled: true, level: 4 },
      heavy: { enabled: true, primary: false },
      rootTools: "readonly",
      foreman: { enabled: false },
    })
    expect(hasCustomDraftFlags("t_flush")).toBe(false)

    patchDraftFlags("t_flush_err", { complex: { enabled: true, level: 2 } })
    const failingReq = async () =>
      Response.json({ message: "flags rejected" }, { status: 400 })
    await expect(flushDraftFlagsToSession(failingReq, "t_flush_err", "ses_2")).rejects.toThrow("flags rejected")
    expect(hasCustomDraftFlags("t_flush_err")).toBe(true)
    clearDraftFlags("t_flush_err")
  })
})
