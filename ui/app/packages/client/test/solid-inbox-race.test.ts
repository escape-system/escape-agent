import { expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createData, type CreateDataInput } from "../src/solid"
import { OpenCode, type OpenCodeEvent, type SessionInboxItem } from "../src/promise"

const item: SessionInboxItem = {
  id: "msg_remote",
  sessionID: "ses_remote",
  type: "user",
  delivery: "steer",
  time: { created: 1 },
  payload: { text: "Check the remote preview" },
}

function fixture(fetch: (request: Request) => Promise<Response>) {
  const listeners = new Set<Parameters<CreateDataInput["event"]["listen"]>[0]>()
  const api = OpenCode.make({
    baseUrl: "http://opencode.local",
    fetch: (input, init) => fetch(input instanceof Request ? input : new Request(input, init)),
  })
  return createRoot((dispose) => ({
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
    emit: (event: OpenCodeEvent) => listeners.forEach((listener) => listener({ name: event.type, details: event })),
    dispose,
  }))
}

const enqueued: OpenCodeEvent = {
  id: "evt_enqueued",
  type: "session.inbox.enqueued",
  created: 1,
  durable: { aggregateID: item.sessionID, seq: 1, version: 1 },
  data: {
    sessionID: item.sessionID,
    inboxID: item.id,
    item: { type: item.type, delivery: item.delivery, payload: item.payload },
  },
}

test.each(["delivered", "cancelled"] as const)(
  "a delayed inbox snapshot cannot resurrect a %s prompt",
  async (action) => {
    const response = Promise.withResolvers<Response>()
    const setup = fixture(() => response.promise)
    try {
      setup.emit(enqueued)
      const reading = setup.data.session.pending.sync(item.sessionID)
      setup.emit({
        id: "evt_consumed",
        type: `session.inbox.${action}`,
        created: 2,
        durable: { aggregateID: item.sessionID, seq: 2, version: 1 },
        data: { sessionID: item.sessionID, inboxID: item.id },
      })
      expect(setup.data.session.input.has(item.sessionID, item.id)).toBe(false)
      response.resolve(Response.json({ data: [item] }))
      await reading
      expect(setup.data.session.input.has(item.sessionID, item.id)).toBe(false)
      const message = setup.data.session.message.get(item.sessionID, item.id)
      if (action === "cancelled") expect(message).toBeUndefined()
      else expect(message?.time.created).toBe(2)
    } finally {
      response.resolve(Response.json({ data: [] }))
      setup.dispose()
    }
  },
)

test.each(["enqueue", "delivery"] as const)("inbox hydration retains a concurrent %s event", async (action) => {
  const response = Promise.withResolvers<Response>()
  const setup = fixture(() => response.promise)
  try {
    const reading = setup.data.session.pending.sync(item.sessionID)
    setup.emit(
      action === "enqueue"
        ? enqueued
        : {
            id: "evt_delivery",
            type: "session.inbox.delivery.changed",
            created: 2,
            durable: { aggregateID: item.sessionID, seq: 2, version: 1 },
            data: { sessionID: item.sessionID, inboxID: item.id, delivery: "steer" },
          },
    )
    response.resolve(Response.json({ data: action === "enqueue" ? [] : [{ ...item, delivery: "queue" }] }))
    await reading
    expect(setup.data.session.pending.list(item.sessionID)).toEqual([item])
  } finally {
    response.resolve(Response.json({ data: [] }))
    setup.dispose()
  }
})

test("hydration preserves submission order across optimistic admissions", async () => {
  const response = Promise.withResolvers<Response>()
  const gate = Promise.withResolvers<void>()
  const setup = fixture((request) =>
    request.method === "GET" ? response.promise : Promise.resolve(Response.json({ data: { id: "msg_admitted" } })),
  )
  try {
    const first = setup.data.session.prompt({
      sessionID: item.sessionID,
      id: "msg_first",
      text: "First",
      gate: gate.promise,
    })
    const reading = setup.data.session.pending.sync(item.sessionID)
    const second = setup.data.session.prompt({
      sessionID: item.sessionID,
      id: "msg_second",
      text: "Second",
      gate: gate.promise,
    })
    response.resolve(Response.json({ data: [] }))
    await reading
    expect(setup.data.session.input.list(item.sessionID)).toEqual(["msg_first", "msg_second"])
    gate.resolve()
    await Promise.all([first, second])
  } finally {
    response.resolve(Response.json({ data: [] }))
    gate.resolve()
    setup.dispose()
  }
})

test("hydration coalesces a concurrent optimistic compaction even if its POST fails", async () => {
  const response = Promise.withResolvers<Response>()
  const admission = Promise.withResolvers<Response>()
  const setup = fixture((request) => (request.method === "GET" ? response.promise : admission.promise))
  const canonical: SessionInboxItem = {
    id: "msg_canonical",
    sessionID: item.sessionID,
    type: "compaction",
    delivery: "steer",
    time: { created: 1 },
    payload: {},
  }
  try {
    const reading = setup.data.session.pending.sync(item.sessionID)
    const compacting = setup.data.session.compact({ sessionID: item.sessionID }).catch(() => undefined)
    response.resolve(Response.json({ data: [canonical] }))
    await reading
    expect(setup.data.session.pending.list(item.sessionID)).toEqual([canonical])
    admission.reject(new Error("Connection closed"))
    await compacting
    expect(setup.data.session.pending.list(item.sessionID)).toEqual([canonical])
  } finally {
    response.resolve(Response.json({ data: [] }))
    admission.resolve(new Response(null, { status: 204 }))
    setup.dispose()
  }
})

test("hydrate after live session.inbox.enqueued keeps queued synthetic row until delivered or reconnected", async () => {
  const peerItem: SessionInboxItem = {
    id: "msg_live_before_hydrate",
    sessionID: "ses_race",
    type: "synthetic",
    delivery: "queue",
    time: { created: 10 },
    payload: { text: "queued before hydrate", peer: true, metadata: { source: "peer", from: "user" } },
  }
  const response = Promise.withResolvers<Response>()
  const setup = fixture(() => response.promise)
  try {
    setup.emit({
      id: "evt_live",
      type: "session.inbox.enqueued",
      created: 10,
      durable: { aggregateID: peerItem.sessionID, seq: 1, version: 1 },
      data: {
        sessionID: peerItem.sessionID,
        inboxID: peerItem.id,
        item: { type: peerItem.type, delivery: peerItem.delivery, payload: peerItem.payload },
      },
    })

    const reading = setup.data.session.pending.hydrate(peerItem.sessionID)
    response.resolve(Response.json({ data: [] }))
    await reading
    expect(setup.data.session.pending.list(peerItem.sessionID)).toEqual([peerItem])

    setup.emit({
      id: "evt_delivered",
      type: "session.inbox.delivered",
      created: 11,
      durable: { aggregateID: peerItem.sessionID, seq: 2, version: 1 },
      data: { sessionID: peerItem.sessionID, inboxID: peerItem.id },
    })
    expect(setup.data.session.pending.list(peerItem.sessionID)).toEqual([])
  } finally {
    response.resolve(Response.json({ data: [] }))
    setup.dispose()
  }
})

test("consumedInbox filters stale snapshots across consecutive syncs until the row disappears", async () => {
  let snapshot: SessionInboxItem[] = [item]
  const setup = fixture(async () => Response.json({ data: snapshot }))
  try {
    setup.emit(enqueued)
    setup.emit({
      id: "evt_cancelled",
      type: "session.inbox.cancelled",
      created: 2,
      durable: { aggregateID: item.sessionID, seq: 2, version: 1 },
      data: { sessionID: item.sessionID, inboxID: item.id },
    })
    // First stale snapshot still lists the cancelled row — must stay filtered out and retained in consumedInbox.
    await setup.data.session.pending.hydrate(item.sessionID)
    expect(setup.data.session.pending.list(item.sessionID)).toEqual([])
    // Second stale snapshot still lists the cancelled row — must STILL stay filtered out.
    await setup.data.session.pending.hydrate(item.sessionID)
    expect(setup.data.session.pending.list(item.sessionID)).toEqual([])
    // Once the server snapshot no longer lists the row, the mark is pruned cleanly.
    snapshot = []
    await setup.data.session.pending.hydrate(item.sessionID)
    expect(setup.data.session.pending.list(item.sessionID)).toEqual([])
  } finally {
    setup.dispose()
  }
})
