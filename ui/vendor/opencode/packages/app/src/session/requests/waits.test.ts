import { describe, expect, test } from "bun:test"
import {
  fetchSessionWaits,
  foldWait,
  parseWaitInfo,
  parseWaitUpdated,
  parseWaitsResponse,
  resyncWaits,
  type WaitInfo,
} from "./waits"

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

describe("wait wire parsing", () => {
  test("keeps known camelCase fields and drops unknown ones", () => {
    const parsed = parseWaitInfo({
      id: "wait_1",
      sessionID: "ses_a",
      toolCallID: "call_1",
      kind: "shell",
      targetID: "job_1",
      canBackground: true,
      status: "detached",
      created: 10,
      detached: 12,
      settled: 15,
      reason: "done",
      future: "ignored",
      extra: { nested: true },
    })

    expect(parsed).toEqual({
      id: "wait_1",
      sessionID: "ses_a",
      toolCallID: "call_1",
      kind: "shell",
      targetID: "job_1",
      canBackground: true,
      status: "detached",
      created: 10,
      detached: 12,
      settled: 15,
      reason: "done",
    })
  })

  test("omits optional fields with the wrong type and rejects malformed waits", () => {
    expect(parseWaitInfo({ id: "wait_1", sessionID: "ses_a", toolCallID: "call_1", kind: "shell", targetID: "job_1", canBackground: true, status: "foreground", created: 10, detached: "bad", reason: 5, settled: null })).toEqual({
      id: "wait_1",
      sessionID: "ses_a",
      toolCallID: "call_1",
      kind: "shell",
      targetID: "job_1",
      canBackground: true,
      status: "foreground",
      created: 10,
    })
    expect(parseWaitInfo({ id: "wait_1", status: "unknown" })).toBeUndefined()
    expect(parseWaitInfo({ ...wait("wait_1"), kind: "terminal" })).toBeUndefined()
    expect(parseWaitInfo({ ...wait("wait_1"), canBackground: "yes" })).toBeUndefined()
  })

  test("parses lists, ignoring invalid entries, and requires matching session ids on updates", () => {
    expect(parseWaitsResponse({ waits: [wait("wait_1"), { id: "bad" }, wait("wait_2")] })).toEqual([
      wait("wait_1"),
      wait("wait_2"),
    ])
    expect(parseWaitsResponse({ waits: "no" })).toBeUndefined()
    expect(parseWaitUpdated({ sessionID: "ses_a", wait: wait("wait_1") })?.sessionID).toBe("ses_a")
    expect(parseWaitUpdated({ sessionID: "ses_b", wait: wait("wait_1") })).toBeUndefined()
    expect(parseWaitUpdated({ sessionID: "ses_a", wait: { ...wait("wait_1"), extra: 1 } })?.wait).toEqual(wait("wait_1"))
  })
})

describe("wait folding and resync", () => {
  test("mirrors first-wins terminal-absorbing transitions", () => {
    const foreground = wait("wait_1")
    const detached = foldWait([foreground], wait("wait_1", { status: "detached", detached: 110 }))
    expect(detached[0]).toMatchObject({ status: "detached", detached: 110 })

    // A stale foreground update never regresses a detached wait.
    expect(foldWait(detached, foreground)[0]?.status).toBe("detached")

    const completed = foldWait(detached, wait("wait_1", { status: "completed", settled: 120 }))
    expect(completed[0]).toMatchObject({ status: "completed", settled: 120 })

    // Terminal states absorb late detach/failure/foreground updates.
    expect(foldWait(completed, wait("wait_1", { status: "failed", settled: 130 }))[0]?.status).toBe("completed")
    expect(foldWait(completed, foreground)[0]?.status).toBe("completed")
  })

  test("does not regress a detached wait with timeout and fills optional fields on repeated updates", () => {
    const detached = [wait("wait_1", { status: "detached" })]
    expect(foldWait(detached, wait("wait_1", { status: "timeout", settled: 1 }))[0]?.status).toBe("detached")

    const repeated = foldWait(detached, wait("wait_1", { status: "detached", reason: "late reason" }))
    expect(repeated[0]).toMatchObject({ status: "detached", reason: "late reason" })
  })

  test("resync replaces active waits from GET, keeps terminal entries, and replays updates from the request", () => {
    const current = [
      wait("wait_old_active"),
      wait("wait_settled", { status: "completed", settled: 90 }),
    ]
    const fetched = [wait("wait_server", { status: "foreground" })]
    const replay = [wait("wait_new", { status: "foreground" }), wait("wait_settled", { status: "failed" })]

    expect(resyncWaits(current, fetched, replay).map((item) => [item.id, item.status])).toEqual([
      ["wait_settled", "completed"],
      ["wait_server", "foreground"],
      ["wait_new", "foreground"],
    ])
  })
})

describe("fetchSessionWaits", () => {
  test("requests the session waits route with auth and parses active waits", async () => {
    const requests: Array<{ url: string; method?: string; authorization: string | null }> = []
    const fetch = (async (input: string | URL | Request, init?: RequestInit) => {
      const request = input instanceof Request ? input : new Request(input, init)
      requests.push({ url: request.url, method: request.method, authorization: request.headers.get("authorization") })
      return Response.json({ waits: [wait("wait_1")] })
    }) as typeof globalThis.fetch

    const result = await fetchSessionWaits({
      url: "http://server.test/",
      password: "secret",
      sessionID: "ses_a/b",
      fetch,
    })

    expect(result).toEqual({ kind: "ok", waits: [wait("wait_1")] })
    expect(requests).toEqual([
      {
        url: "http://server.test/api/session/ses_a%2Fb/waits",
        method: "GET",
        authorization: `Basic ${btoa("opencode:secret")}`,
      },
    ])
  })

  test("distinguishes a missing session from an older server without the route", async () => {
    const respond = (status: number, body: unknown) =>
      (async () => Response.json(body, { status })) as unknown as typeof globalThis.fetch

    expect(
      await fetchSessionWaits({
        url: "http://server.test",
        sessionID: "ses_missing",
        fetch: respond(404, { _tag: "SessionNotFoundError", sessionID: "ses_missing" }),
      }),
    ).toEqual({ kind: "ok", waits: [] })

    expect(
      await fetchSessionWaits({
        url: "http://server.test",
        sessionID: "ses_a",
        fetch: respond(404, { _tag: "NotFoundError", message: "Route not found: /api/session/ses_a/waits" }),
      }),
    ).toEqual({ kind: "unavailable" })
    expect(
      await fetchSessionWaits({
        url: "http://server.test",
        sessionID: "ses_a",
        fetch: respond(405, { _tag: "MethodNotAllowedError" }),
      }),
    ).toEqual({ kind: "unavailable" })
  })

  test("treats 503, malformed payloads, and transport failures as errors rather than legacy", async () => {
    const respond =
      (status: number, body: unknown) =>
      (async () => Response.json(body, { status })) as unknown as typeof globalThis.fetch

    expect(
      (await fetchSessionWaits({
        url: "http://server.test",
        sessionID: "ses_a",
        fetch: respond(503, { _tag: "ServiceUnavailableError", message: "runtime unavailable" }),
      })).kind,
    ).toBe("error")

    expect(
      (await fetchSessionWaits({
        url: "http://server.test",
        sessionID: "ses_a",
        fetch: (async () => Response.json({ nope: true })) as unknown as typeof globalThis.fetch,
      })).kind,
    ).toBe("error")

    expect(
      (await fetchSessionWaits({
        url: "http://server.test",
        sessionID: "ses_a",
        fetch: (async () => {
          throw new Error("network down")
        }) as unknown as typeof globalThis.fetch,
      })).kind,
    ).toBe("error")
  })
})
