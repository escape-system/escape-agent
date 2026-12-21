import { describe, expect, test } from "bun:test"
import { parseHandoffLevel } from "./handoff-dialog"

describe("parseHandoffLevel", () => {
  test("parses canonical values and aliases case-insensitively", () => {
    expect(parseHandoffLevel("low")).toBe("low")
    expect(parseHandoffLevel("Minimal")).toBe("low")
    expect(parseHandoffLevel("MID")).toBe("mid")
    expect(parseHandoffLevel("standard")).toBe("mid")
    expect(parseHandoffLevel("max")).toBe("max")
    expect(parseHandoffLevel("  full ")).toBe("max")
  })

  test("returns undefined for empty or unrecognized input", () => {
    expect(parseHandoffLevel()).toBeUndefined()
    expect(parseHandoffLevel("   ")).toBeUndefined()
    expect(parseHandoffLevel("turbo")).toBeUndefined()
  })
})
