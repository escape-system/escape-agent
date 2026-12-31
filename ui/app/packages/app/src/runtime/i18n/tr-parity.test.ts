import { describe, expect, test } from "bun:test"
import { dict as en } from "./en"
import { dict as tr } from "./tr"

function placeholders(template: string): string[] {
  return [...template.matchAll(/\{\{(\w+)\}\}/g)].map((match) => match[1]!).sort()
}

describe("Turkish i18n parity", () => {
  test("covers every English translation key with matching placeholders", () => {
    const enRecord = en as Record<string, string>
    const trRecord = tr as Record<string, string>

    const missing = Object.keys(enRecord).filter((key) => !(key in trRecord))
    expect(missing).toEqual([])

    const mismatchedPlaceholders: Array<{ key: string; en: string[]; tr: string[] }> = []
    for (const key of Object.keys(enRecord)) {
      const expected = placeholders(enRecord[key] ?? "")
      const actual = placeholders(trRecord[key] ?? "")
      if (expected.join(",") !== actual.join(",")) {
        mismatchedPlaceholders.push({ key, en: expected, tr: actual })
      }
    }

    expect(mismatchedPlaceholders).toEqual([])
  })
})
