import { expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createData, type CreateDataInput } from "../src/solid"
import { OpenCode, type OpenCodeEvent, type SessionInfo } from "../src/promise"

const sessionID = "ses_stop"

const info: SessionInfo = {
  id: sessionID,
  projectID: "project",
  cost: 0,
  tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
  outcome: "succeeded",
  time: { created: 0, updated: 0 },
  location: { directory: "/project" },
}

function fixture() {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async (input, init) => {
      const request = input instanceof Request ? input : new Request(input, init)
      if (new URL(request.url).pathname === `/api/session/${sessionID}`) return Response.json({ data: info })
      return Response.json({ data: [] })
    },
  })
  let seq = 0
  return createRoot((dispose) => {
    const data = createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    })
    const emit = (type: string, payload: Record<string, unknown> = {}) => {
      seq++
      const event = {
        id: `evt_${seq}`,
        type,
        created: seq,
        durable: { aggregateID: sessionID, seq, version: 1 },
        data: { sessionID, ...payload },
      } as OpenCodeEvent
      listeners.forEach((listener) => listener({ name: event.type, details: event }))
    }
    return {
      data,
      dispose,
      started: () => emit("session.execution.started"),
      interrupted: () => emit("session.execution.interrupted", { reason: "user" }),
    }
  })
}

test("status is idle while a stop is requested", () => {
  const setup = fixture()
  try {
    setup.data.session.remember(info)
    setup.started()
    expect(setup.data.session.status(sessionID)).toBe("running")
    expect(setup.data.session.active()).toContain(sessionID)

    setup.data.session.requestStop([sessionID])

    expect(setup.data.session.status(sessionID)).toBe("idle")
    expect(setup.data.session.active()).not.toContain(sessionID)
  } finally {
    setup.dispose()
  }
})

test("a new execution start clears the stop request", () => {
  const setup = fixture()
  try {
    setup.data.session.remember(info)
    setup.started()
    setup.data.session.requestStop([sessionID])
    expect(setup.data.session.status(sessionID)).toBe("idle")
    expect(setup.data.session.isStopRequested(sessionID)).toBe(true)

    setup.started()

    expect(setup.data.session.status(sessionID)).toBe("running")
    expect(setup.data.session.isStopRequested(sessionID)).toBe(false)
  } finally {
    setup.dispose()
  }
})

test("a terminal event clears the stop request", () => {
  const setup = fixture()
  try {
    setup.data.session.remember(info)
    setup.started()
    setup.data.session.requestStop([sessionID])
    expect(setup.data.session.status(sessionID)).toBe("idle")
    expect(setup.data.session.isStopRequested(sessionID)).toBe(true)

    setup.interrupted()

    expect(setup.data.session.status(sessionID)).toBe("idle")
    expect(setup.data.session.isStopRequested(sessionID)).toBe(false)
  } finally {
    setup.dispose()
  }
})

test("treeStatus and treeRetry span root, peer coordinator, and workers across retry states", () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async () => Response.json({ data: [] }),
  })
  const root: SessionInfo = { ...info, id: "ses_root" }
  const organizer: SessionInfo = {
    ...info,
    id: "ses_org",
    metadata: { peerID: "ses_root" },
  }
  const worker: SessionInfo = {
    ...info,
    id: "ses_worker",
    parentID: "ses_root",
    metadata: { coordinatorID: "ses_org" },
  }
  let seq = 0
  const emit = (type: string, sid: string, payload: Record<string, unknown> = {}) => {
    seq++
    const event = {
      id: `evt_${seq}`,
      type,
      created: seq,
      durable: { aggregateID: sid, seq, version: 1 },
      data: { sessionID: sid, ...payload },
    } as OpenCodeEvent
    listeners.forEach((listener) => listener({ name: event.type, details: event }))
  }

  const setup = createRoot((dispose) => {
    const data = createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    })
    return { data, dispose }
  })

  try {
    setup.data.session.remember(root)
    setup.data.session.remember(organizer)
    setup.data.session.remember(worker)

    expect(setup.data.session.treeIDs("ses_root")).toEqual(expect.arrayContaining(["ses_root", "ses_org", "ses_worker"]))
    expect(setup.data.session.treeIDs("ses_org")).toEqual(expect.arrayContaining(["ses_org", "ses_worker"]))
    expect(setup.data.session.treeStatus("ses_root")).toBe("idle")

    // Peer coordinator starts asynchronously while root itself stays idle.
    emit("session.execution.started", "ses_org")
    expect(setup.data.session.status("ses_root")).toBe("idle")
    expect(setup.data.session.treeStatus("ses_root")).toBe("running")

    // Worker enters retry backoff; retry state keeps tree busy and surfaces treeRetry.
    emit("session.status", "ses_org", { status: { type: "idle" } })
    emit("session.status", "ses_worker", {
      status: { type: "retry", attempt: 2, message: "503 Service Unavailable", next: Date.now() + 25_000 },
    })
    expect(setup.data.session.treeStatus("ses_root")).toBe("running")
    expect(setup.data.session.treeStatus("ses_org")).toBe("running")
    expect(setup.data.session.treeRetry("ses_root")?.sessionID).toBe("ses_worker")
    expect(setup.data.session.treeRetry("ses_root")?.attempt).toBe(2)

    // Optimistic stop across treeIDs clears both treeStatus and treeRetry immediately.
    setup.data.session.requestStop(setup.data.session.treeIDs("ses_root"))
    expect(setup.data.session.treeStatus("ses_root")).toBe("idle")
    expect(setup.data.session.treeRetry("ses_root")).toBeUndefined()
  } finally {
    setup.dispose()
  }
})

test("session.retry.scheduled and session.status retry/busy clear stopRequests so retry countdown stays visible", () => {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: async () => Response.json({ data: [] }),
  })
  let seq = 0
  const emit = (type: string, payload: Record<string, unknown> = {}) => {
    seq++
    const event = {
      id: `evt_${seq}`,
      type,
      created: seq,
      durable: { aggregateID: sessionID, seq, version: 1 },
      data: { sessionID, ...payload },
    } as OpenCodeEvent
    listeners.forEach((listener) => listener({ name: event.type, details: event }))
  }
  const setup = createRoot((dispose) => ({
    data: createData({
      api: () => api,
      directory: "/project",
      event: {
        on: () => () => {},
        listen(handler) {
          listeners.add(handler)
          return () => listeners.delete(handler)
        },
      },
    }),
    dispose,
  }))
  try {
    setup.data.session.remember(info)
    setup.data.session.requestStop([sessionID])
    expect(setup.data.session.isStopRequested(sessionID)).toBe(true)

    const at = Date.now() + 10_000
    emit("session.retry.scheduled", {
      assistantMessageID: "msg_a",
      attempt: 1,
      at,
      error: { type: "provider.rate-limit", message: "429" },
    })
    expect(setup.data.session.isStopRequested(sessionID)).toBe(false)
    expect(setup.data.session.retry(sessionID)).toMatchObject({ attempt: 1, at, message: "429" })

    setup.data.session.requestStop([sessionID])
    emit("session.status", { status: { type: "retry", attempt: 2, next: at + 5_000, message: "503" } })
    expect(setup.data.session.isStopRequested(sessionID)).toBe(false)
    expect(setup.data.session.retry(sessionID)).toMatchObject({ attempt: 2, message: "503" })

    setup.data.session.requestStop([sessionID])
    emit("session.status", { status: { type: "busy" } })
    expect(setup.data.session.isStopRequested(sessionID)).toBe(false)
    expect(setup.data.session.status(sessionID)).toBe("running")
  } finally {
    setup.dispose()
  }
})
