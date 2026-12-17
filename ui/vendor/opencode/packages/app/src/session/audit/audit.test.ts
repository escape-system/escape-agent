import { describe, expect, test } from "bun:test"
import { countEntries, formatBytes, formatDurationMs, formatEpochMs, sortedKeys } from "./audit-format"
import { fetchSessionAudit, parseSessionAuditReport, type SessionAuditReport } from "./audit-wire"

const report = (overrides: Partial<SessionAuditReport> = {}): SessionAuditReport => ({
  sessionID: "ses_root",
  scope: "tree",
  generated: 1760000000000,
  policy: { denials: 0, byReason: {}, recent: [] },
  verify: { nudges: 0, loops: 0, unverified: [], recent: [] },
  background: { requests: 0, noopRequests: 0, detachedWaits: 0, foregroundWaits: 0 },
  observer: {
    cancellations: 0,
    repairs: { notify: 0, steer: 0, requeue: 0, checkpoint: 0, cancelTool: 0, restartSubagent: 0, interrupt: 0 },
    checkpoints: 0,
  },
  jobs: { queued: 0, running: 0, failed: 0, succeeded: 0, lockWaitMs: { total: 0, max: 0, p95: 0 } },
  usage: {
    steps: { total: 0, perSession: {}, extensions: 0, limitHits: 0 },
    tokens: { input: 0, output: 0, bySession: {} },
    context: { compactions: 0, peakTokens: 0 },
  },
  resources: {},
  warnings: [],
  ...overrides,
})

const full = {
  sessionID: "ses_root",
  scope: "tree",
  generated: 1760000000000,
  unknownTop: { ignored: true },
  policy: {
    denials: 25,
    byReason: { shell_search_builtin_deny: 9, complex_side_effect_denied: 6, permission_rule_denied: 10, bad: "x" },
    recent: [
      {
        reasonCode: "shell_search_builtin_deny",
        action: "process.exec",
        resource: "rg foo",
        tool: "shell",
        alternative: { kind: "tool", tool: "code_intel", description: "Use structured search", extra: true },
        created: 1760000000100,
        ignored: "x",
      },
      {
        reasonCode: "protected_artifact",
        action: "fs.read",
        resource: "/etc/x",
        created: "bad",
        alternative: { kind: "none", description: "No alternative" },
      },
      { action: "missing reason" },
      "not a row",
    ],
    unknownSectionField: 1,
  },
  verify: {
    nudges: 2,
    loops: 1,
    unverified: [
      { repoRoot: "/repo", snapshotHash: "abc", files: ["a.ts", 7, "b.ts"], ignored: 1 },
      {
        repoRoot: "/repo2",
        snapshotHash: "def",
        files: [],
        failedVerifications: [
          {
            id: "ver_1",
            repoRoot: "/repo2",
            snapshotHash: "def",
            recipeID: "verify-unit",
            command: "cargo test",
            status: "failed",
            exitCode: 101,
            durationMs: 1500,
            created: 1760000000200,
            extra: 1,
          },
          null,
        ],
      },
    ],
    recent: [
      {
        id: "ver_2",
        repoRoot: "/repo",
        snapshotHash: "abc",
        command: "cargo test",
        status: "passed",
        exitCode: 0,
        durationMs: 1200,
        created: 1760000000300,
        unexpected: true,
      },
    ],
  },
  background: { requests: 3, noopRequests: 1, detachedWaits: 2, foregroundWaits: 0, extra: 1 },
  observer: {
    cancellations: 2,
    repairs: {
      notify: 1,
      steer: 2,
      requeue: 0,
      checkpoint: 3,
      cancelTool: 1,
      restartSubagent: 0,
      interrupt: 1,
      compactContext: 4,
    },
    checkpoints: 4,
  },
  jobs: {
    queued: 1,
    running: 2,
    failed: 3,
    succeeded: 4,
    lockWaitMs: { total: 120000, max: 60000, p95: 60000, extra: 1 },
    longestWait: { jobID: "job_1", lane: "cargo:test", waitedMs: 60000, extra: 1 },
  },
  usage: {
    steps: { total: 180, perSession: { ses_b: 60, ses_a: 120 }, extensions: 2, limitHits: 1 },
    tokens: {
      input: 1370000,
      output: 42000,
      bySession: { ses_b: { input: 10, output: 5 }, ses_a: { input: 900000, output: 30000, extra: true } },
    },
    context: { compactions: 3, peakTokens: 142000 },
  },
  resources: { diskFreeBytes: 96636764160, ramAvailableBytes: 4294967296, activeTargetDirs: ["/repo/target", 5, ""], extra: 1 },
  warnings: [
    { code: "policy_denial_pattern", severity: "warn", message: "3 denials share reason", count: 3, extra: 1 },
    { code: "resources_low", severity: "critical", message: "low disk" },
    { code: "weird", severity: "unknown", message: "unknown severity is a warning" },
    { message: "missing code" },
  ],
}

describe("parseSessionAuditReport", () => {
  test("reads the documented camelCase fields and drops unknown ones at every level", () => {
    const parsed = parseSessionAuditReport(full)
    expect(parsed).toEqual({
      sessionID: "ses_root",
      scope: "tree",
      generated: 1760000000000,
      policy: {
        denials: 25,
        byReason: { shell_search_builtin_deny: 9, complex_side_effect_denied: 6, permission_rule_denied: 10 },
        recent: [
          {
            reasonCode: "shell_search_builtin_deny",
            action: "process.exec",
            resource: "rg foo",
            tool: "shell",
            alternative: { kind: "tool", description: "Use structured search", tool: "code_intel" },
            created: 1760000000100,
          },
          {
            reasonCode: "protected_artifact",
            action: "fs.read",
            resource: "/etc/x",
            alternative: { kind: "none", description: "No alternative" },
            created: 0,
          },
        ],
      },
      verify: {
        nudges: 2,
        loops: 1,
        unverified: [
          { repoRoot: "/repo", snapshotHash: "abc", files: ["a.ts", "b.ts"] },
          {
            repoRoot: "/repo2",
            snapshotHash: "def",
            files: [],
            failedVerifications: [
              {
                id: "ver_1",
                repoRoot: "/repo2",
                snapshotHash: "def",
                recipeID: "verify-unit",
                command: "cargo test",
                status: "failed",
                exitCode: 101,
                durationMs: 1500,
                created: 1760000000200,
              },
            ],
          },
        ],
        recent: [
          {
            id: "ver_2",
            repoRoot: "/repo",
            snapshotHash: "abc",
            command: "cargo test",
            status: "passed",
            exitCode: 0,
            durationMs: 1200,
            created: 1760000000300,
          },
        ],
      },
      background: { requests: 3, noopRequests: 1, detachedWaits: 2, foregroundWaits: 0 },
      observer: {
        cancellations: 2,
        repairs: { notify: 1, steer: 2, requeue: 0, checkpoint: 3, cancelTool: 1, restartSubagent: 0, interrupt: 1 },
        checkpoints: 4,
      },
      jobs: {
        queued: 1,
        running: 2,
        failed: 3,
        succeeded: 4,
        lockWaitMs: { total: 120000, max: 60000, p95: 60000 },
        longestWait: { jobID: "job_1", lane: "cargo:test", waitedMs: 60000 },
      },
      usage: {
        steps: { total: 180, perSession: { ses_b: 60, ses_a: 120 }, extensions: 2, limitHits: 1 },
        tokens: {
          input: 1370000,
          output: 42000,
          bySession: { ses_b: { input: 10, output: 5 }, ses_a: { input: 900000, output: 30000 } },
        },
        context: { compactions: 3, peakTokens: 142000 },
      },
      resources: { diskFreeBytes: 96636764160, ramAvailableBytes: 4294967296, activeTargetDirs: ["/repo/target"] },
      warnings: [
        { code: "policy_denial_pattern", severity: "warn", message: "3 denials share reason", count: 3 },
        { code: "resources_low", severity: "critical", message: "low disk" },
        { code: "weird", severity: "warn", message: "unknown severity is a warning" },
      ],
    })
  })

  test("omits optional fields when absent and defaults missing sections", () => {
    const parsed = parseSessionAuditReport({
      sessionID: "ses_1",
      scope: "session",
      generated: 10,
      policy: { denials: 1, byReason: { x: 1 }, recent: [{ reasonCode: "x", action: "a", resource: "r", created: 5 }] },
    })
    expect(parsed).toEqual(
      report({
        sessionID: "ses_1",
        scope: "session",
        generated: 10,
        policy: {
          denials: 1,
          byReason: { x: 1 },
          recent: [{ reasonCode: "x", action: "a", resource: "r", created: 5 }],
        },
      }),
    )
    const row = parsed?.policy.recent[0]
    expect(row && "tool" in row).toBe(false)
    expect(row && "alternative" in row).toBe(false)
    const jobs = parseSessionAuditReport({ sessionID: "ses_1", jobs: { queued: 1 } })
    expect(jobs?.jobs.longestWait).toBeUndefined()
    expect(jobs && "longestWait" in jobs.jobs).toBe(false)
    expect(jobs?.jobs.lockWaitMs).toEqual({ total: 0, max: 0, p95: 0 })
    const resources = parseSessionAuditReport({ sessionID: "ses_1", resources: {} })
    expect(resources?.resources).toEqual({})
  })

  test("tolerates malformed sections and rejects bodies without a session id", () => {
    expect(parseSessionAuditReport({ sessionID: "ses_1", policy: "bad", warnings: "bad", resources: null })).toEqual(
      report({ sessionID: "ses_1", generated: 0 }),
    )
    expect(parseSessionAuditReport({ sessionID: "ses_1", warnings: [{ code: "x", severity: "critical" }] })?.warnings).toEqual([
      { code: "x", severity: "critical", message: "" },
    ])
    expect(parseSessionAuditReport({ sessionID: "ses_1", usage: { tokens: { bySession: { ses_a: 42 } } } })?.usage.tokens).toEqual({
      input: 0,
      output: 0,
      bySession: { ses_a: { input: 42, output: 0 } },
    })
    expect(parseSessionAuditReport(undefined)).toBeUndefined()
    expect(parseSessionAuditReport(null)).toBeUndefined()
    expect(parseSessionAuditReport([])).toBeUndefined()
    expect(parseSessionAuditReport("report")).toBeUndefined()
    expect(parseSessionAuditReport({})).toBeUndefined()
    expect(parseSessionAuditReport({ sessionID: "" })).toBeUndefined()
    expect(parseSessionAuditReport({ sessionID: 3, scope: "tree" })).toBeUndefined()
  })
})

describe("fetchSessionAudit", () => {
  test("requests the session audit route with scope, auth and parses the report", async () => {
    const requests: Array<{ url: string; method?: string; authorization: string | null; accept: string | null }> = []
    const fetcher = (async (input: URL | RequestInfo, init?: RequestInit) => {
      const request = input instanceof Request ? input : new Request(input, init)
      requests.push({
        url: request.url,
        method: request.method,
        authorization: request.headers.get("authorization"),
        accept: request.headers.get("accept"),
      })
      return Response.json({ ...full, unknownTop: 1 })
    }) as typeof globalThis.fetch

    const result = await fetchSessionAudit({
      url: "http://server.test/",
      password: "secret",
      sessionID: "ses_a/b",
      fetch: fetcher,
    })

    expect(result.kind).toBe("ok")
    if (result.kind === "ok") expect(result.report.sessionID).toBe("ses_root")
    expect(requests).toEqual([
      {
        url: "http://server.test/api/session/ses_a%2Fb/audit?scope=tree",
        method: "GET",
        authorization: `Basic ${btoa("opencode:secret")}`,
        accept: "application/json",
      },
    ])
  })

  test("passes scope and since, and omits auth without a password", async () => {
    const urls: string[] = []
    const authorizations: Array<string | null> = []
    const fetcher = (async (input: URL | RequestInfo, init?: RequestInit) => {
      const request = input instanceof Request ? input : new Request(input, init)
      urls.push(request.url)
      authorizations.push(request.headers.get("authorization"))
      return Response.json(report())
    }) as typeof globalThis.fetch

    await fetchSessionAudit({ url: "http://server.test", sessionID: "ses_1", scope: "session", since: 1234.9, fetch: fetcher })
    expect(urls).toEqual(["http://server.test/api/session/ses_1/audit?scope=session&since=1234"])
    expect(authorizations).toEqual([null])
  })

  test("distinguishes unavailable (503/405) from error (404/500/network/malformed)", async () => {
    const fetchOf = (run: () => Promise<Response>) => run as unknown as typeof globalThis.fetch
    const respond = (status: number, body: unknown) => fetchOf(async () => new Response(JSON.stringify(body), { status }))

    expect(
      await fetchSessionAudit({
        url: "http://server.test",
        sessionID: "ses_1",
        fetch: respond(503, { _tag: "ServiceUnavailableError", message: "runtime not attached" }),
      }),
    ).toEqual({ kind: "unavailable", reason: "runtime not attached" })

    expect(
      await fetchSessionAudit({
        url: "http://server.test",
        sessionID: "ses_1",
        fetch: fetchOf(async () => new Response("", { status: 405 })),
      }),
    ).toEqual({ kind: "unavailable", reason: "Session audit is not available on this server" })

    expect(
      await fetchSessionAudit({
        url: "http://server.test",
        sessionID: "ses_1",
        fetch: respond(404, { _tag: "SessionNotFoundError", message: "Session not found: ses_1" }),
      }),
    ).toEqual({ kind: "error", status: 404, message: "Session not found: ses_1" })

    expect(
      await fetchSessionAudit({
        url: "http://server.test",
        sessionID: "ses_1",
        fetch: respond(500, { message: "boom" }),
      }),
    ).toEqual({ kind: "error", status: 500, message: "boom" })

    expect(
      await fetchSessionAudit({
        url: "http://server.test",
        sessionID: "ses_1",
        fetch: fetchOf(async () => {
          throw new TypeError("fetch failed")
        }),
      }),
    ).toEqual({ kind: "error", message: "fetch failed" })

    expect(
      await fetchSessionAudit({
        url: "http://server.test",
        sessionID: "ses_1",
        fetch: fetchOf(async () => new Response("not json", { status: 200 })),
      }),
    ).toEqual({ kind: "error", message: "Malformed session audit response" })

    expect(
      await fetchSessionAudit({
        url: "http://server.test",
        sessionID: "ses_1",
        fetch: respond(200, { policy: { denials: 1 } }),
      }),
    ).toEqual({ kind: "error", message: "Malformed session audit response" })
  })
})

describe("deterministic audit formatting", () => {
  test.each([
    [0, "0 B"],
    [1023, "1023 B"],
    [1024, "1 KiB"],
    [1536, "1.5 KiB"],
    [1048575, "1 MiB"],
    [1048576, "1 MiB"],
    [96636764160, "90 GiB"],
    [4294967296, "4 GiB"],
    [undefined, "—"],
    [Number.NaN, "—"],
    [-1, "—"],
  ])("formatBytes(%p) = %p", (value, expected) => expect(formatBytes(value)).toBe(expected))

  test.each([
    [0, "0ms"],
    [250, "250ms"],
    [999, "999ms"],
    [1000, "1s"],
    [1500, "1.5s"],
    [1234, "1.23s"],
    [60000, "1m"],
    [90000, "1m 30s"],
    [3599000, "59m 59s"],
    [3600000, "1h"],
    [3900000, "1h 5m"],
    [undefined, "—"],
    [-1, "—"],
  ])("formatDurationMs(%p) = %p", (value, expected) => expect(formatDurationMs(value)).toBe(expected))

  test("formats epoch milliseconds as deterministic UTC timestamps", () => {
    expect(formatEpochMs(0)).toBe("1970-01-01T00:00:00Z")
    expect(formatEpochMs(1760000000000)).toBe("2025-10-09T08:53:20Z")
    expect(formatEpochMs(1760000000100)).toBe("2025-10-09T08:53:20.100Z")
    expect(formatEpochMs(undefined)).toBe("—")
    expect(formatEpochMs(Number.NaN)).toBe("—")
  })

  test("orders count entries and map keys deterministically", () => {
    expect(countEntries({ b: 2, a: 2, c: 5 })).toEqual([
      ["c", 5],
      ["a", 2],
      ["b", 2],
    ])
    expect(sortedKeys({ ses_b: 1, ses_a: 2 })).toEqual(["ses_a", "ses_b"])
  })
})
