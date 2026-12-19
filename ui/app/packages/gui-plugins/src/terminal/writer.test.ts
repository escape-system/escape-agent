import { describe, expect, test } from "bun:test"
import { terminalWriter } from "./writer"

const decode = (bytes: Uint8Array) => new TextDecoder().decode(bytes)

describe("terminalWriter", () => {
  test("final flush preserves output queued behind an in-flight write", () => {
    const scheduled: VoidFunction[] = []
    const completions: VoidFunction[] = []
    const events: string[] = []

    const writer = terminalWriter(
      (data, done) => {
        events.push(decode(data))
        if (done) completions.push(done)
      },
      (flush) => scheduled.push(flush),
    )

    writer.push("build started\r\n")
    scheduled.shift()?.()
    writer.push("\x1b[32mPASS\x1b[0m ")
    writer.push("session/history.test.ts\r\n")
    writer.flush(() => events.push("persist and dispose"))
    expect(events).toEqual(["build started\r\n"])
    completions.shift()?.()
    scheduled.shift()?.()
    expect(events).toEqual(["build started\r\n", "\x1b[32mPASS\x1b[0m session/history.test.ts\r\n"])
    completions.shift()?.()
    expect(events).toEqual([
      "build started\r\n",
      "\x1b[32mPASS\x1b[0m session/history.test.ts\r\n",
      "persist and dispose",
    ])
  })

  test("preserves split multi-byte UTF-8 braille sequences across binary chunks", () => {
    const scheduled: VoidFunction[] = []
    const out: Uint8Array[] = []
    const writer = terminalWriter(
      (data, done) => {
        out.push(data)
        done?.()
      },
      (flush) => scheduled.push(flush),
    )

    // ⣿ = 0xE2 0xA3 0xBF split across two binary frames
    writer.push(new Uint8Array([0xe2, 0xa3]))
    writer.push(new Uint8Array([0xbf]))
    scheduled.shift()?.()
    expect(decode(out[0]!)).toBe("⣿")
  })

  test("bounds queued bytes and reset discards stale backlog", () => {
    const scheduled: VoidFunction[] = []
    const out: string[] = []
    const writer = terminalWriter(
      (data, done) => {
        out.push(decode(data))
        done?.()
      },
      (flush) => scheduled.push(flush),
      10,
    )

    writer.push("123456")
    writer.push("789012")
    scheduled.shift()?.()
    expect(out).toEqual(["789012"])

    writer.push("stale")
    writer.reset()
    writer.flush()
    expect(out).toEqual(["789012"])
  })
})
