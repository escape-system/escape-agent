import { describe, expect, test } from "bun:test"
import {
  isExternalAuthBusy,
  isExternalInstallBusy,
  parseExternalAgentsEnvelope,
} from "./external-agents-api"

describe("parseExternalAgentsEnvelope", () => {
  test("parses valid EscapeTypes ExternalAgentStatus payloads including lifecycle fields", () => {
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
            installCommand: "npm install -g @agentclientprotocol/claude-agent-acp",
            installStrategy: "npm-package",
            npmPackage: "@agentclientprotocol/claude-agent-acp",
            companionNpmPackages: ["@anthropic-ai/claude-code"],
            loginCommand: "claude login",
            docsUrl: "https://docs.anthropic.com",
            supportsProfiles: true,
            tosSafe: true,
            controlPlaneRoute: "/api/agents/claude-acp",
            subscriptionPlans: ["Claude Pro / Max"],
            authMethods: [{ id: "cli", kind: "cli-login", label: "CLI Login" }],
          },
          availability: "auth-required",
          installed: true,
          binaryPath: "/tmp/agents/runtimes/claude-acp/node_modules/.bin/claude-agent-acp",
          installedVersion: "1.2.0",
          signedIn: false,
          activeProfileId: "work",
          profileCount: 1,
          canInstall: true,
          canUninstall: true,
          managedInstall: true,
          canManageProfiles: true,
          canRefreshUsage: false,
          install: {
            phase: "installing",
            supported: true,
            strategy: "npm-package",
            logTail: "added 1 package",
          },
          authFlow: {
            status: "pending",
            profileId: "work",
            authUrl: "https://claude.ai/oauth/test",
            userCode: "ABCD-1234",
            interactive: true,
            outputLines: ["Open link to continue"],
            message: "Open sign-in page",
          },
          usage: {
            available: true,
            checkedAt: 1798800000000,
            planType: "plus",
            windows: [{ id: "codex-primary", label: "Codex primary (5h)", usedPercent: 35 }],
          },
          profiles: [
            {
              id: "work",
              label: "Work",
              active: true,
              signedIn: false,
              createdAt: 1798800000000,
            },
          ],
        },
        { bad: true },
      ],
    })

    expect(parsed).toHaveLength(1)
    expect(parsed?.[0]?.descriptor.id).toBe("claude-acp")
    expect(parsed?.[0]?.descriptor.installCommand).toBe("npm install -g @agentclientprotocol/claude-agent-acp")
    expect(parsed?.[0]?.managedInstall).toBe(true)
    expect(parsed?.[0]?.canUninstall).toBe(true)
    expect(isExternalInstallBusy(parsed?.[0]?.install?.phase)).toBe(true)
    expect(isExternalAuthBusy(parsed?.[0]?.authFlow?.status)).toBe(true)
    expect(parsed?.[0]?.authFlow?.userCode).toBe("ABCD-1234")
    expect(parsed?.[0]?.authFlow?.interactive).toBe(true)
    expect(parsed?.[0]?.authFlow?.outputLines).toEqual(["Open link to continue"])
    expect(parsed?.[0]?.usage?.planType).toBe("plus")
    expect(parsed?.[0]?.usage?.windows[0]?.usedPercent).toBe(35)
    expect(parsed?.[0]?.descriptor.companionNpmPackages).toEqual(["@anthropic-ai/claude-code"])
    expect(parsed?.[0]?.profiles?.[0]?.id).toBe("work")
  })

  test("returns undefined when envelope lacks data array", () => {
    expect(parseExternalAgentsEnvelope({})).toBeUndefined()
    expect(parseExternalAgentsEnvelope(null)).toBeUndefined()
    expect(isExternalInstallBusy("installed")).toBe(false)
    expect(isExternalAuthBusy("succeeded")).toBe(false)
  })
})
