import { describe, expect, test } from "bun:test"
import { resolveAgentRoleIcon, resolveProviderIconId } from "./agent-avatar"

describe("agent avatar helpers", () => {
  test("prefers model family logos for proxy providers", () => {
    expect(resolveProviderIconId("opencode-go", "deepseek-v4.1-flash")).toBe("deepseek")
    expect(resolveProviderIconId("openrouter", "anthropic/claude-sonnet-4")).toBe("anthropic")
    expect(resolveProviderIconId("opencode-go", "gemini-3-pro")).toBe("google")
    expect(resolveProviderIconId("openrouter", "openai/gpt-5")).toBe("openai")
    expect(resolveProviderIconId("opencode-go", "qwen3-coder")).toBe("alibaba")
  })

  test("falls back to known provider id or undefined", () => {
    expect(resolveProviderIconId("anthropic", undefined)).toBe("anthropic")
    expect(resolveProviderIconId("opencode-go", "custom-model")).toBe("opencode-go")
    expect(resolveProviderIconId("unknown-provider", "mystery-1")).toBeUndefined()
  })

  test("maps built-in agent roles to distinct icons", () => {
    expect(resolveAgentRoleIcon("explore")).toBe("magnifying-glass")
    expect(resolveAgentRoleIcon("heavy")).toBe("outline-brain")
    expect(resolveAgentRoleIcon("foreman")).toBe("outline-console")
    expect(resolveAgentRoleIcon("organizer")).toBe("branch")
    expect(resolveAgentRoleIcon("ui")).toBe("monitor")
    expect(resolveAgentRoleIcon("docs")).toBe("file-document")
    expect(resolveAgentRoleIcon("review")).toBe("review")
    expect(resolveAgentRoleIcon("architect")).toBe("grid-plus")
    expect(resolveAgentRoleIcon("general")).toBe("code-slash")
  })
})
