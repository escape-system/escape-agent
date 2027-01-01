import { describe, expect, test } from "bun:test"
import {
  EXTERNAL_AGENT_EVENTS,
  formatBytes,
  formatVersionBadge,
  resolveVendorIconId,
  vendorInitials,
} from "./external-agent-helpers"

describe("external-agent-helpers", () => {
  test("normalizes version banners without double v prefix", () => {
    expect(formatVersionBadge("1.4.2")).toBe("v1.4.2")
    expect(formatVersionBadge("v2.0.1")).toBe("v2.0.1")
    expect(formatVersionBadge("claude-agent-acp 1.4.2")).toBe("v1.4.2")
    expect(formatVersionBadge("   ")).toBeUndefined()
    expect(formatVersionBadge(undefined)).toBeUndefined()
  })

  test("formats bytes, vendor icons, initials, and event constants", () => {
    expect(formatBytes(512)).toBe("512 B")
    expect(formatBytes(2048)).toBe("2 KB")
    expect(formatBytes(5 * 1024 * 1024)).toBe("5.0 MiB")
    expect(resolveVendorIconId("openai")).toBe("openai")
    expect(resolveVendorIconId("unknown-vendor")).toBeUndefined()
    expect(vendorInitials("Goose CLI (ACP)")).toBe("GC")
    expect(EXTERNAL_AGENT_EVENTS.USAGE_UPDATED).toBe("external_agent.usage_updated")
  })
})
