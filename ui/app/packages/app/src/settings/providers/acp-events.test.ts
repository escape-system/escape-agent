import { describe, expect, test } from "bun:test"
import type { ServerSDK } from "@/runtime/server/client"
import { acpSessionItems, attachAcpEventStream, clearAcpSessionStream } from "./acp-events"

describe("attachAcpEventStream", () => {
  test("reads data.failure.message on antigravity.acp.turn_failed with fallback to data.error", () => {
    let listener: ((event: unknown) => void) | undefined
    const sdk = {
      event: {
        listen(handler: (event: unknown) => void) {
          listener = handler
          return () => {
            listener = undefined
          }
        },
      },
    } as unknown as ServerSDK

    const invalidations: string[] = []
    const stop = attachAcpEventStream(sdk, {
      invalidateStatus: () => invalidations.push("status"),
      invalidateQuotas: () => invalidations.push("quotas"),
    })
    try {
      clearAcpSessionStream("ses_acp")
      listener?.({
        type: "antigravity.acp.turn_failed",
        data: { sessionID: "ses_acp", failure: { message: "quota exceeded" }, error: "ignored fallback" },
      })
      listener?.({
        type: "antigravity.acp.turn_failed",
        data: { sessionID: "ses_acp", error: "legacy error" },
      })
      listener?.({
        type: "antigravity.acp.turn_failed",
        data: { sessionID: "ses_acp" },
      })

      expect(acpSessionItems("ses_acp").map((item) => [item.kind, item.text])).toEqual([
        ["error", "quota exceeded"],
        ["error", "legacy error"],
        ["error", "Turn failed"],
      ])
      expect(invalidations).toEqual(["status", "status", "status"])
    } finally {
      clearAcpSessionStream("ses_acp")
      stop()
    }
  })
})
