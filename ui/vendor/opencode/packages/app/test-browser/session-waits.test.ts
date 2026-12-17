import { describe, expect, test } from "bun:test"
import { createRoot, createSignal } from "solid-js"
import { createSessionWaits, type WaitInfo, type WaitsFetchResult } from "@/session/requests/waits"

const wait = (id: string, overrides: Partial<WaitInfo> = {}): WaitInfo => ({
  id,
  sessionID: "ses_a",
  toolCallID: `call_${id}`,
  kind: "shell",
  targetID: `job_${id}`,
  canBackground: true,
  status: "foreground",
  created: 100,
  ...overrides,
})

const event = (sessionID: string, override: Partial<WaitInfo>) => ({
  type: "session.wait.updated",
  data: { sessionID, wait: wait(override.id ?? "wait_1", { sessionID, ...override }) },
})

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((res) => {
    resolve = res
  })
  return { promise, resolve }
}

const settled = () => new Promise((resolve) => setTimeout(resolve, 0))

function setup(input: {
  sessionID?: string
  connected?: boolean
  fetchWaits?: (sessionID: string, signal?: AbortSignal) => Promise<WaitsFetchResult>
} = {}) {
  const handlers = new Set<(event: unknown) => void>()
  const requests: string[] = []
  let fetchWaits = input.fetchWaits ?? (async () => ({ kind: "ok" as const, waits: [] }))
  const emit = (next: unknown) => handlers.forEach((handler) => handler(next))

  return createRoot((dispose) => {
    const [sessionID, setSessionID] = createSignal<string | undefined>(input.sessionID ?? "ses_a")
    const [connected, setConnected] = createSignal(input.connected ?? true)
    const store = createSessionWaits({
      sessionID,
      connected,
      events: {
        listen(handler) {
          handlers.add(handler)
          return () => handlers.delete(handler)
        },
      },
      fetchWaits: (id, signal) => {
        requests.push(id)
        return fetchWaits(id, signal)
      },
    })
    return {
      store,
      dispose,
      emit,
      requests,
      setSessionID,
      setConnected,
      setFetch: (next: typeof fetchWaits) => {
        fetchWaits = next
      },
    }
  })
}

describe("createSessionWaits store", () => {
  test("fetches waits and folds session.wait.updated, ignoring unknown fields and other sessions", async () => {
    const harness = setup({
      fetchWaits: async () => ({ kind: "ok", waits: [wait("wait_1")] }),
    })
    try {
      await settled()
      expect(harness.requests).toEqual(["ses_a"])
      expect(harness.store.source()).toBe("server")
      expect(harness.store.waits()).toEqual([wait("wait_1")])

      harness.emit(event("ses_a", { id: "wait_1", status: "detached", detached: 200, unknownField: "x" } as never))
      expect(harness.store.waits()[0]).toMatchObject({ status: "detached", detached: 200 })
      expect("unknownField" in (harness.store.waits()[0] ?? {})).toBe(false)

      harness.emit({
        type: "session.wait.updated",
        data: { sessionID: "ses_other", wait: wait("wait_other", { sessionID: "ses_other" }) },
      })
      harness.emit({
        type: "session.wait.updated",
        data: { sessionID: "ses_a", wait: wait("wait_mismatch", { sessionID: "ses_other" }) },
      })
      harness.emit({ type: "session.wait.updated", data: { sessionID: "ses_a", wait: { id: "broken" } } })
      harness.emit({ type: "unrelated.event", data: { sessionID: "ses_a", wait: wait("wait_ignored") } })
      expect(harness.store.waits().map((item) => item.id)).toEqual(["wait_1"])

      harness.emit(event("ses_a", { id: "wait_1", status: "completed", settled: 300 }))
      expect(harness.store.waits()[0]).toMatchObject({ status: "completed", settled: 300 })
    } finally {
      harness.dispose()
    }
  })

  test("resyncs on SSE reconnect and replays updates received while the GET is in flight", async () => {
    const harness = setup({
      fetchWaits: async () => ({ kind: "ok", waits: [wait("wait_1")] }),
    })
    try {
      await settled()
      const pending = deferred<WaitsFetchResult>()
      harness.setFetch(() => pending.promise)
      harness.emit({ type: "server.connected", data: {} })
      await settled()
      expect(harness.requests).toEqual(["ses_a", "ses_a"])

      harness.emit(event("ses_a", { id: "wait_1", status: "completed", settled: 400 }))
      harness.emit(event("ses_a", { id: "wait_2", status: "foreground" }))
      pending.resolve({ kind: "ok", waits: [wait("wait_stale")] })
      await settled()

      expect(harness.store.source()).toBe("server")
      expect(harness.store.waits().map((item) => [item.id, item.status])).toEqual([
        ["wait_1", "completed"],
        ["wait_stale", "foreground"],
        ["wait_2", "foreground"],
      ])
    } finally {
      harness.dispose()
    }
  })

  test("marks an older server as legacy only when the route is unavailable, and keeps waits on transient errors", async () => {
    const harness = setup({
      fetchWaits: async () => ({ kind: "error", error: new Error("503") }),
    })
    try {
      await settled()
      expect(harness.requests).toEqual(["ses_a"])
      expect(harness.store.source()).toBe("pending")

      harness.setFetch(async () => ({ kind: "unavailable" }))
      harness.emit(event("ses_a", { id: "wait_1", status: "foreground" }))
      await harness.store.resync()
      expect(harness.store.source()).toBe("legacy")

      harness.setFetch(async () => ({ kind: "error", error: new Error("network") }))
      harness.emit({ type: "server.connected", data: {} })
      await settled()
      expect(harness.store.source()).toBe("legacy")
    } finally {
      harness.dispose()
    }
  })

  test("scopes waits per session and ignores events for sessions it does not track", async () => {
    const waitsBySession: Record<string, WaitInfo[]> = {
      ses_a: [wait("wait_a", { sessionID: "ses_a" })],
      ses_b: [wait("wait_b", { sessionID: "ses_b" })],
    }
    const harness = setup({
      sessionID: "ses_a",
      fetchWaits: async (id) => ({ kind: "ok", waits: waitsBySession[id] ?? [] }),
    })
    try {
      await settled()
      expect(harness.store.waits().map((item) => item.id)).toEqual(["wait_a"])

      harness.emit({
        type: "session.wait.updated",
        data: { sessionID: "ses_untracked", wait: wait("wait_x", { sessionID: "ses_untracked" }) },
      })
      expect(harness.store.waits().map((item) => item.id)).toEqual(["wait_a"])

      harness.setSessionID("ses_b")
      await settled()
      expect(harness.requests).toEqual(["ses_a", "ses_b"])
      expect(harness.store.waits().map((item) => item.id)).toEqual(["wait_b"])

      harness.emit(event("ses_a", { id: "wait_a", status: "detached" }))
      expect(harness.store.waits().map((item) => item.id)).toEqual(["wait_b"])
      harness.emit(event("ses_b", { id: "wait_b", status: "detached" }))
      expect(harness.store.waits()[0]?.status).toBe("detached")
    } finally {
      harness.dispose()
    }
  })

  test("waits for the connection before fetching, then resyncs when it connects", async () => {
    const harness = setup({
      connected: false,
      fetchWaits: async () => ({ kind: "ok", waits: [wait("wait_1")] }),
    })
    try {
      await settled()
      expect(harness.requests).toEqual([])
      harness.setConnected(true)
      await settled()
      expect(harness.requests).toEqual(["ses_a"])
      expect(harness.store.source()).toBe("server")
    } finally {
      harness.dispose()
    }
  })
})
