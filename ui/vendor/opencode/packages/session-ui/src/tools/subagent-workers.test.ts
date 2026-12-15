import { describe, expect, test } from "bun:test"
import type { SessionMessageInfo } from "@opencode/client/promise"
import { resolveTaskSessionID, selectAttachedSubagents, selectCoordinatedWorkers, workerShortModel } from "./subagent-workers"
import type { SessionSummary } from "../context"

const baseTime = { created: 1_000, updated: 1_000 }

describe("selectCoordinatedWorkers", () => {
  test("returns workers attached to parentID for coordinatorID in creation order", () => {
    const sessions: SessionSummary[] = [
      { id: "ses_org", title: "Organizer", time: { created: 900, updated: 900 }, metadata: { peerID: "ses_root" } },
      {
        id: "ses_w2",
        parentID: "ses_root",
        title: "W2",
        agent: "general",
        model: { id: "antigravity-gemini-4-hydrogen", providerID: "google" },
        metadata: { coordinatorID: "ses_org" },
        time: { created: 1_200, updated: 1_200 },
      },
      {
        id: "ses_w1",
        parentID: "ses_root",
        title: "W1",
        agent: "explore",
        model: { id: "deepseek/deepseek-v4.1-flash", providerID: "nous" },
        metadata: { coordinatorID: "ses_org" },
        time: { created: 1_100, updated: 1_100 },
      },
      {
        id: "ses_other",
        parentID: "ses_root",
        title: "Direct",
        metadata: { coordinatorID: "ses_other_coord" },
        time: { created: 1_150, updated: 1_150 },
      },
      {
        id: "ses_unrelated_parent",
        parentID: "ses_else",
        title: "Elsewhere",
        metadata: { coordinatorID: "ses_org" },
        time: { created: 1_050, updated: 1_050 },
      },
    ]

    expect(selectCoordinatedWorkers(sessions, "ses_root", "ses_org").map((s) => s.id)).toEqual(["ses_w1", "ses_w2"])
    expect(selectCoordinatedWorkers(sessions, "ses_org", "ses_org")).toEqual([])
    expect(selectCoordinatedWorkers(sessions, undefined, "ses_org")).toEqual([])
    expect(selectCoordinatedWorkers(sessions, "ses_root", undefined)).toEqual([])
    expect(baseTime.created).toBe(1_000)
  })

  test("formats short model names without provider prefix or antigravity- marker", () => {
    expect(workerShortModel({ id: "antigravity-gemini-4-hydrogen", providerID: "google" })).toBe("gemini-4-hydrogen")
    expect(workerShortModel({ id: "deepseek/deepseek-v4-pro", providerID: "nous" })).toBe("deepseek-v4-pro")
    expect(workerShortModel({ id: "deepseek-v4.1-flash", providerID: "opencode-go" })).toBe("deepseek-v4.1-flash")
    expect(workerShortModel(undefined)).toBeUndefined()
  })

  test("resolves peer coordinator session ids when parentID matches metadata.peerID", () => {
    const sessions: SessionSummary[] = [
      { id: "ses_org", title: "Verify yimalloc audit claims", time: { created: 900, updated: 900 }, metadata: { peerID: "ses_root" } },
      { id: "ses_child", parentID: "ses_root", title: "Explore codebase", time: { created: 950, updated: 950 } },
    ]

    expect(resolveTaskSessionID("Verify yimalloc", "ses_root", sessions)).toBe("ses_org")
    expect(resolveTaskSessionID("Explore", "ses_root", sessions)).toBe("ses_child")
    expect(resolveTaskSessionID("Verify", "ses_other", sessions)).toBeUndefined()
    expect(resolveTaskSessionID(undefined, "ses_root", sessions)).toBeUndefined()
    expect(resolveTaskSessionID("   ", "ses_root", sessions)).toBeUndefined()
  })

  test("selectAttachedSubagents returns coordinator-attached children missing an inline tool call", () => {
    const sessions: SessionSummary[] = [
      { id: "ses_direct", parentID: "ses_root", title: "Direct", time: { created: 100, updated: 100 } },
      {
        id: "ses_tool_backed",
        parentID: "ses_root",
        title: "Already has tool part",
        metadata: { coordinatorID: "ses_org" },
        time: { created: 200, updated: 200 },
      },
      {
        id: "ses_w2",
        parentID: "ses_root",
        title: "W2",
        metadata: { coordinatorID: "ses_org" },
        time: { created: 400, updated: 400 },
      },
      {
        id: "ses_w1",
        parentID: "ses_root",
        title: "W1",
        metadata: { coordinatorID: "ses_org" },
        time: { created: 300, updated: 300 },
      },
      {
        id: "ses_archived",
        parentID: "ses_root",
        title: "Old",
        metadata: { coordinatorID: "ses_org" },
        time: { created: 250, updated: 250, archived: 999 },
      } as SessionSummary,
    ]
    const messages = [
      {
        id: "msg_a",
        type: "assistant",
        agent: "engineer",
        model: { id: "m", providerID: "p" },
        content: [
          {
            id: "call_1",
            type: "tool",
            name: "subagent",
            state: { status: "completed", input: {}, content: [{ type: "text", text: "ok" }], metadata: { sessionID: "ses_tool_backed" } },
            time: { created: 100 },
          },
        ],
        time: { created: 100, completed: 101 },
      },
    ] satisfies SessionMessageInfo[]

    expect(selectAttachedSubagents(sessions, "ses_root", messages).map((s) => s.id)).toEqual(["ses_w1", "ses_w2"])
  })
})

