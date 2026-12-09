import { describe, expect, test } from "bun:test"
import { isInstallBusy, parseAcpStatus } from "./acp-api"

describe("parseAcpStatus", () => {
  test("parses complete ACP status with clamped usage percentages and profile pool", () => {
    const parsed = parseAcpStatus({
      available: true,
      executable: "/managed/agy",
      source: "managed",
      version: "1.5.22",
      connected: true,
      signedIn: true,
      authMethod: "oauth-personal",
      activeProfileId: "work",
      profiles: [
        {
          id: "default",
          label: "Personal",
          authMethod: "oauth-personal",
          signedIn: true,
          coolingDown: true,
          cooldownRemainingSecs: 42,
        },
        {
          id: "work",
          label: "Work",
          authMethod: "oauth-business",
          signedIn: true,
          coolingDown: false,
        },
      ],
      install: {
        phase: "installed",
        supported: true,
        active_version: "1.5.22",
      },
      authFlow: {
        status: "authenticated",
        method: "oauth-personal",
      },
      sessions: [{ sessionId: "ses_1", cwd: "/repo", modeId: "default", broken: false }],
      pendingPermissions: [
        {
          requestId: "perm_1",
          sessionId: "ses_1",
          toolCallId: "tc_1",
          title: "Run cargo test",
          kind: "execute",
          command: "cargo test --workspace",
          options: [{ optionId: "allow_once", name: "Allow once", kind: "allow_once" }],
        },
      ],
      pendingQuestions: [],
      usage: {
        available: true,
        checked_at: "2026-12-09T00:00:00Z",
        windows: [
          { id: "gem-5h", kind: "session", label: "Gemini 5h", used_percent: 125 },
          { id: "gem-wk", kind: "weekly", label: "Gemini 7d", used_percent: -5 },
        ],
      },
    })

    expect(parsed).toBeDefined()
    expect(parsed?.version).toBe("1.5.22")
    expect(parsed?.activeProfileId).toBe("work")
    expect(parsed?.profiles.length).toBe(2)
    expect(parsed?.profiles[0]?.coolingDown).toBe(true)
    expect(parsed?.profiles[0]?.cooldownRemainingSecs).toBe(42)
    expect(parsed?.pendingPermissions[0]?.command).toBe("cargo test --workspace")
    expect(parsed?.usage?.windows[0]?.used_percent).toBe(100)
    expect(parsed?.usage?.windows[1]?.used_percent).toBe(0)
  })

  test("identifies busy install phases cleanly", () => {
    expect(isInstallBusy("downloading")).toBe(true)
    expect(isInstallBusy("extracting")).toBe(true)
    expect(isInstallBusy("installed")).toBe(false)
    expect(isInstallBusy(undefined)).toBe(false)
  })
})
