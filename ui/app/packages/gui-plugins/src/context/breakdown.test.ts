import { describe, expect, test } from "bun:test"
import type { SessionMessageInfo } from "@escape/client/promise"
import {
  binTimelinePoints,
  buildContextBreakdown,
  classifyToolCategory,
  formatCompactTokens,
  formatSharePercent,
  layoutTreemap,
  visibleContextMessages,
} from "./breakdown"

function assistantMsg(
  id: string,
  content: Extract<SessionMessageInfo, { type: "assistant" }>["content"],
  tokens?: { input: number; output: number; reasoning: number; cache: { read: number; write: number } },
): SessionMessageInfo {
  return {
    id: id as SessionMessageInfo["id"],
    type: "assistant",
    time: { created: 1_000 },
    agent: "engineer" as never,
    model: { providerID: "p" as never, id: "m" as never },
    content,
    tokens,
  }
}

describe("context breakdown", () => {
  test("classifies tools into matching categories", () => {
    expect(classifyToolCategory("read")).toBe("files")
    expect(classifyToolCategory("code_intel")).toBe("files")
    expect(classifyToolCategory("shell")).toBe("shell")
    expect(classifyToolCategory("job")).toBe("shell")
    expect(classifyToolCategory("execute")).toBe("codemode")
    expect(classifyToolCategory("subagent")).toBe("subagents")
    expect(classifyToolCategory("roster")).toBe("subagents")
    expect(classifyToolCategory("skill")).toBe("skills")
    expect(classifyToolCategory("mcp_github_search")).toBe("mcp")
    expect(classifyToolCategory("websearch")).toBe("tools")
  })

  test("slices visible context after newest completed compaction", () => {
    const messages: SessionMessageInfo[] = [
      assistantMsg("msg_old" as never, [{ type: "text", text: "a".repeat(2000) }]),
      {
        id: "msg_cmp" as never,
        type: "compaction",
        time: { created: 2_000 },
        status: "completed",
        reason: "auto",
        summary: "compacted",
      } as SessionMessageInfo,
      assistantMsg("msg_new" as never, [{ type: "text", text: "hello world" }]),
    ]
    const visible = visibleContextMessages(messages)
    expect(visible.map((m) => m.id)).toEqual(["msg_new" as never])
  })

  test("scales category estimates, flags overflow, computes codemode inputPct, and builds drilldown items", () => {
    const messages: SessionMessageInfo[] = [
      {
        id: "msg_sys" as never,
        type: "system",
        time: { created: 100 },
        text: "s".repeat(400),
      } as SessionMessageInfo,
      assistantMsg(
        "msg_a1" as never,
        [
          { type: "reasoning", text: "r".repeat(800) },
          {
            type: "tool",
            id: "call_1",
            name: "read",
            state: {
              status: "completed",
              input: { path: "src/main.rs" },
              content: [{ type: "text", text: "x".repeat(4000) }],
            },
            time: { created: 200, completed: 300 },
          },
          {
            type: "tool",
            id: "call_2",
            name: "execute",
            state: {
              status: "completed",
              input: { code: "print(1)" },
              content: [{ type: "text", text: "y".repeat(400) }],
            },
            time: { created: 300, completed: 400 },
          },
        ],
        { input: 10_000, output: 1_000, reasoning: 2_000, cache: { read: 187_000, write: 0 } },
      ),
    ]
    const result = buildContextBreakdown({
      messages,
      tokens: { input: 10_000, output: 1_000, reasoning: 2_000, cache: { read: 187_000, write: 0 } },
      limit: 200_000,
    })

    expect(result.total).toBe(200_000)
    expect(result.usagePct).toBe(100)
    expect(result.overflow).toBe(true)
    expect(result.cacheHitPct).toBeCloseTo((187_000 / 197_000) * 100, 2)
    expect(result.sessionRows.every((r) => r.tokens > 0)).toBe(true)
    const files = result.categories.find((c) => c.id === "files")!
    const reasoning = result.categories.find((c) => c.id === "reasoning")!
    const codemode = result.categories.find((c) => c.id === "codemode")!
    expect(files.tokens).toBeGreaterThan(reasoning.tokens)
    expect(files.items?.[0]?.label).toContain("src/main.rs")
    expect(codemode.inputPct).toBeGreaterThan(0)

    const bins = binTimelinePoints(result.timeline, result.smallSet, 24)
    expect(bins.length).toBe(1)
    expect(bins[0].isPeak).toBe(true)
  })

  test("treemap fills area without negative dimensions", () => {
    const tiles = layoutTreemap([
      {
        id: "files",
        group: "session",
        labelKey: "category.files",
        shortKey: "category.files",
        icon: "file-document",
        color: "#52b4c9",
        iconColor: "#8ed0df",
        bg: "",
        border: "",
        tokens: 183_000,
        percent: 67,
      },
      {
        id: "reasoning",
        group: "session",
        labelKey: "category.reasoning",
        shortKey: "category.reasoning",
        icon: "outline-brain",
        color: "#d6ad58",
        iconColor: "#e8ca86",
        bg: "",
        border: "",
        tokens: 49_000,
        percent: 18,
      },
      {
        id: "shell",
        group: "session",
        labelKey: "category.shell",
        shortKey: "category.shell",
        icon: "outline-console",
        color: "#3ec18d",
        iconColor: "#78d9b2",
        bg: "",
        border: "",
        tokens: 27_000,
        percent: 10,
      },
    ])
    expect(tiles.length).toBe(3)
    const area = tiles.reduce((sum, tile) => sum + tile.w * tile.h, 0)
    expect(area).toBeCloseTo(10_000, 1)
    for (const tile of tiles) {
      expect(tile.w).toBeGreaterThan(0)
      expect(tile.h).toBeGreaterThan(0)
    }
  })

  test("handles empty session safely", () => {
    const result = buildContextBreakdown({ messages: [], tokens: undefined, limit: undefined })
    expect(result.total).toBe(0)
    expect(result.usagePct).toBeNull()
    expect(result.overflow).toBe(false)
    expect(result.cacheHitPct).toBeNull()
    expect(result.treemap).toEqual([])
    expect(result.timeline).toEqual([])
  })

  test("formats compact tokens and share percents cleanly", () => {
    expect(formatCompactTokens(0)).toBe("0")
    expect(formatCompactTokens(679)).toBe("679")
    expect(formatCompactTokens(6_900)).toBe("6.9k")
    expect(formatCompactTokens(183_000)).toBe("183k")
    expect(formatCompactTokens(1_050_000)).toBe("1.05M")
    expect(formatSharePercent(0.05)).toBe("<0.1%")
    expect(formatSharePercent(0.2)).toBe("0.2%")
    expect(formatSharePercent(67.2)).toBe("67%")
  })
})
