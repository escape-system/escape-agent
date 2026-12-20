import { describe, expect, test } from "bun:test"
import type { SessionInfo, SessionMessageInfo } from "@escape/client/promise"
import { formatSessionExport, sessionExportFilename, type SessionExportPayload } from "./export"

const samplePayload: SessionExportPayload = {
  info: {
    id: "ses_123" as SessionInfo["id"],
    title: "Refactor Context UI",
    directory: "/root/escape-agent",
    agent: "engineer" as never,
    model: { providerID: "malibu" as never, id: "deepseek-v4.1-flash-1214" as never },
    time: { created: 1000, updated: 2000 },
  } as SessionInfo,
  messages: [
    {
      id: "msg_sys" as SessionMessageInfo["id"],
      type: "system",
      time: { created: 1000 },
      text: "System prompt body",
    } as SessionMessageInfo,
    {
      id: "msg_u1" as SessionMessageInfo["id"],
      type: "user",
      time: { created: 1100 },
      text: "Please inspect shot.png",
      files: [
        {
          name: "shot.png",
          mime: "image/png",
          data: "A".repeat(1000),
          source: { type: "inline" },
        },
      ],
    } as SessionMessageInfo,
    {
      id: "msg_a1" as SessionMessageInfo["id"],
      type: "assistant",
      time: { created: 1200, completed: 1500 },
      agent: "engineer" as never,
      model: { providerID: "malibu" as never, id: "deepseek-v4.1-flash-1214" as never },
      tokens: { input: 500, output: 100, reasoning: 300, cache: { read: 0, write: 0 } },
      cost: 0.01,
      content: [
        { type: "reasoning", text: "Deep internal chain of thought" },
        { type: "text", text: "Final answer text" },
        {
          type: "tool",
          id: "call_1",
          name: "shell",
          time: { created: 1250, completed: 1400 },
          state: {
            status: "completed",
            input: { command: "echo hi", note: "n".repeat(1200) },
            content: [{ type: "text", text: "o".repeat(2500) }],
          },
        },
      ],
    } as SessionMessageInfo,
  ],
}

describe("session export modes", () => {
  test("raw keeps original payload unchanged", () => {
    const out = formatSessionExport(samplePayload, "raw")
    expect(out).toBe(samplePayload)
    expect(sessionExportFilename(samplePayload.info, "raw")).toBe("refactor-context-ui.json")
  })

  test("clean strips metadata/blobs while preserving full semantic context and reasoning", () => {
    const out = formatSessionExport(samplePayload, "clean") as {
      mode: string
      messages: Array<Record<string, unknown>>
    }
    expect(out.mode).toBe("clean")
    expect(sessionExportFilename(samplePayload.info, "clean")).toBe("refactor-context-ui-clean.json")
    const serialized = JSON.stringify(out)
    expect(serialized).not.toContain("A".repeat(500))
    expect(serialized).not.toContain("\"tokens\"")
    expect(serialized).not.toContain("\"cost\"")
    const assistant = out.messages.find((m) => m.role === "assistant")!
    expect(assistant.reasoning).toBe("Deep internal chain of thought")
    expect(assistant.text).toBe("Final answer text")
    const tools = assistant.tools as Array<Record<string, unknown>>
    expect(String(tools[0].output)).toHaveLength(2500)
  })

  test("mid drops reasoning text and truncates large tool inputs/outputs", () => {
    const out = formatSessionExport(samplePayload, "mid") as {
      mode: string
      messages: Array<Record<string, unknown>>
    }
    expect(out.mode).toBe("mid")
    expect(sessionExportFilename(samplePayload.info, "mid")).toBe("refactor-context-ui-mid.json")
    const assistant = out.messages.find((m) => m.role === "assistant")!
    expect(assistant.reasoning).toBeUndefined()
    expect(assistant.reasoningChars).toBe("Deep internal chain of thought".length)
    const tools = assistant.tools as Array<Record<string, unknown>>
    expect(String(tools[0].output)).toContain("chars omitted")
    expect(String((tools[0].input as Record<string, unknown>).note)).toContain("chars omitted")
  })

  test("low keeps only messages, final answers, and one-line tool summaries", () => {
    const out = formatSessionExport(samplePayload, "low") as {
      mode: string
      messages: Array<Record<string, unknown>>
    }
    expect(out.mode).toBe("low")
    expect(sessionExportFilename(samplePayload.info, "low")).toBe("refactor-context-ui-low.json")
    expect(out.messages.find((m) => m.role === "system")).toBeUndefined()
    const assistant = out.messages.find((m) => m.role === "assistant")!
    expect(assistant.reasoning).toBeUndefined()
    expect(assistant.text).toBe("Final answer text")
    const tools = assistant.tools as Array<Record<string, unknown>>
    expect(tools[0]).toEqual({ tool: "shell", status: "completed", target: "echo hi" })
  })
})
