import { expect, test } from "bun:test"
import { dict } from "@/runtime/i18n/en"
import type { AutomationInfo } from "./api"
import { compareAutomations, formatDurationMs, statusLabel, triggerLabel, triggerTimeSpan } from "./format"

// SAFETY: triggerLabel/statusLabel read only the language's intl() and t().
const language = {
  intl: () => "en-US",
  t: (key: keyof typeof dict, params: Record<string, string | number> = {}) =>
    dict[key].replace(/\{\{(\w+)\}\}/g, (_, name: string) => String(params[name])),
} as Parameters<typeof triggerLabel>[1]

const row = (override: Partial<AutomationInfo>): AutomationInfo => ({
  id: "aut_1",
  name: "Test",
  projectID: "proj_1",
  directory: "/repo",
  trigger: { type: "cron", cron: "0 9 * * *", tz: "UTC" },
  tz: "UTC",
  action: { type: "shell", command: "echo ok" },
  status: "active",
  runCount: 0,
  time: { created: 1000, updated: 1000 },
  ...override,
})

const label = (cron: string) => triggerLabel(row({ trigger: { type: "cron", cron, tz: "UTC" }, tz: "UTC" }), language)

test("labels minute lists that cover the whole hour as an interval", () => {
  expect(label("0,15,30,45 * * * *")).toBe("Every 15 minutes")
  expect(label("*/5 * * * *")).toBe("Every 5 minutes")
  expect(label("0,30 * * * *")).toBe("Every 30 minutes")
})

test("keeps the cron text when evenly spaced minutes skip part of the hour", () => {
  expect(label("0,15,30 * * * *")).toBe("0,15,30 * * * *")
  expect(label("0,20 * * * *")).toBe("0,20 * * * *")
})

test("formats daily, weekday, every, at, and event triggers", () => {
  expect(label("0 9 * * 1-5")).toBe("Weekdays at 9:00 AM")
  expect(label("0 9 * * *")).toBe("Every day at 9:00 AM")
  expect(triggerLabel(row({ trigger: { type: "every", every: "1 hour" } }), language)).toBe("Every hour")
  expect(triggerLabel(row({ trigger: { type: "every", every: "15 minutes" } }), language)).toBe("Every 15 minutes")
  expect(triggerLabel(row({ trigger: { type: "event", server: "github", event: "push" } }), language)).toBe(
    "When push fires on github",
  )
  const once = row({
    trigger: { type: "at", at: "2027-01-15T09:30" },
    tz: "UTC",
  })
  expect(triggerLabel(once, language)).toContain("Jan 15, 2027")
})

test("splits cron wall-clock times for timezone tooltip and skips intervals/events", () => {
  const cronRow = row({ trigger: { type: "cron", cron: "0 9 * * 1-5" } })
  expect(triggerTimeSpan(cronRow, "Weekdays at 9:00 AM")).toEqual({
    before: "Weekdays at ",
    time: "9:00 AM",
    after: "",
  })
  expect(triggerTimeSpan(row({ trigger: { type: "every", every: "15 minutes" } }), "Every 15 minutes")).toBeUndefined()
  expect(triggerTimeSpan(row({ trigger: { type: "event", server: "s", event: "e" } }), "When e fires on s")).toBeUndefined()
})

test("formats durations, status labels, and sort order with epoch ms timestamps", () => {
  expect(formatDurationMs(420)).toBe("420ms")
  expect(formatDurationMs(2340)).toBe("2.3s")
  expect(formatDurationMs(65_000)).toBe("1m 5s")
  expect(statusLabel(row({ status: "paused", lastOutcome: "failed" }), language.t)).toBe("Paused · Failed")
  expect(statusLabel(row({ status: "done", lastOutcome: "expired" }), language.t)).toBe("Expired")

  const later = row({ id: "aut_2", status: "active", nextDueAt: 20_000 })
  const sooner = row({ id: "aut_1", status: "active", nextDueAt: 10_000 })
  const paused = row({ id: "aut_3", status: "paused", time: { created: 1000, updated: 99_000 } })
  const done = row({ id: "aut_4", status: "done", time: { created: 1000, updated: 100_000 } })
  expect([done, paused, later, sooner].toSorted(compareAutomations).map((item) => item.id)).toEqual([
    "aut_1",
    "aut_2",
    "aut_3",
    "aut_4",
  ])
})
