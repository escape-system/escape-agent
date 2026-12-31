import { describe, expect, test } from "bun:test"
import {
  copyablePromptText,
  NEW_SESSION_TIMEOUTS,
  newSessionErrorMessage,
  NewSessionTimeoutError,
  withPhaseTimeout,
} from "./machine"

describe("new-session machine helpers", () => {
  test("defines explicit per-phase timeouts", () => {
    expect(NEW_SESSION_TIMEOUTS.sessionCreateMs).toBe(30_000)
    expect(NEW_SESSION_TIMEOUTS.mcpPrepareMs).toBe(120_000)
    expect(NEW_SESSION_TIMEOUTS.worktreeCreateMs).toBe(660_000)
  })

  test("resolves fast promises cleanly before timeout", async () => {
    let timedOut = false
    const result = await withPhaseTimeout(
      Promise.resolve("ok"),
      100,
      "creating_session",
      () => {
        timedOut = true
      },
    )
    expect(result).toBe("ok")
    expect(timedOut).toBe(false)
  })

  test("rejects with NewSessionTimeoutError and invokes onTimeout callback when expired", async () => {
    let timedOut = false
    const never = new Promise<string>(() => {})
    await expect(
      withPhaseTimeout(never, 15, "preparing_mcp", () => {
        timedOut = true
      }),
    ).rejects.toBeInstanceOf(NewSessionTimeoutError)
    expect(timedOut).toBe(true)
  })

  test("extracts error messages from Error instances and nested data envelopes", () => {
    expect(newSessionErrorMessage(new Error("boom"), "fallback")).toBe("boom")
    expect(newSessionErrorMessage({ data: { message: "nested" } }, "fallback")).toBe("nested")
    expect(newSessionErrorMessage(null, "fallback")).toBe("fallback")
  })

  test("formats copyable prompt payload with error text", () => {
    expect(copyablePromptText("hello world", "timeout")).toBe("hello world\n\n---\ntimeout")
    expect(copyablePromptText("   ", "timeout")).toBe("timeout")
  })
})
