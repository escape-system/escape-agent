import type { SessionInfo, SessionMessageInfo, ShellInfo } from "@escape/client/promise"
import { describe, expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createSessionBackground } from "./background"
import { resyncWaits, type WaitInfo } from "./waits"

function session(id: string, overrides: Partial<SessionInfo> = {}): SessionInfo {
  return {
    id,
    projectID: "prj_1",
    location: { directory: "/repo" },
    title: id,
    version: "1",
    time: { created: 10, updated: 20, busy: 10, idle: 20 },
    outcome: "succeeded",
    ...overrides,
  } as SessionInfo
}

function backgroundSubagentMessage(partID: string, childID: string, description = "Class A organizer"): SessionMessageInfo {
  return {
    id: `msg_${partID}`,
    sessionID: "ses_root",
    type: "assistant",
    time: { created: 10, completed: 12 },
    content: [
      {
        id: partID,
        type: "tool",
        name: "subagent",
        time: { created: 10, ran: 11, completed: 12 },
        state: {
          status: "completed",
          input: { agent: "organizer", description, prompt: "do work", background: true },
          content: [],
          metadata: { sessionID: childID, status: "running", waitID: "wait_1" },
        },
      },
    ],
  } as unknown as SessionMessageInfo
}

function backgroundShellMessage(partID: string, shellID: string, command = "cargo test"): SessionMessageInfo {
  return {
    id: `msg_${partID}`,
    sessionID: "ses_root",
    type: "assistant",
    time: { created: 10, completed: 12 },
    content: [
      {
        id: partID,
        type: "tool",
        name: "shell",
        time: { created: 10, ran: 11, completed: 12 },
        state: {
          status: "completed",
          input: { command },
          content: [],
          metadata: { shellID, status: "running" },
        },
      },
    ],
  } as unknown as SessionMessageInfo
}

function shellInfo(id: string, status: ShellInfo["status"]): ShellInfo {
  return {
    id,
    command: "cargo test",
    status,
    metadata: { sessionID: "ses_root" },
    location: { directory: "/repo" },
    time: { started: 10 },
  } as unknown as ShellInfo
}

function detachedWait(overrides: Partial<WaitInfo> = {}): WaitInfo {
  return {
    id: "wait_1",
    sessionID: "ses_root",
    toolCallID: "call_org",
    kind: "subagent",
    targetID: "ses_org",
    canBackground: false,
    status: "detached",
    created: 10,
    detached: 10,
    ...overrides,
  }
}

describe("createSessionBackground durable metadata fallback", () => {
  test("does not resurrect a finished organizer or deleted child when waits is empty", () => {
    createRoot((dispose) => {
      const bg = createSessionBackground({
        sessionID: () => "ses_root",
        messages: () => [
          backgroundSubagentMessage("call_org", "ses_org"),
          backgroundSubagentMessage("call_gone", "ses_deleted", "Deleted child"),
        ],
        sessions: () => [
          session("ses_root"),
          session("ses_org", { metadata: { peerID: "ses_root" } }),
        ],
        status: () => "idle",
        shells: () => [],
        waits: () => [],
      })

      expect(bg.subagents()).toEqual([])
      expect(bg.tasks()).toEqual([])
      dispose()
    })
  })

  test("keeps a genuinely running peer organizer visible even when waits is empty after restart", () => {
    createRoot((dispose) => {
      const bg = createSessionBackground({
        sessionID: () => "ses_root",
        messages: () => [backgroundSubagentMessage("call_org", "ses_org")],
        sessions: () => [
          session("ses_root"),
          session("ses_org", {
            metadata: { peerID: "ses_root" },
            time: { created: 10, updated: 15, busy: 15 },
            outcome: undefined,
          }),
        ],
        status: (id) => (id === "ses_org" ? "running" : "idle"),
        shells: () => [],
        waits: () => [],
      })

      expect(bg.subagents().map((item) => item.id)).toEqual(["ses_org"])
      expect(bg.tasks().map((item) => item.id)).toEqual(["ses_org"])
      dispose()
    })
  })

  test("drops an idle organizer after SSE reconnect resync drops a missed detached wait", () => {
    createRoot((dispose) => {
      const afterReconnect = resyncWaits([detachedWait()], [], [])
      expect(afterReconnect).toEqual([])

      const bg = createSessionBackground({
        sessionID: () => "ses_root",
        messages: () => [backgroundSubagentMessage("call_org", "ses_org")],
        sessions: () => [
          session("ses_root"),
          session("ses_org", { metadata: { peerID: "ses_root" } }),
        ],
        status: () => "idle",
        shells: () => [],
        waits: () => afterReconnect,
      })

      expect(bg.subagents()).toEqual([])
      expect(bg.tasks()).toEqual([])
      dispose()
    })
  })

  test("keeps an active detached coordinator wait visible while Turn-2 waits on workers", () => {
    createRoot((dispose) => {
      const bg = createSessionBackground({
        sessionID: () => "ses_root",
        messages: () => [backgroundSubagentMessage("call_org", "ses_org")],
        sessions: () => [
          session("ses_root"),
          session("ses_org", { metadata: { peerID: "ses_root" } }),
        ],
        status: () => "idle",
        shells: () => [],
        waits: () => [detachedWait()],
      })

      expect(bg.subagents().map((item) => item.id)).toEqual(["ses_org"])
      dispose()
    })
  })

  test("does not resurrect finished or missing shells from stale tool metadata, but keeps running shells", () => {
    createRoot((dispose) => {
      const bg = createSessionBackground({
        sessionID: () => "ses_root",
        messages: () => [
          backgroundShellMessage("call_done", "sh_done", "echo done"),
          backgroundShellMessage("call_missing", "sh_missing", "echo gone"),
          backgroundShellMessage("call_live", "sh_live", "cargo test"),
        ],
        sessions: () => [session("ses_root")],
        status: () => "idle",
        shells: () => [shellInfo("sh_done", "exited"), shellInfo("sh_live", "running")],
        waits: () => [],
      })

      expect(bg.tasks().map((item) => item.id)).toEqual(["sh_live"])
      dispose()
    })
  })
})
