import { GlobalRegistrator } from "@happy-dom/global-registrator"
import { afterAll, beforeAll, describe, expect, test } from "bun:test"
import { enhanceCallouts, enhanceTables, serializeTableCsv, serializeTableTsv } from "./markdown-enhance"

beforeAll(() => GlobalRegistrator.register())

afterAll(() => GlobalRegistrator.unregister())

describe("markdown-enhance", () => {
  test("converts GitHub-style callout blockquotes into themed callout cards", () => {
    const root = document.createElement("div")
    root.innerHTML = [
      "<blockquote><p>[!TIP]\nRemember the chain rule.</p></blockquote>",
      "<blockquote><p>[!WARNING]</p><p>Check division by zero.</p></blockquote>",
      "<blockquote><p>Ordinary quote.</p></blockquote>",
    ].join("")

    enhanceCallouts(root)

    const quotes = Array.from(root.querySelectorAll("blockquote"))
    expect(quotes[0]?.getAttribute("data-callout")).toBe("tip")
    expect(quotes[0]?.querySelector(".md-callout-title")?.textContent).toBe("Tip")
    expect(quotes[0]?.textContent).toContain("Remember the chain rule.")
    expect(quotes[0]?.textContent).not.toContain("[!TIP]")

    expect(quotes[1]?.getAttribute("data-callout")).toBe("warning")
    expect(quotes[1]?.querySelector(".md-callout-title")?.textContent).toBe("Warning")
    expect(quotes[1]?.textContent).toContain("Check division by zero.")

    expect(quotes[2]?.hasAttribute("data-callout")).toBe(false)
  })

  test("enhances tables with nowrap short headers, numeric right alignment, unit binding, and toolbar", () => {
    const root = document.createElement("div")
    root.innerHTML = `
      <table>
        <thead><tr><th>Algorithm</th><th>Time</th><th>Memory</th><th style="text-align:center">Grade</th></tr></thead>
        <tbody>
          <tr><td>Merge sort</td><td>12.5 ms</td><td>224 MB</td><td>9</td></tr>
          <tr><td>Quick sort</td><td>8.2 ms</td><td>64 MB</td><td>10</td></tr>
          <tr><td>Bubble sort</td><td>180 ms</td><td>1 MB</td><td>4</td></tr>
        </tbody>
      </table>
    `

    enhanceTables(root)

    const wrapper = root.querySelector('[data-component="markdown-table"]')
    expect(wrapper).not.toBeNull()
    expect(wrapper?.querySelector('[data-slot="markdown-table-toolbar"]')).not.toBeNull()

    const table = wrapper!.querySelector("table")!
    expect(table.hasAttribute("data-md-sortable")).toBe(true)

    const headers = Array.from(table.querySelectorAll("thead th"))
    expect(headers[0]?.hasAttribute("data-md-nowrap")).toBe(true)
    expect(headers[1]?.getAttribute("data-md-align")).toBe("right")
    expect(headers[2]?.getAttribute("data-md-align")).toBe("right")
    // Explicit alignment is preserved, never overridden.
    expect(headers[3]?.hasAttribute("data-md-align")).toBe(false)

    // Number + unit pair is bound in a nowrap span.
    const nowrapSpans = Array.from(table.querySelectorAll(".md-nowrap")).map((el) => el.textContent)
    expect(nowrapSpans).toContain("12.5 ms")
    expect(nowrapSpans).toContain("224 MB")

    // Idempotent second call does not double-wrap.
    enhanceTables(root)
    expect(root.querySelectorAll('[data-component="markdown-table"]')).toHaveLength(1)
  })

  test("serializes tables cleanly to TSV and RFC-4180 CSV", () => {
    const table = document.createElement("table")
    table.innerHTML = `
      <thead><tr><th>Concept</th><th>Note</th></tr></thead>
      <tbody><tr><td>O(n log n)</td><td>Fast, "stable" sort</td></tr></tbody>
    `
    expect(serializeTableTsv(table)).toBe('Concept\tNote\nO(n log n)\tFast, "stable" sort')
    expect(serializeTableCsv(table)).toBe('Concept,Note\nO(n log n),"Fast, ""stable"" sort"')
  })
})
