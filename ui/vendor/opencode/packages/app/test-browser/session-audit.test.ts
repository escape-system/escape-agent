import { afterEach, describe, expect, mock, test } from "bun:test"
import { createRequire } from "node:module"
import { render } from "solid-js/web"
import { dict } from "@/runtime/i18n/en"

// Bun does not compile Solid JSX. Compile the audit dialog's TSX with the same presets as Vite
// (the shared preload uses the hyperscript runtime, which is not reactive enough for the dialog).
const require = createRequire(import.meta.url)
const solid = createRequire(require.resolve("vite-plugin-solid"))
const { transformSync } = solid("@babel/core")

Bun.plugin.clearAll()
Bun.plugin({
  name: "session-audit-solid",
  setup(build) {
    build.onLoad({ filter: /[\\/]src[\\/]session[\\/]audit[\\/].+\.tsx$/ }, async (args) => ({
      contents: transformSync(await Bun.file(args.path).text(), {
        filename: args.path,
        presets: [solid.resolve("babel-preset-solid"), solid.resolve("@babel/preset-typescript")],
      }).code,
      loader: "js",
    }))
  },
})

const t = (key: string, params: Record<string, string> = {}) =>
  (dict[key as keyof typeof dict] ?? key).replace(/{{(\w+)}}/g, (_, name: string) => params[name] ?? "")

function appendChild(node: Node, value: unknown): void {
  if (value === null || value === undefined || value === false) return
  if (Array.isArray(value)) {
    for (const item of value) appendChild(node, item)
    return
  }
  const resolved = typeof value === "function" ? (value as () => unknown)() : value
  if (resolved !== value) {
    appendChild(node, resolved)
    return
  }
  if (resolved instanceof Node) {
    node.appendChild(resolved)
    return
  }
  node.appendChild(document.createTextNode(String(resolved)))
}

mock.module("@opencode/ui/dialog", () => {
  const slot = (tag: string, name: string) => (props: Record<string, unknown>) => {
    const node = document.createElement(tag)
    node.setAttribute("data-slot", name)
    if (typeof props.class === "string") node.className = props.class
    appendChild(node, props.children)
    return node
  }
  const Dialog = (props: Record<string, unknown>) => {
    const node = document.createElement("div")
    node.setAttribute("data-component", "dialog-v2")
    if (typeof props.containerClass === "string") node.className = props.containerClass
    appendChild(node, props.children)
    return node
  }
  const DialogTitleGroup = (props: Record<string, unknown>) => {
    const node = document.createElement("div")
    node.setAttribute("data-slot", "dialog-title-group")
    appendChild(node, props.title)
    appendChild(node, props.description)
    return node
  }
  return {
    Dialog,
    DialogHeader: slot("div", "dialog-header"),
    DialogBody: slot("div", "dialog-body"),
    DialogFooter: slot("div", "dialog-footer"),
    DialogTitleGroup,
  }
})

let closed = 0
const dialog = {
  close: () => {
    closed += 1
  },
  show: (_element: () => unknown) => undefined,
}

mock.module("@opencode/ui/context/dialog", () => ({ useDialog: () => dialog }))
mock.module("@/runtime/i18n/language", () => ({ useLanguage: () => ({ t }) }))
mock.module("@/runtime/server/client", () => ({
  useServerSDK: () => ({
    scope: "local",
    url: "http://server.test",
    http: { url: "http://server.test", password: "secret" },
  }),
}))
mock.module("@/runtime/platform/platform", () => ({
  usePlatform: () => ({ platform: "web", fetch: (input: URL, init?: RequestInit) => active.fetch(input, init) }),
}))

type RequestLog = { url: string; method?: string; authorization: string | null; accept: string | null }

const fullReport = {
  sessionID: "ses_root",
  scope: "tree",
  generated: 1760000000000,
  policy: {
    denials: 25,
    byReason: { shell_search_builtin_deny: 9, complex_side_effect_denied: 6 },
    recent: [
      {
        reasonCode: "shell_search_builtin_deny",
        action: "process.exec",
        resource: "rg foo",
        tool: "shell",
        alternative: { kind: "tool", tool: "code_intel", description: "Use structured search" },
        created: 1760000000100,
      },
    ],
  },
  verify: {
    nudges: 2,
    loops: 1,
    unverified: [
      {
        repoRoot: "/repo",
        snapshotHash: "abc123",
        files: ["src/a.ts", "src/b.ts"],
        failedVerifications: [
          {
            id: "ver_1",
            repoRoot: "/repo",
            snapshotHash: "abc123",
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
        snapshotHash: "abc123",
        command: "cargo check",
        status: "passed",
        exitCode: 0,
        durationMs: 900,
        created: 1760000000300,
      },
    ],
  },
  background: { requests: 3, noopRequests: 1, detachedWaits: 2, foregroundWaits: 0 },
  observer: {
    cancellations: 1,
    repairs: { notify: 1, steer: 2, requeue: 0, checkpoint: 1, cancelTool: 1, restartSubagent: 0, interrupt: 0 },
    checkpoints: 4,
  },
  jobs: {
    queued: 1,
    running: 2,
    failed: 1,
    succeeded: 5,
    lockWaitMs: { total: 120000, max: 60000, p95: 60000 },
    longestWait: { jobID: "job_lock", lane: "cargo:test", waitedMs: 60000 },
  },
  usage: {
    steps: { total: 180, perSession: { ses_root: 120, ses_child: 60 }, extensions: 2, limitHits: 0 },
    tokens: {
      input: 1370000,
      output: 42000,
      bySession: {
        ses_root: { input: 900000, output: 30000 },
        ses_child: { input: 470000, output: 12000 },
      },
    },
    context: { compactions: 3, peakTokens: 142000 },
  },
  resources: { diskFreeBytes: 96636764160, ramAvailableBytes: 4294967296, activeTargetDirs: ["/repo/target"] },
  warnings: [
    { code: "policy_denial_pattern", severity: "warn", message: "9 denials share reason shell_search_builtin_deny", count: 9 },
    { code: "resources_low", severity: "critical", message: "Low disk free space" },
  ],
  unknownTopLevel: { future: true },
}

const active: {
  requests: RequestLog[]
  fetch: (input: URL | RequestInfo, init?: RequestInit) => Promise<Response>
} = {
  requests: [],
  fetch: async () => Response.json(fullReport),
}

const hosts: HTMLElement[] = []
const disposers: Array<() => void> = []

afterEach(() => {
  for (const dispose of disposers.splice(0).reverse()) dispose()
  for (const host of hosts.splice(0)) host.remove()
  closed = 0
  active.requests = []
  active.fetch = async () => Response.json(fullReport)
})

function requestOf(input: URL | RequestInfo, init?: RequestInit): Request {
  return input instanceof Request ? input : new Request(input, init)
}

const recordFetch = (respond: (request: Request) => Promise<Response>) => {
  active.fetch = async (input, init) => {
    const request = requestOf(input, init)
    active.requests.push({
      url: request.url,
      method: request.method,
      authorization: request.headers.get("authorization"),
      accept: request.headers.get("accept"),
    })
    return respond(request)
  }
}

async function until(check: () => boolean, timeout = 2_000) {
  const deadline = Date.now() + timeout
  while (!check()) {
    if (Date.now() > deadline) throw new Error("Timed out waiting for condition")
    await new Promise((resolve) => setTimeout(resolve, 5))
  }
}

async function openAudit(sessionID = "ses_root") {
  let opened: (() => unknown) | undefined
  const handle = {
    show: (element: () => unknown) => {
      opened = element
    },
  }
  const { openSessionAuditDialog } = await import("@/session/audit/open")
  await openSessionAuditDialog(handle, sessionID)
  expect(opened).toBeDefined()
  const host = document.createElement("div")
  document.body.appendChild(host)
  hosts.push(host)
  const dispose = render(() => (opened as () => never)(), host)
  disposers.push(dispose)
  return host
}

describe("Session Audit dialog", () => {
  test("opens from the session menu, renders every section and warning banner, refreshes and closes", async () => {
    let release!: (response: Response) => void
    const first = new Promise<Response>((resolve) => {
      release = resolve
    })
    let calls = 0
    recordFetch(() => {
      calls += 1
      if (calls === 1) return first
      return Promise.resolve(
        Response.json({
          ...fullReport,
          policy: { denials: 0, byReason: {}, recent: [] },
          warnings: [],
          jobs: {
            ...fullReport.jobs,
            lockWaitMs: { total: 0, max: 0, p95: 0 },
            longestWait: undefined,
          },
        }),
      )
    })

    const host = await openAudit("ses_root")

    // Loading is surfaced while the first GET is in flight.
    expect(host.querySelector('[data-testid="session-audit-loading"]')).not.toBeNull()
    expect(host.querySelector<HTMLButtonElement>('[data-testid="session-audit-refresh"]')?.disabled).toBe(true)
    expect(active.requests).toEqual([
      {
        url: "http://server.test/api/session/ses_root/audit?scope=tree",
        method: "GET",
        authorization: `Basic ${btoa("opencode:secret")}`,
        accept: "application/json",
      },
    ])

    release(Response.json(fullReport))
    await until(() => host.querySelector('[data-testid="session-audit-report"]') !== null)

    const text = (selector: string) => host.querySelector(selector)?.textContent ?? ""
    expect(text('[data-testid="session-audit-meta"]')).toContain("2025-10-09T08:53:20Z")
    expect(text('[data-testid="session-audit-meta"]')).toContain("ses_root")

    // Warning banner: critical and warn rows are styled separately and unknown fields are ignored.
    const banner = host.querySelector('[data-testid="session-audit-warnings"]')
    expect(banner).not.toBeNull()
    const warnings = [...host.querySelectorAll<HTMLElement>('[data-testid="session-audit-warning"]')]
    expect(warnings.map((node) => [node.dataset.code, node.dataset.severity])).toEqual([
      ["policy_denial_pattern", "warn"],
      ["resources_low", "critical"],
    ])
    expect(warnings[0]?.textContent).toContain("×9")
    expect(warnings[1]?.textContent).toContain("Low disk free space")
    expect(warnings[1]?.classList.contains("text-v2-state-fg-danger")).toBe(true)

    // Deterministic section order and contents.
    const sections = [...host.querySelectorAll<HTMLElement>('[data-testid="session-audit-report"] > section')]
    expect(sections.map((node) => node.dataset.testid)).toEqual([
      "session-audit-warnings",
      "session-audit-policy",
      "session-audit-verify",
      "session-audit-background",
      "session-audit-observer",
      "session-audit-jobs",
      "session-audit-usage",
      "session-audit-resources",
    ])

    expect(text('[data-testid="session-audit-policy-row"]')).toContain("shell_search_builtin_deny")
    expect(text('[data-testid="session-audit-policy-row"]')).toContain("rg foo")
    expect(text('[data-testid="session-audit-policy-row"]')).toContain("shell")
    expect(text('[data-testid="session-audit-alternative"]')).toContain("code_intel")
    expect(text('[data-testid="session-audit-alternative"]')).toContain("Use structured search")
    expect(text('[data-testid="session-audit-alternative"]')).toContain("Kind: tool")
    expect(host.querySelectorAll('[data-testid="session-audit-policy-reason"]')).toHaveLength(2)

    expect(text('[data-testid="session-audit-unverified-repo"]')).toContain("/repo")
    expect(text('[data-testid="session-audit-unverified-repo"]')).toContain("abc123")
    expect(text('[data-testid="session-audit-unverified-files"]')).toContain("src/a.ts, src/b.ts")
    expect(text('[data-testid="session-audit-unverified-failed"]')).toContain("cargo test")
    expect(text('[data-testid="session-audit-verify-recent"]')).toContain("cargo check")

    expect(text('[data-testid="session-audit-background-requests"]')).toBe("3")
    expect(text('[data-testid="session-audit-background-noop"]')).toBe("1")
    expect(text('[data-testid="session-audit-background-detached"]')).toBe("2")
    expect(text('[data-testid="session-audit-background-foreground"]')).toBe("0")

    expect(text('[data-testid="session-audit-observer-cancellations"]')).toBe("1")
    expect(text('[data-testid="session-audit-observer-checkpoints"]')).toBe("4")
    expect(text('[data-testid="session-audit-repair-notify"]')).toBe("1")
    expect(text('[data-testid="session-audit-repair-steer"]')).toBe("2")
    expect(text('[data-testid="session-audit-repair-cancelTool"]')).toBe("1")

    expect(text('[data-testid="session-audit-jobs-queued"]')).toBe("1")
    expect(text('[data-testid="session-audit-jobs-running"]')).toBe("2")
    expect(text('[data-testid="session-audit-jobs-failed"]')).toBe("1")
    expect(text('[data-testid="session-audit-jobs-succeeded"]')).toBe("5")
    expect(text('[data-testid="session-audit-jobs-lock-total"]')).toBe("2m")
    expect(text('[data-testid="session-audit-jobs-lock-max"]')).toBe("1m")
    expect(text('[data-testid="session-audit-jobs-lock-p95"]')).toBe("1m")
    expect(text('[data-testid="session-audit-jobs-longest"]')).toContain("job_lock")
    expect(text('[data-testid="session-audit-jobs-longest"]')).toContain("cargo:test")
    expect(text('[data-testid="session-audit-jobs-longest"]')).toContain("1m")

    expect(text('[data-testid="session-audit-usage-steps-total"]')).toBe("180")
    expect(text('[data-testid="session-audit-usage-extensions"]')).toBe("2")
    expect(text('[data-testid="session-audit-usage-limit-hits"]')).toBe("0")
    expect(text('[data-testid="session-audit-usage-per-session"]')).toContain("ses_child")
    expect(text('[data-testid="session-audit-usage-tokens-input"]')).toBe("1370000")
    expect(text('[data-testid="session-audit-usage-tokens-output"]')).toBe("42000")
    expect(text('[data-testid="session-audit-usage-tokens-by-session"]')).toContain("ses_child")
    expect(text('[data-testid="session-audit-usage-compactions"]')).toBe("3")
    expect(text('[data-testid="session-audit-usage-peak-tokens"]')).toBe("142000")

    expect(text('[data-testid="session-audit-resources-disk"]')).toBe("90 GiB")
    expect(text('[data-testid="session-audit-resources-ram"]')).toBe("4 GiB")
    expect(text('[data-testid="session-audit-resources-target-dirs"]')).toContain("/repo/target")

    // Explicit Refresh fetches again and replaces the report.
    const refresh = host.querySelector<HTMLButtonElement>('[data-testid="session-audit-refresh"]')
    expect(refresh?.disabled).toBe(false)
    refresh?.click()
    await until(
      () =>
        host.querySelector('[data-testid="session-audit-warnings"]') === null &&
        host.querySelector('[data-testid="session-audit-policy-denials"]')?.textContent === "0",
    )
    expect(active.requests).toHaveLength(2)
    expect(text('[data-testid="session-audit-policy-denials"]')).toBe("0")
    expect(text('[data-testid="session-audit-jobs-longest"]')).toContain("None recorded")

    host.querySelector<HTMLButtonElement>('[data-testid="session-audit-close"]')?.click()
    expect(closed).toBe(1)
  })

  test("surfaces 404, 503, unavailable-route and network errors", async () => {
    const cases: Array<{ name: string; selector: string; expected: string; respond: () => Promise<Response> }> = [
      {
        name: "404",
        selector: '[data-testid="session-audit-error"]',
        expected: "Session not found: ses_missing",
        respond: async () =>
          new Response(JSON.stringify({ _tag: "SessionNotFoundError", message: "Session not found: ses_missing" }), {
            status: 404,
          }),
      },
      {
        name: "503",
        selector: '[data-testid="session-audit-unavailable"]',
        expected: "runtime not attached",
        respond: async () =>
          new Response(JSON.stringify({ _tag: "ServiceUnavailableError", message: "runtime not attached" }), {
            status: 503,
          }),
      },
      {
        name: "405",
        selector: '[data-testid="session-audit-unavailable"]',
        expected: "Session audit is not available on this server",
        respond: async () => new Response("", { status: 405 }),
      },
      {
        name: "network",
        selector: '[data-testid="session-audit-error"]',
        expected: "fetch failed",
        respond: async () => {
          throw new TypeError("fetch failed")
        },
      },
      {
        name: "malformed",
        selector: '[data-testid="session-audit-error"]',
        expected: "Malformed session audit response",
        respond: async () => new Response("not json", { status: 200 }),
      },
    ]

    for (const scenario of cases) {
      recordFetch(scenario.respond)
      const host = await openAudit("ses_missing")
      await until(() => host.querySelector(scenario.selector) !== null)
      const node = host.querySelector<HTMLElement>(scenario.selector)
      expect(node?.textContent, scenario.name).toContain(scenario.expected)
      expect(node?.getAttribute("role"), scenario.name).toBe("alert")
    }

    // An error state keeps a retry control that reloads from the route.
    active.requests = []
    recordFetch(async () => Promise.reject(new TypeError("offline")))
    const host = await openAudit("ses_root")
    await until(() => host.querySelector('[data-testid="session-audit-error"]') !== null)
    recordFetch(async () => Response.json(fullReport))
    host.querySelector<HTMLButtonElement>('[data-testid="session-audit-retry"]')?.click()
    await until(() => host.querySelector('[data-testid="session-audit-report"]') !== null)
    expect(active.requests).toHaveLength(2)
    expect(host.querySelector('[data-testid="session-audit-error"]')).toBeNull()
  })
})
