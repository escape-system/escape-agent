import type { OpenCodeEvent } from "@opencode/client/promise"
import { expect, test } from "@playwright/test"
import { directory, projectID, session, sessionID, setupTimeline } from "../utils/timeline"

const emptyTokens = { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } }

test("shows newly spawned coordinator subagent workers as running live without reloading", async ({ page }) => {
  const orgID = "ses_org_live"
  const w1ID = "ses_worker_burst"
  const w2ID = "ses_worker_delayed"
  const extraSessions = new Map<string, Record<string, any>>()
  const pageErrors: string[] = []
  page.on("pageerror", (error) => pageErrors.push(error.message))

  const timeline = await setupTimeline(page, {
    sessions: [session()],
    sessionStatus: { [sessionID]: { type: "idle" } },
    sessionMessages: [
      { id: "msg_user", type: "user", text: "Run organizer", time: { created: 1 } },
      {
        id: "msg_assistant",
        type: "assistant",
        agent: "engineer",
        model: { id: "model", providerID: "provider" },
        content: [
          {
            type: "tool",
            id: "call_org",
            name: "subagent",
            state: {
              status: "completed",
              input: { agent: "organizer", description: "Coordinate audit" },
              content: [{ type: "text", text: "started" }],
              metadata: { sessionID: orgID, background: true },
            },
            time: { created: 2, completed: 3 },
          },
        ],
        time: { created: 2, completed: 3 },
      },
    ],
  })

  extraSessions.set(orgID, {
    ...session({ id: orgID, title: "Coordinate audit", agent: "organizer" }),
    projectID,
    location: { directory },
    cost: 0,
    tokens: emptyTokens,
    metadata: { peerID: sessionID },
    time: { created: 100, updated: 100, busy: 101 },
  })

  await page.route("**/api/session/**", async (route) => {
    const url = new URL(route.request().url())
    const id = url.pathname.split("/").pop() ?? ""
    if (url.pathname === `/api/session/${id}` && extraSessions.has(id)) {
      return route.fulfill({ status: 200, contentType: "application/json", json: { data: extraSessions.get(id) } })
    }
    if (url.pathname === "/api/session/active") {
      const active: Record<string, { type: "running" }> = {}
      for (const item of extraSessions.values()) {
        if (item.time?.busy !== undefined && item.time?.idle === undefined) active[item.id] = { type: "running" }
      }
      return route.fulfill({ status: 200, contentType: "application/json", json: { data: active } })
    }
    return route.fallback()
  })

  await page.route("**/api/session?*", async (route) => {
    const url = new URL(route.request().url())
    if (url.pathname === "/api/session" && url.searchParams.get("parentID") === sessionID) {
      const children = [...extraSessions.values()].filter((item) => item.parentID === sessionID)
      return route.fulfill({ status: 200, contentType: "application/json", json: { data: children, cursor: {} } })
    }
    return route.fallback()
  })

  const cards = page.locator('[data-component="task-tool-card"]')
  await expect(cards).toHaveCount(1)

  const spinner = '[data-component="session-progress-indicator-v2"]'
  const chips = page.locator('[data-slot="session-activity-chip"]')

  // Case 1: worker created + busy status + execution.started arrive in the same 10ms batch.
  extraSessions.set(w1ID, {
    id: w1ID,
    parentID: sessionID,
    projectID,
    location: { directory },
    slug: "w1",
    title: "W1 verify",
    agent: "explore",
    cost: 0,
    tokens: emptyTokens,
    metadata: { coordinatorID: orgID },
    time: { created: 200, updated: 200, busy: 203 },
  })

  await timeline.transport.burst([
    {
      id: "evt_w1_created",
      created: 200,
      location: { directory },
      type: "session.created",
      durable: { aggregateID: w1ID, seq: 1, version: 1 },
      data: {
        sessionID: w1ID,
        projectID,
        location: { directory },
        parentID: sessionID,
        slug: "w1",
        title: "W1 verify",
        agent: "explore",
        metadata: { coordinatorID: orgID },
        version: "0.3.34",
      },
    },
    {
      id: "evt_w1_status",
      created: 203,
      location: { directory },
      type: "session.status",
      data: { sessionID: w1ID, status: { type: "busy" } },
    },
    {
      id: "evt_w1_started",
      created: 203,
      location: { directory },
      type: "session.execution.started",
      durable: { aggregateID: w1ID, seq: 2, version: 1 },
      data: { sessionID: w1ID },
    },
  ] as unknown as OpenCodeEvent[])

  await expect(cards).toHaveCount(2)
  const w1Card = cards.nth(1)
  await expect(w1Card).toContainText("W1 verify")
  await expect(w1Card.locator(spinner)).toHaveCount(1)
  await expect(chips).toHaveText(["1 subagent"])

  // Case 2: worker mounts before execution starts, then flips to running on execution.started.
  const w2: Record<string, any> = {
    id: w2ID,
    parentID: sessionID,
    projectID,
    location: { directory },
    slug: "w2",
    title: "W2 delayed busy",
    agent: "explore",
    cost: 0,
    tokens: emptyTokens,
    metadata: { coordinatorID: orgID },
    time: { created: 300, updated: 300 },
  }
  extraSessions.set(w2ID, w2)

  await timeline.transport.send({
    id: "evt_w2_created",
    created: 300,
    location: { directory },
    type: "session.created",
    durable: { aggregateID: w2ID, seq: 1, version: 1 },
    data: {
      sessionID: w2ID,
      projectID,
      location: { directory },
      parentID: sessionID,
      slug: "w2",
      title: "W2 delayed busy",
      agent: "explore",
      metadata: { coordinatorID: orgID },
      version: "0.3.34",
    },
  } as unknown as OpenCodeEvent)

  await expect(cards).toHaveCount(3)
  const w2Card = cards.nth(2)
  await expect(w2Card).toContainText("W2 delayed busy")
  await expect(w2Card.locator(spinner)).toHaveCount(0)

  w2.time.busy = 320
  w2.time.updated = 320
  await timeline.transport.send({
    id: "evt_w2_started",
    created: 320,
    location: { directory },
    type: "session.execution.started",
    durable: { aggregateID: w2ID, seq: 2, version: 1 },
    data: { sessionID: w2ID },
  } as unknown as OpenCodeEvent)

  await expect(w2Card.locator(spinner)).toHaveCount(1)
  await expect(chips).toHaveText(["2 subagents"])

  // Case 3: completion stops only the finished worker's spinner live.
  w2.time.idle = 400
  w2.time.updated = 400
  w2.outcome = "succeeded"
  await timeline.transport.send({
    id: "evt_w2_done",
    created: 400,
    location: { directory },
    type: "session.execution.succeeded",
    durable: { aggregateID: w2ID, seq: 3, version: 1 },
    data: { sessionID: w2ID },
  } as unknown as OpenCodeEvent)

  await expect(w2Card.locator(spinner)).toHaveCount(0)
  await expect(w1Card.locator(spinner)).toHaveCount(1)
  await expect(chips).toHaveText(["1 subagent"])

  // Reloading preserves the exact live states.
  await page.reload()
  await expect(cards).toHaveCount(3)
  await expect(cards.nth(1).locator(spinner)).toHaveCount(1)
  await expect(cards.nth(2).locator(spinner)).toHaveCount(0)
  expect(pageErrors).toEqual([])
})
