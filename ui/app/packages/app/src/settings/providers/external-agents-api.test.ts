import { describe, expect, test } from "bun:test"
import { parseExternalAgentsEnvelope } from "./external-agents-api"

describe("parseExternalAgentsEnvelope", () => {
  test("parses valid EscapeTypes ExternalAgentStatus payloads and skips malformed entries", () => {
    const parsed = parseExternalAgentsEnvelope({
      data: [
        {
          descriptor: {
            id: "claude-acp",
            providerId: "claude-acp",
            displayName: "Claude Code (ACP)",
            vendor: "Anthropic",
            kind: "claude-code",
            protocol: "acp-v1",
            description: "Official Claude Code subscription runtime",
            binaryNames: ["claude-agent-acp"],
            defaultArgs: [],
            loginCommand: "claude login",
            docsUrl: "https://docs.anthropic.com",
            tosSafe: true,
            controlPlaneRoute: "/api/agents/claude-acp",
            subscriptionPlans: ["Claude Pro / Max"],
            authMethods: [{ id: "cli", kind: "cli-login", label: "CLI Login" }],
          },
          availability: "auth-required",
          installed: true,
          binaryPath: "/usr/local/bin/claude-agent-acp",
          installedVersion: "1.2.0",
          signedIn: false,
          profileCount: 0,
          canInstall: false,
          canManageProfiles: false,
          canRefreshUsage: false,
        },
        { bad: true },
      ],
    })

    expect(parsed).toHaveLength(1)
    expect(parsed?.[0]?.descriptor.id).toBe("claude-acp")
    expect(parsed?.[0]?.availability).toBe("auth-required")
    expect(parsed?.[0]?.installedVersion).toBe("1.2.0")
    expect(parsed?.[0]?.descriptor.loginCommand).toBe("claude login")
  })

  test("returns undefined when envelope lacks data array", () => {
    expect(parseExternalAgentsEnvelope({})).toBeUndefined()
    expect(parseExternalAgentsEnvelope(null)).toBeUndefined()
  })
})
