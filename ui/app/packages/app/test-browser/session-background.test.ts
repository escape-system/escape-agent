import { describe, expect, test } from "bun:test"
import type { SessionInfo, SessionMessageAssistantTool, ShellInfo } from "@escape/client/promise"
import { createRoot } from "solid-js"
import { createStore } from "solid-js/store"
import { createSessionBackground, requestSessionBackground } from "@/session/requests/background"
import type { WaitInfo } from "@/session/requests/waits"

const tool = (
  id: string,
  name: string,
  metadata: Record<string, string>,
  input: Record<string, string> = {},
  status: "completed" | "running" = "completed",
  time: SessionMessageAssistantTool["time"] = { created: 0 },
): SessionMessageAssistantTool => ({
  id,
  name,
  type: "tool",
  state:
    status === "running"
      ? { status, input, metadata }
      : { status, input, metadata, content: [{ type: "text", text: "backgrounded" }] },
  time,
})

const assistant = (id: string, content: SessionMessageAssistantTool[], completed?: number) => ({
  id,
  type: "assistant" as const,
  agent: "build",
  model: { id: "model", providerID: "provider" },
  content,
  time: { created: 0, completed },
})

const session = (id: string, parentID = "root", created = 0): SessionInfo => ({
  id,
  title: id,
  parentID,
  projectID: "project",
  location: { directory: "/project" },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created, updated: 0 },
})

const shell = (id: string, command: string): ShellInfo => ({
  id,
  command,
  status: "running",
  cwd: "/project",
  shell: "sh",
  file: "output",
  metadata: { sessionID: "root" },
  time: { started: 0 },
})

const notification = (id: string, metadata: Record<string, string>) => ({
  id,
  type: "synthetic" as const,
  text: "complete",
  metadata,
  time: { created: 0 },
})

describe("createSessionBackground", () => {
  test("counts a subagent from its session status, whatever its call or completion notices say", () => {
    createRoot((dispose) => {
      const [store, setStore] = createStore<{ status: Record<string, "idle" | "running"> }>({
        status: { stuck: "idle", noticed: "running" },
      })

      const background = createSessionBackground({
        sessionID: () => "root",
        messages: () => [
          // A background call stays "running" when no completion notice ever arrives for it.
          assistant("stuck-launch", [
            tool("stuck-part", "subagent", { status: "running", sessionID: "stuck" }, { description: "Stuck" }),
          ]),
          // An old notice for a child says nothing about its later run.
          notification("noticed-done", { source: "subagent", childID: "noticed" }),
          assistant("noticed-launch", [
            tool("noticed-part", "subagent", { status: "running", sessionID: "noticed" }, { description: "Again" }),
          ]),
          // History alone no longer counts a shell either.
          assistant("shell-launch", [tool("shell-part", "shell", { status: "running", shellID: "gone" })]),
        ],
        sessions: () => [session("stuck"), session("noticed")],
        status: (id) => store.status[id] ?? "idle",
        shells: () => [],
      })

      expect(background.tasks().map((task) => [task.id, task.label])).toEqual([["noticed", "Again"]])
      setStore("status", "stuck", "running")
      expect(background.tasks().map((task) => task.id)).toEqual(["stuck", "noticed"])
      setStore("status", { stuck: "idle", noticed: "idle" })
      expect(background.tasks()).toEqual([])
      expect(background.subagents()).toEqual([])
      dispose()
    })
  })

  test("counts every running descendant, as the TUI's family does, and nothing outside it", () => {
    createRoot((dispose) => {
      const background = createSessionBackground({
        sessionID: () => "root",
        messages: () => [],
        sessions: () => [
          session("child"),
          session("grandchild", "child"),
          session("other-child", "other"),
        ],
        status: () => "running",
        shells: () => [],
      })

      expect(background.subagents().map((task) => task.id)).toEqual(["child", "grandchild"])
      dispose()
    })
  })

  test("shows a blocking call until its child session is known, then follows the child's status", () => {
    createRoot((dispose) => {
      const [store, setStore] = createStore<{
        messages: ReturnType<typeof assistant>[]
        sessions: SessionInfo[]
        status: Record<string, "idle" | "running">
      }>({
        messages: [
          assistant("current", [
            tool("call", "subagent", {}, { description: "Inspect", agent: "explore" }, "running", {
              created: 5,
              ran: 6,
            }),
          ]),
        ],
        sessions: [],
        status: {},
      })

      const background = createSessionBackground({
        sessionID: () => "root",
        messages: () => store.messages,
        sessions: () => store.sessions,
        status: (id) => store.status[id] ?? "idle",
        shells: () => [],
      })

      const pending = {
        id: "call",
        type: "subagent",
        sessionID: undefined,
        partID: "call",
        label: "Inspect",
        agent: "explore",
        started: 6,
      }
      expect(background.subagents()).toEqual([pending])
      setStore("messages", 0, "content", 0, "state", "metadata", { sessionID: "child" })
      expect(background.subagents()).toEqual([{ ...pending, id: "child", sessionID: "child" }])
      setStore("sessions", [session("child")])
      expect(background.subagents()).toEqual([])
      setStore("status", "child", "running")
      expect(background.subagents()).toEqual([{ ...pending, id: "child", sessionID: "child" }])
      // Blocking work is not background work.
      expect(background.tasks()).toEqual([])
      setStore("messages", 0, "time", "completed", 7)
      expect(background.blocking()).toEqual([])
      expect(background.tasks()).toEqual([{ ...pending, id: "child", sessionID: "child", partID: undefined }])
      dispose()
    })
  })

  test("joins live tasks while idle without rescanning history, then switches sessions", () => {
    createRoot((dispose) => {
      const [store, setStore] = createStore<{
        id: string | undefined
        messages: ReturnType<typeof assistant>[]
        sessions: SessionInfo[]
        status: Record<string, "idle" | "running">
        shells: ShellInfo[]
      }>({
        id: "root",
        messages: [assistant("assistant", [tool("child-part", "subagent", { status: "running", sessionID: "child" })])],
        sessions: [session("live-child", "root", 40), session("child", "root", 10)],
        status: { root: "idle", child: "idle", "live-child": "idle" },
        shells: [{ ...shell("shell", "command"), status: "exited" }],
      })

      let scans = 0

      const background = createSessionBackground({
        sessionID: () => store.id,
        messages: (id) => {
          scans += 1

          return id === "root" ? store.messages : []
        },
        sessions: () => store.sessions,
        status: (id) => store.status[id],
        shells: () => store.shells,
      })

      const blocking = background.blocking()
      expect(background.tasks()).toEqual([])

      setStore("status", { child: "running", "live-child": "running" })
      setStore("shells", 0, "status", "running")
      setStore("sessions", 1, "title", "renamed")
      setStore("shells", 0, "command", "updated command")
      const live = background.tasks()
      expect(live).toEqual([
        {
          id: "live-child",
          type: "subagent",
          sessionID: "live-child",
          partID: undefined,
          label: "live-child",
          started: 40,
        },
        { id: "child", type: "subagent", sessionID: "child", partID: undefined, label: "renamed", started: 0 },
        { id: "shell", type: "shell", label: "updated command", started: 0 },
      ])
      expect(background.blocking()).toBe(blocking)
      expect(scans).toBe(1)

      setStore("id", "other")
      expect(background.tasks()).toEqual([])
      setStore("id", "root")
      expect(background.tasks()).toEqual(live)
      setStore("status", { child: "idle", "live-child": "idle" })
      setStore("shells", 0, "status", "exited")
      expect(background.tasks()).toEqual([])
      expect(scans).toBe(3)
      setStore("id", undefined)
      expect(background.tasks()).toEqual([])
      dispose()
    })
  })

  test("keeps blocking shells out of background tasks", () => {
    createRoot((dispose) => {
      const background = createSessionBackground({
        sessionID: () => "root",
        messages: () => [
          assistant("current", [
            tool("shell-part", "shell", {}, { command: "build" }, "running", { created: 30, ran: 31 }),
          ]),
        ],
        sessions: () => [],
        status: () => "idle",
        shells: () => [shell("build", "build"), { ...shell("serve", "serve"), time: { started: 50 } }],
      })

      expect(background.blocking()).toEqual([
        { type: "shell", partID: "shell-part", id: undefined, label: "build", agent: undefined, started: 31 },
      ])
      expect(background.tasks()).toEqual([{ id: "serve", type: "shell", label: "serve", started: 50 }])
      dispose()
    })
  })
})

const wait = (overrides: Partial<WaitInfo> & { id: string }): WaitInfo => ({
  sessionID: "root",
  toolCallID: `call_${overrides.id}`,
  kind: "shell",
  targetID: `job_${overrides.id}`,
  canBackground: true,
  status: "foreground",
  created: 100,
  ...overrides,
})

describe("server waits as background truth", () => {
  test("derives blocking waits, detached tasks, and canBackground from the server registry", () => {
    createRoot((dispose) => {
      const background = createSessionBackground({
        sessionID: () => "root",
        messages: () => [
          assistant("current", [
            tool("call_shell", "shell", { status: "running" }, { command: "cargo test" }, "running"),
            tool(
              "call_agent",
              "subagent",
              { status: "running", sessionID: "child" },
              { description: "Inspect", agent: "explore" },
              "running",
            ),
            tool(
              "call_detached_agent",
              "subagent",
              { status: "running", sessionID: "child_bg" },
              { description: "Background", agent: "explore" },
              "completed",
            ),
            tool("call_detached_shell", "shell", { status: "running", job: "job_bg" }, { command: "sleep 10" }, "completed"),
          ]),
        ],
        sessions: () => [session("child"), session("child_bg")],
        status: (id) => (id === "child" || id === "child_bg" ? "running" : "idle"),
        shells: () => [],
        waits: () => [
          wait({ id: "wait_shell", toolCallID: "call_shell", kind: "shell", targetID: "job_1", created: 50 }),
          wait({ id: "wait_agent", toolCallID: "call_agent", kind: "subagent", targetID: "child", created: 60 }),
          wait({
            id: "wait_detached_agent",
            toolCallID: "call_detached_agent",
            kind: "subagent",
            targetID: "child_bg",
            status: "detached",
            canBackground: false,
            created: 80,
          }),
          wait({
            id: "wait_detached_shell",
            toolCallID: "call_detached_shell",
            kind: "shell",
            targetID: "job_bg",
            status: "detached",
            canBackground: false,
            created: 90,
          }),
          wait({
            id: "wait_other_session",
            sessionID: "ses_other",
            toolCallID: "call_other",
            status: "foreground",
            created: 40,
          }),
        ],
      })

      expect(background.blocking()).toEqual([
        {
          type: "shell",
          partID: "call_shell",
          id: "job_1",
          label: "cargo test",
          agent: undefined,
          started: 50,
          canBackground: true,
        },
        {
          type: "subagent",
          partID: "call_agent",
          id: "child",
          label: "Inspect",
          agent: "explore",
          started: 60,
          canBackground: true,
        },
      ])
      expect(background.canBackground()).toBe(true)
      expect(background.subagents().map((item) => [item.id, item.partID])).toEqual([
        ["child", "call_agent"],
        ["child_bg", undefined],
      ])
      expect(background.tasks()).toEqual([
        {
          id: "child_bg",
          type: "subagent",
          sessionID: "child_bg",
          partID: undefined,
          label: "Background",
          agent: "explore",
          started: 80,
        },
        { id: "job_bg", type: "shell", label: "sleep 10", started: 90 },
      ])
      dispose()
    })
  })

  test("enables background only when a foreground wait for this session can detach", () => {
    createRoot((dispose) => {
      const [store, setStore] = createStore<{ waits: WaitInfo[] }>({
        waits: [wait({ id: "wait_1", sessionID: "ses_a", canBackground: false })],
      })
      const background = createSessionBackground({
        sessionID: () => "ses_a",
        messages: () => [],
        sessions: () => [],
        status: () => "idle",
        shells: () => [],
        waits: () => store.waits,
      })

      expect(background.blocking()).toHaveLength(1)
      expect(background.blocking()[0]).toMatchObject({ type: "shell", canBackground: false })
      expect(background.canBackground()).toBe(false)

      // Another session's backgroundable wait never enables this session's controls or blocks it.
      setStore("waits", [wait({ id: "wait_other", sessionID: "ses_other", canBackground: true })])
      expect(background.blocking()).toEqual([])
      expect(background.canBackground()).toBe(false)

      // Detached and other-kind waits do not make the foreground button movable.
      setStore("waits", [
        wait({ id: "wait_detached", sessionID: "ses_a", status: "detached", canBackground: true }),
        wait({ id: "wait_other_kind", sessionID: "ses_a", kind: "other", canBackground: false }),
      ])
      expect(background.blocking()).toHaveLength(1)
      expect(background.blocking()[0]).toMatchObject({ type: "other", canBackground: false })
      expect(background.canBackground()).toBe(false)
      expect(background.tasks()).toEqual([
        { id: "job_wait_detached", type: "shell", label: "job_wait_detached", started: 100 },
      ])

      setStore("waits", [wait({ id: "wait_movable", sessionID: "ses_a", kind: "subagent", targetID: "child", canBackground: true })])
      expect(background.canBackground()).toBe(true)
      dispose()
    })
  })

  test("falls back to durable tool-part metadata only for tool calls with no wait entry", () => {
    createRoot((dispose) => {
      const initial: WaitInfo[] = [
        wait({
          id: "wait_registered",
          sessionID: "root",
          toolCallID: "call_registered",
          kind: "shell",
          targetID: "job_registered",
          status: "detached",
          created: 30,
        }),
      ]
      const [store, setStore] = createStore<{ waits: WaitInfo[]; childStatus: "running" | "idle"; shells: ShellInfo[] }>({
        waits: initial,
        childStatus: "running",
        shells: [shell("job_bg", "long build"), shell("job_registered", "registered")],
      })
      const background = createSessionBackground({
        sessionID: () => "root",
        messages: () => [
          assistant("current", [
            tool("call_job_bg", "shell", { job: "job_bg", status: "running" }, { command: "long build" }, "completed", {
              created: 5,
              ran: 10,
            }),
            tool(
              "call_child_bg",
              "subagent",
              { sessionID: "child_bg", status: "running" },
              { description: "Research", agent: "explore" },
              "completed",
              { created: 6, ran: 20 },
            ),
            tool(
              "call_registered",
              "shell",
              { job: "job_registered", status: "running" },
              { command: "registered" },
              "running",
            ),
            tool("call_done", "shell", { job: "job_done", status: "completed" }, { command: "finished" }, "completed"),
            tool(
              "call_no_status",
              "subagent",
              { sessionID: "child_nostatus" },
              { description: "No status" },
              "completed",
            ),
          ]),
        ],
        sessions: () => [session("child_bg", "root")],
        status: (id) => (id === "child_bg" ? store.childStatus : "idle"),
        shells: () => store.shells,
        waits: () => store.waits,
      })

      expect(background.tasks()).toEqual([
        {
          id: "child_bg",
          type: "subagent",
          sessionID: "child_bg",
          partID: undefined,
          label: "Research",
          agent: "explore",
          started: 20,
        },
        { id: "job_registered", type: "shell", label: "registered", started: 30 },
        { id: "job_bg", type: "shell", label: "long build", started: 10 },
      ])

      // Once the registry knows those calls (even as terminal entries), stale metadata never resurrects them.
      setStore("childStatus", "idle")
      setStore("shells", [shell("job_registered", "registered")])
      setStore("waits", [
        ...initial,
        wait({
          id: "wait_job_bg",
          sessionID: "root",
          toolCallID: "call_job_bg",
          kind: "shell",
          targetID: "job_bg",
          status: "completed",
          settled: 15,
        }),
        wait({
          id: "wait_child_bg",
          sessionID: "root",
          toolCallID: "call_child_bg",
          kind: "subagent",
          targetID: "child_bg",
          status: "completed",
          settled: 25,
        }),
      ])
      expect(background.tasks()).toEqual([{ id: "job_registered", type: "shell", label: "registered", started: 30 }])

      // A restart with an empty registry uses the same durable fallback for live work only.
      setStore("childStatus", "running")
      setStore("shells", [shell("job_bg", "long build"), shell("job_registered", "registered")])
      setStore("waits", [])
      expect(background.tasks().map((task) => task.id)).toEqual(["child_bg", "job_bg", "job_registered"])
      dispose()
    })
  })

  test("turns running child sessions with no foreground wait into tasks", () => {
    createRoot((dispose) => {
      const [store, setStore] = createStore<{ waits: WaitInfo[] }>({
        waits: [
          wait({
            id: "wait_blocking",
            sessionID: "root",
            toolCallID: "call_blocking",
            kind: "subagent",
            targetID: "blocking",
          }),
        ],
      })
      const background = createSessionBackground({
        sessionID: () => "root",
        messages: () => [
          assistant(
            "current",
            [
              tool(
                "call_blocking",
                "subagent",
                { status: "running", sessionID: "blocking" },
                { description: "Blocking", agent: "explore" },
                "running",
              ),
            ],
            undefined,
          ),
        ],
        sessions: () => [session("blocking"), session("free", "root", 20), session("grandchild", "free", 30)],
        status: () => "running",
        shells: () => [],
        waits: () => store.waits,
      })

      expect(background.tasks().map((task) => [task.id, task.label])).toEqual([
        ["free", "free"],
        ["grandchild", "grandchild"],
      ])
      expect(background.subagents().map((item) => [item.id, item.partID])).toEqual([
        ["blocking", "call_blocking"],
        ["free", undefined],
        ["grandchild", undefined],
      ])

      // A detached wait for a running child replaces the session-derived entry without duplicating it.
      setStore("waits", [
        ...store.waits,
        wait({
          id: "wait_free",
          sessionID: "root",
          toolCallID: "call_free",
          kind: "subagent",
          targetID: "free",
          status: "detached",
          canBackground: false,
          created: 70,
        }),
      ])
      expect(background.tasks().map((task) => task.id)).toEqual(["free", "grandchild"])
      expect(background.tasks()[0]).toMatchObject({ label: "free", started: 70 })
      dispose()
    })
  })

  test("keeps message-history blocking only when the waits route is unavailable", () => {
    createRoot((dispose) => {
      const background = createSessionBackground({
        sessionID: () => "root",
        messages: () => [
          assistant("current", [
            tool("shell-part", "shell", {}, { command: "legacy build" }, "running", { created: 30, ran: 31 }),
          ]),
        ],
        sessions: () => [],
        status: () => "idle",
        shells: () => [],
        waits: () => undefined,
      })

      expect(background.blocking()).toEqual([
        {
          type: "shell",
          partID: "shell-part",
          id: undefined,
          label: "legacy build",
          agent: undefined,
          started: 31,
        },
      ])
      expect(background.canBackground()).toBe(true)
      dispose()
    })
  })

  test("requests background for any session and reports failures without changing state", async () => {
    const moves: string[] = []
    const errors: unknown[] = []

    expect(
      await requestSessionBackground({
        sessionID: "ses_child",
        request: async (sessionID) => {
          moves.push(sessionID)
        },
        onError: (error) => errors.push(error),
      }),
    ).toBe(true)
    expect(moves).toEqual(["ses_child"])
    expect(errors).toEqual([])

    const failure = new Error("runtime unavailable")
    expect(
      await requestSessionBackground({
        sessionID: "ses_child",
        request: async () => {
          throw failure
        },
        onError: (error) => errors.push(error),
      }),
    ).toBe(false)
    expect(errors).toEqual([failure])

    expect(await requestSessionBackground({ sessionID: undefined, request: async () => undefined })).toBe(false)
  })
})
