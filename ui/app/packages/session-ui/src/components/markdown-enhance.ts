// Study-grade Markdown enhancements:
// - GFM callout/alert cards (`> [!NOTE]`, `TIP`, `IMPORTANT`, `WARNING`, `CAUTION`)
// - Upstream `table_fmt.rs` readability pass (short-header nowrap, numeric right-align, unit binding)
// - Interactive table toolbar (Copy TSV, Copy CSV, Fullscreen Viewer with live search & sort)
// - Delegated column sorting (asc -> desc -> original, numeric-aware)

import { downloadTextFile } from "./markdown-diagram-preview"

const CALLOUT_REGEX = /^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\](?:[ \t]*\r?\n|$)/i

const CALLOUT_TITLES: Record<string, string> = {
  note: "Note",
  tip: "Tip",
  important: "Important",
  warning: "Warning",
  caution: "Caution",
}

const CALLOUT_ICONS: Record<string, string> = {
  note: "M8 1.5a6.5 6.5 0 1 0 0 13 6.5 6.5 0 0 0 0-13ZM8 5v.5M8 7.5v3.5",
  tip: "M6 12.5h4M6.5 14h3M8 2a4 4 0 0 0-2.5 7.1c.4.3.7.8.8 1.4h3.4c.1-.6.4-1.1.8-1.4A4 4 0 0 0 8 2Z",
  important: "M8 2 14.5 13.5h-13L8 2ZM8 6.5v3.5M8 11.75v.25",
  warning: "M8 2 14.5 13.5h-13L8 2ZM8 6.5v3.5M8 11.75v.25",
  caution: "M5.3 1.5h5.4l3.8 3.8v5.4l-3.8 3.8H5.3l-3.8-3.8V5.3l3.8-3.8ZM8 5v3.8M8 11.1v.2",
}

const NUMERIC_CELL_REGEX =
  /^[+\-−~≈<>≤≥$€£₺¥]?\s*\d[\d,.\s]*(?:%|°|×|x)?(?:\s*(?:KiB|MiB|GiB|TiB|KB|MB|GB|TB|ms|µs|us|ns|sec|s|min|hr|h|px|pt|fps|Hz|kHz|MHz|GHz|dB|Ω|V|A|W|J|N|Pa|K|m|cm|mm|km|kg|g|mol))?$/

const UNIT_PAIR_REGEX =
  /(\d(?:[\d,.]*\d)?)\s+(KiB|MiB|GiB|TiB|KB|MB|GB|TB|ms|µs|us|ns|sec|min|hr|px|pt|fps|Hz|kHz|MHz|GHz)\b/g

const SVG_NS = "http://www.w3.org/2000/svg"

function createIcon(pathData: string): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg")
  svg.setAttribute("width", "14")
  svg.setAttribute("height", "14")
  svg.setAttribute("viewBox", "0 0 16 16")
  svg.setAttribute("fill", "none")
  svg.setAttribute("aria-hidden", "true")
  const path = document.createElementNS(SVG_NS, "path")
  path.setAttribute("d", pathData)
  path.setAttribute("stroke", "currentColor")
  path.setAttribute("stroke-width", "1.4")
  path.setAttribute("stroke-linecap", "round")
  path.setAttribute("stroke-linejoin", "round")
  svg.appendChild(path)
  return svg
}

/** Transforms GitHub-style `> [!NOTE]` / `TIP` / `IMPORTANT` / `WARNING` / `CAUTION` blockquotes into callout cards. */
export function enhanceCallouts(root: Element) {
  root.querySelectorAll("blockquote").forEach((quote) => {
    if (quote.hasAttribute("data-callout")) return
    const firstP = Array.from(quote.children).find((el) => el.tagName === "P")
    if (!firstP) return
    const firstNode = firstP.firstChild
    if (!(firstNode instanceof Text)) return
    const match = firstNode.data.match(CALLOUT_REGEX)
    if (!match) return

    const kind = match[1].toLowerCase()
    quote.setAttribute("data-callout", kind)

    const remainder = firstNode.data.slice(match[0].length)
    if (remainder) {
      firstNode.data = remainder
    } else {
      firstNode.remove()
      if (firstP.firstChild instanceof HTMLBRElement) firstP.firstChild.remove()
      if (!firstP.hasChildNodes()) firstP.remove()
    }

    const title = document.createElement("div")
    title.className = "md-callout-title"
    title.append(createIcon(CALLOUT_ICONS[kind] ?? CALLOUT_ICONS.note))
    const label = document.createElement("span")
    label.textContent = CALLOUT_TITLES[kind] ?? kind
    title.append(label)
    quote.insertBefore(title, quote.firstChild)
  })
}

function bindUnitsInElement(cell: Element) {
  const walker = document.createTreeWalker(cell, NodeFilter.SHOW_TEXT)
  const targets: Text[] = []
  let current = walker.nextNode()
  while (current) {
    const parent = current.parentElement
    if (
      current instanceof Text &&
      parent &&
      !parent.closest("code, a, .katex, .md-nowrap") &&
      UNIT_PAIR_REGEX.test(current.data)
    ) {
      UNIT_PAIR_REGEX.lastIndex = 0
      targets.push(current)
    }
    UNIT_PAIR_REGEX.lastIndex = 0
    current = walker.nextNode()
  }

  for (const node of targets) {
    const text = node.data
    const frag = document.createDocumentFragment()
    let last = 0
    UNIT_PAIR_REGEX.lastIndex = 0
    let match = UNIT_PAIR_REGEX.exec(text)
    while (match) {
      if (match.index > last) frag.append(text.slice(last, match.index))
      const span = document.createElement("span")
      span.className = "md-nowrap"
      span.textContent = match[0]
      frag.append(span)
      last = match.index + match[0].length
      match = UNIT_PAIR_REGEX.exec(text)
    }
    if (last < text.length) frag.append(text.slice(last))
    node.replaceWith(frag)
  }
}

function bodyRowsOf(table: HTMLTableElement): HTMLTableRowElement[] {
  const tbody = table.querySelector("tbody")
  return tbody ? Array.from(tbody.querySelectorAll<HTMLTableRowElement>(":scope > tr")) : []
}

function rowCellsOf(row: HTMLTableRowElement): HTMLTableCellElement[] {
  return Array.from(row.querySelectorAll<HTMLTableCellElement>(":scope > th, :scope > td"))
}

function isSimpleTable(table: HTMLTableElement): boolean {
  const rows = bodyRowsOf(table)
  if (rows.length < 2) return false
  for (const cell of Array.from(table.querySelectorAll("th, td"))) {
    const td = cell as HTMLTableCellElement
    if (td.colSpan > 1 || td.rowSpan > 1) return false
  }
  return true
}

function applyTableReadability(table: HTMLTableElement) {
  const headers = Array.from(table.querySelectorAll<HTMLTableCellElement>("thead th"))
  const rows = bodyRowsOf(table)

  for (const th of headers) {
    const text = (th.textContent ?? "").trim()
    if (text.length > 0 && text.length <= 16 && !th.querySelector("code, a, br")) {
      th.setAttribute("data-md-nowrap", "")
    }
  }

  if (rows.length > 0 && headers.length > 0 && isSimpleTable(table)) {
    headers.forEach((th, colIdx) => {
      const explicit = th.style.textAlign || th.getAttribute("align")
      let nonEmpty = 0
      let numeric = 0
      for (const row of rows) {
        const cell = rowCellsOf(row)[colIdx]
        if (!cell) continue
        const text = (cell.textContent ?? "").trim()
        if (!text || text === "—" || text === "-" || text === "N/A") continue
        nonEmpty++
        if (NUMERIC_CELL_REGEX.test(text)) numeric++
      }
      if (!explicit && nonEmpty > 0 && numeric / nonEmpty >= 0.65) {
        th.setAttribute("data-md-align", "right")
        for (const row of rows) rowCellsOf(row)[colIdx]?.setAttribute("data-md-align", "right")
      }
    })
  }

  for (const row of rows) {
    for (const cell of rowCellsOf(row)) {
      bindUnitsInElement(cell)
    }
  }

  if (isSimpleTable(table)) {
    table.setAttribute("data-md-sortable", "")
    headers.forEach((th) => {
      th.setAttribute("role", "columnheader")
      th.setAttribute("tabindex", "0")
      th.setAttribute("aria-sort", "none")
      th.setAttribute("title", "Click to sort column")
    })
  }
}

function makeTableAction(action: string, label: string, title: string): HTMLButtonElement {
  const btn = document.createElement("button")
  btn.type = "button"
  btn.dataset.tableAction = action
  btn.textContent = label
  btn.title = title
  btn.setAttribute("aria-label", title)
  return btn
}

function createTableToolbar(): HTMLDivElement {
  const bar = document.createElement("div")
  bar.dataset.slot = "markdown-table-toolbar"
  bar.append(
    makeTableAction("tsv", "TSV", "Copy table as TSV (Excel / Sheets / Notion)"),
    makeTableAction("csv", "CSV", "Copy table as CSV"),
    makeTableAction("expand", "⤢", "Open table viewer (search & sort)"),
  )
  return bar
}

/** Wraps GFM tables in a scrollable frame with readability formatting and action toolbar. */
export function enhanceTables(root: Element) {
  root.querySelectorAll("table").forEach((table) => {
    if (table.closest('[data-component="markdown-table"]')) return
    applyTableReadability(table)
    const wrapper = document.createElement("div")
    wrapper.dataset.component = "markdown-table"
    const scroll = document.createElement("div")
    scroll.dataset.slot = "markdown-table-scroll"
    table.replaceWith(wrapper)
    scroll.appendChild(table)
    wrapper.append(createTableToolbar(), scroll)
  })
}

function tableMatrix(table: HTMLTableElement): string[][] {
  return Array.from(table.querySelectorAll<HTMLTableRowElement>("tr")).map((row) =>
    rowCellsOf(row).map((cell) => (cell.textContent ?? "").replace(/\s+/g, " ").trim()),
  )
}

function escapeCsvCell(value: string): string {
  if (/[",\n\r]/.test(value)) return `"${value.replace(/"/g, '""')}"`
  return value
}

export function serializeTableTsv(table: HTMLTableElement): string {
  return tableMatrix(table)
    .map((row) => row.map((cell) => cell.replace(/[\t\r\n]+/g, " ")).join("\t"))
    .join("\n")
}

export function serializeTableCsv(table: HTMLTableElement): string {
  return tableMatrix(table)
    .map((row) => row.map(escapeCsvCell).join(","))
    .join("\n")
}

const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" })

function parseComparableNumber(text: string): number | undefined {
  const cleaned = text
    .trim()
    .replace(/^[~≈<>≤≥$€£₺¥\s]+/, "")
    .replace(/−/g, "-")
    .replace(/,/g, "")
  const match = cleaned.match(/^([+-]?\d+(?:\.\d+)?)/)
  if (!match) return undefined
  const num = Number(match[1])
  return Number.isFinite(num) ? num : undefined
}

function sortTableByColumn(table: HTMLTableElement, colIdx: number) {
  const tbody = table.querySelector("tbody")
  if (!tbody || !isSimpleTable(table)) return
  const headers = Array.from(table.querySelectorAll<HTMLTableCellElement>("thead th"))
  const target = headers[colIdx]
  if (!target) return

  const rows = bodyRowsOf(table)
  rows.forEach((row, index) => {
    if (!row.dataset.mdOrigIndex) row.dataset.mdOrigIndex = String(index)
  })

  const current = target.getAttribute("aria-sort")
  const next = current === "ascending" ? "descending" : current === "descending" ? "none" : "ascending"

  headers.forEach((th) => th.setAttribute("aria-sort", "none"))
  target.setAttribute("aria-sort", next)

  rows.sort((a, b) => {
    if (next === "none") {
      return Number(a.dataset.mdOrigIndex ?? 0) - Number(b.dataset.mdOrigIndex ?? 0)
    }
    const ta = (rowCellsOf(a)[colIdx]?.textContent ?? "").trim()
    const tb = (rowCellsOf(b)[colIdx]?.textContent ?? "").trim()
    const na = parseComparableNumber(ta)
    const nb = parseComparableNumber(tb)
    const cmp = na !== undefined && nb !== undefined && na !== nb ? na - nb : collator.compare(ta, tb)
    return next === "ascending" ? cmp : -cmp
  })

  const frag = document.createDocumentFragment()
  rows.forEach((row) => frag.appendChild(row))
  tbody.appendChild(frag)
}

function flashButtonLabel(button: HTMLElement, text: string) {
  const original = button.dataset.origLabel ?? button.textContent ?? ""
  button.dataset.origLabel = original
  button.textContent = text
  button.dataset.copied = "true"
  setTimeout(() => {
    button.textContent = original
    delete button.dataset.copied
  }, 1500)
}

export function openTableLightbox(sourceTable: HTMLTableElement) {
  if (typeof document === "undefined") return
  const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null
  const table = sourceTable.cloneNode(true) as HTMLTableElement

  const backdrop = document.createElement("div")
  backdrop.dataset.component = "markdown-table-lightbox"
  backdrop.setAttribute("role", "dialog")
  backdrop.setAttribute("aria-modal", "true")
  backdrop.setAttribute("aria-label", "Table viewer")

  const panel = document.createElement("div")
  panel.dataset.slot = "table-lightbox-panel"

  const header = document.createElement("div")
  header.dataset.slot = "table-lightbox-header"

  const search = document.createElement("input")
  search.type = "search"
  search.placeholder = "Filter rows…"
  search.setAttribute("aria-label", "Filter table rows")
  search.dataset.slot = "table-lightbox-search"

  const count = document.createElement("span")
  count.dataset.slot = "table-lightbox-count"

  const copyTsv = makeTableAction("tsv", "Copy TSV", "Copy visible table as TSV")
  const copyCsv = makeTableAction("csv", "Copy CSV", "Copy visible table as CSV")
  const downloadCsv = makeTableAction("download", "CSV ↓", "Download CSV file")
  const closeBtn = makeTableAction("close", "✕", "Close (Escape)")

  const body = document.createElement("div")
  body.dataset.slot = "table-lightbox-body"
  body.appendChild(table)

  header.append(search, count, copyTsv, copyCsv, downloadCsv, closeBtn)
  panel.append(header, body)
  backdrop.append(panel)
  document.body.append(backdrop)

  const tbody = table.querySelector("tbody")
  const totalRows = tbody ? bodyRowsOf(table).length : 0
  const updateCount = (visible: number) => {
    count.textContent = totalRows ? `${visible}/${totalRows}` : ""
  }
  updateCount(totalRows)

  const filterRows = () => {
    if (!tbody) return
    const q = search.value.trim().toLowerCase()
    let visible = 0
    for (const row of bodyRowsOf(table)) {
      const match = !q || (row.textContent ?? "").toLowerCase().includes(q)
      row.hidden = !match
      if (match) visible++
    }
    updateCount(visible)
  }

  search.addEventListener("input", filterRows)
  copyTsv.addEventListener("click", () => {
    void navigator.clipboard?.writeText(serializeTableTsv(table)).then(() => flashButtonLabel(copyTsv, "Copied"))
  })
  copyCsv.addEventListener("click", () => {
    void navigator.clipboard?.writeText(serializeTableCsv(table)).then(() => flashButtonLabel(copyCsv, "Copied"))
  })
  downloadCsv.addEventListener("click", () => {
    downloadTextFile("table.csv", serializeTableCsv(table), "text/csv;charset=utf-8")
  })
  table.addEventListener("click", (event) => {
    const th = (event.target as Element | null)?.closest("thead th")
    if (th instanceof HTMLTableCellElement && table.contains(th)) {
      sortTableByColumn(table, th.cellIndex)
    }
  })

  const close = () => {
    window.removeEventListener("keydown", onKey, true)
    backdrop.remove()
    if (opener?.isConnected) opener.focus({ preventScroll: true })
  }
  const onKey = (event: KeyboardEvent) => {
    if (event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
      close()
    }
  }
  closeBtn.addEventListener("click", close)
  backdrop.addEventListener("click", (event) => {
    if (event.target === backdrop) close()
  })
  window.addEventListener("keydown", onKey, true)
  search.focus({ preventScroll: true })
}

/** Delegated table toolbar & sorting handler bound once per Markdown container. */
export function setupTableInteractions(root: HTMLDivElement): () => void {
  const onClick = (event: MouseEvent) => {
    const target = event.target as Element | null
    if (!target) return

    const actionBtn = target.closest<HTMLButtonElement>("[data-table-action]")
    if (actionBtn && root.contains(actionBtn)) {
      const table = actionBtn.closest('[data-component="markdown-table"]')?.querySelector("table")
      if (!(table instanceof HTMLTableElement)) return
      const action = actionBtn.dataset.tableAction
      if (action === "tsv") {
        void navigator.clipboard?.writeText(serializeTableTsv(table)).then(() => flashButtonLabel(actionBtn, "Copied"))
      } else if (action === "csv") {
        void navigator.clipboard?.writeText(serializeTableCsv(table)).then(() => flashButtonLabel(actionBtn, "Copied"))
      } else if (action === "expand") {
        openTableLightbox(table)
      }
      return
    }

    const th = target.closest<HTMLTableCellElement>('table[data-md-sortable] thead th')
    if (th && root.contains(th)) {
      if ((event.target as Element).closest("a, button")) return
      const table = th.closest("table")
      if (table instanceof HTMLTableElement) sortTableByColumn(table, th.cellIndex)
    }
  }

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key !== "Enter" && event.key !== " ") return
    const th = (event.target as Element | null)?.closest<HTMLTableCellElement>('table[data-md-sortable] thead th')
    if (!th || !root.contains(th)) return
    event.preventDefault()
    const table = th.closest("table")
    if (table instanceof HTMLTableElement) sortTableByColumn(table, th.cellIndex)
  }

  root.addEventListener("click", onClick)
  root.addEventListener("keydown", onKeyDown)
  return () => {
    root.removeEventListener("click", onClick)
    root.removeEventListener("keydown", onKeyDown)
  }
}
