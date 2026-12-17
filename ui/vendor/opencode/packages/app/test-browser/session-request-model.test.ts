import { describe, expect, mock, test } from "bun:test"
import { createRoot } from "solid-js"
import type { WaitInfo } from "@/session/requests/waits"

type RawEvent = { type: string; data?: unknown }
type Handler = (event: RawEvent) => void

type SessionFixture = {
  id: string
  parentID?: string
  title: string
  projectID: string
  location: { directory: string }
  cost: number
  tokens: { input: number; output: number; reasoning: number; cache: { read: number; write: number } }
  time: { created: number; updated: number }
}

const child: SessionFixture = {
  id: "ses_child",
  parentID: "ses_root",
  title: "Child",
  projectID: "project",
  location: { directory: "/repo" },
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  time: { created: 1, updated: 1 },
}

const toolPart = (id: string, name: string, metadata: Record<string, string>, input: Record<string, string>) => ({
  id,
  name,
  type: "tool" as const,
  state: { status: "running" as const, input, metadata },
  time: { created: 10, ran: 11 },
})

const message = (parts: ReturnType<typeof toolPart>[]) => ({
  id: "msg_assistant",
  type: "assistant" as const,
  agent: "engineer",
  model: { id: "model", providerID: "provider" },
  content: parts,
  time: { created: 1 },
})

const wait = (id: string, overrides: Partial<WaitInfo> = {}): WaitInfo => ({
  id,
  sessionID: "ses_child",
  toolCallID: `call_${id}`,
  kind: "shell",
  targetID: `job_${id}`,
  canBackground: true,
  status: "foreground",
  created: 50,
  ...overrides,
})

let active: {
  params: { id: string | undefined }
  sessions: SessionFixture[]
  status: Record<string, "idle" | "running">
  messages: Record<string, unknown[]>
  handlers: Set<Handler>
  backgroundCalls: string[]
  backgroundError?: Error
  toasts: unknown[]
  fetch: typeof globalThis.fetch
}

const reset = (input: { waits?: WaitInfo[]; messages?: Record<string, unknown[]>; fetch?: typeof globalThis.fetch } = {}) => {
  const waits = input.waits ?? []
  active = {
    params: { id: "ses_child" },
    sessions: [child],
    status: { ses_child: "running" },
    messages: input.messages ?? { ses_child: [message([toolPart("call_wait_1", "shell", { status: "running", job: "job_wait_1" }, { command: "cargo test" })])] },
    handlers: new Set<Handler>(),
    backgroundCalls: [],
    toasts: [],
    fetch:
      input.fetch ??
      ((async () => Response.json({ waits })) as unknown as typeof globalThis.fetch),
  }
}

const emit = (event: RawEvent) => {
  for (const handler of [...active.handlers]) handler(event)
}

mock.module("@/runtime/server/client", () => ({
  useServerSDK: () => ({
    scope: "local",
    url: "http://server.test",
    http: { url: "http://server.test", password: "secret" },
    connection: { status: () => "connected" },
    event: {
      listen(handler: Handler) {
        active.handlers.add(handler)
        return () => active.handlers.delete(handler)
      },
    },
    api: {
      session: {
        background: async (input: { sessionID: string }) => {
          active.backgroundCalls.push(input.sessionID)
          if (active.backgroundError) throw active.backgroundError
        },
      },
      permission: { reply: async () => undefined },
      websearch: { providers: async () => ({ data: [] }) },
    },
  }),
}))

mock.module("@/runtime/server/current", () => ({
  useData: () => ({
    shell: { sync: async () => undefined, list: () => [] },
    session: {
      list: () => active.sessions,
      get: (id: string) => active.sessions.find((item) => item.id === id),
      status: (id: string) => active.status[id] ?? "idle",
      message: { list: (id: string) => active.messages[id] ?? [] },
      permission: { sync: async () => undefined, list: () => [] },
      form: { sync: async () => undefined, list: () => [] },
    },
  }),
}))

mock.module("@solidjs/router", () => ({ useParams: () => active.params }))
mock.module("@/workspaces/location", () => ({ useWorkspaceLocation: () => () => ({ directory: "/repo" }) }))
mock.module("@/settings/model", () => ({
  projectSettingsKey: () => "project-key",
  useSettings: () => ({ permissions: { autoApproves: () => false } }),
}))
mock.module("@/runtime/i18n/language", () => ({ useLanguage: () => ({ t: (key: string) => key }) }))
mock.module("@/runtime/platform/platform", () => ({ usePlatform: () => ({ fetch: (input: RequestInfo | URL, init?: RequestInit) => active.fetch(input, init) }) }))
mock.module("@/shell/notifications/toast", () => ({ showToast: (options: unknown) => active.toasts.push(options) }))

const { createSessionRequestModel } = await import("@/session/requests/model")

const tick = () => new Promise((resolve) => setTimeout(resolve, 0))

describe("session request model background", () => {
  test("drives child/worker sessions from server waits, posts detach for them, and toasts failed moves without optimistic state", async () => {
    reset({ waits: [wait("wait_1")] })
    const root = createRoot((dispose) => ({ ...createSessionRequestModel(), dispose }))
    try {
      await tick()
      expect(root.background.blocking()).toHaveLength(1)
      expect(root.background.blocking()[0]).toMatchObject({ type: "shell", partID: "call_wait_1", id: "job_wait_1" })
      expect(root.background.blocking()[0]?.started).toBe(50)
      expect(root.background.canBackground()).toBe(true)

      await root.background.move()
      expect(active.backgroundCalls).toEqual(["ses_child"])
      // No optimistic mutation: the foreground wait still blocks until the server reports the transition.
      expect(root.background.blocking()).toHaveLength(1)

      emit({
        type: "session.wait.updated",
        data: { sessionID: "ses_child", wait: wait("wait_1", { status: "detached", detached: 60, canBackground: false }) },
      })
      expect(root.background.blocking()).toEqual([])
      expect(root.background.canBackground()).toBe(false)
      expect(root.background.tasks()).toEqual([{ id: "job_wait_1", type: "shell", label: "cargo test", started: 50 }])

      active.backgroundError = new Error("runtime unavailable")
      await root.background.move()
      expect(active.backgroundCalls).toEqual(["ses_child", "ses_child"])
      expect(active.toasts).toEqual([
        { title: "common.requestFailed", description: "runtime unavailable" },
      ])
      expect(root.background.tasks()).toHaveLength(1)
    } finally {
      root.dispose()
    }
  })

  test("falls back to message scanning only when the waits route is unavailable", async () => {
    reset({
      fetch: (async () =>
        Response.json(
          { _tag: "NotFoundError", message: "Route not found: /api/session/ses_child/waits" },
          { status: 404 },
        )) as unknown as typeof globalThis.fetch,
      messages: {
        ses_child: [
          message([
            toolPart("call_legacy", "shell", { shellID: "shell_legacy", status: "running" }, { command: "legacy build" }),
          ]),
        ],
      },
    })
    const root = createRoot((dispose) => ({ ...createSessionRequestModel(), dispose }))
    try {
      await tick()
      expect(root.background.blocking()).toEqual([
        {
          type: "shell",
          partID: "call_legacy",
          id: "shell_legacy",
          label: "legacy build",
          agent: undefined,
          started: 11,
        },
      ])
      expect(root.background.canBackground()).toBe(true)
    } finally {
      root.dispose()
    }
  })
})
