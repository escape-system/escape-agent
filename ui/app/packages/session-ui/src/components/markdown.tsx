import { useI18n } from "@escape/ui/context/i18n"
import { abort } from "@escape/util/abort"
import { checksum } from "@escape/util/encode"
import {
  type ComponentProps,
  createEffect,
  createResource,
  createSignal,
  createUniqueId,
  onCleanup,
  splitProps,
} from "solid-js"
import { isServer } from "solid-js/web"
import { canReusePendingBlock, completedProjection } from "./markdown-projection"
import type { Block, Projection } from "./markdown-stream"
import {
  disposeMarkdownProjection,
  disposeStreamingCode,
  highlightStreamingCode,
  MarkdownWorkerDisposedError,
  MarkdownWorkerSupersededError,
  MarkdownWorkerUnavailableError,
  projectMarkdown,
} from "./markdown-worker"
import { markdownBlockKey, type MarkdownToken } from "./markdown-worker-protocol"
import { shouldResetCodeTokens, type RenderedCodeState } from "./markdown-code-state"
import {
  getCachedMarkdown,
  getReadyMarkdown,
  renderCachedMarkdown,
  touchCachedMarkdown,
  type MarkdownCacheEntry,
} from "./markdown-cache"
import { inlineCodeKind } from "./markdown-inline-code-kind"
import { detectMermaidType, renderMermaidSvg } from "./markdown-mermaid"
import { downloadTextFile, openDiagramLightbox, serializeDiagramSvg } from "./markdown-diagram-preview"
import { enhanceCallouts, enhanceTables, setupTableInteractions } from "./markdown-enhance"
import { createMarkdownRenderer } from "./markdown-solid"
import {
  useMarkdown,
  type OpenMarkdownLocalFile,
  type ReadMarkdownImage,
  type MarkdownLocalFileExists,
} from "../context/markdown"
import { createMarkdownImages } from "./markdown-image"
import { createImagePreview } from "./image-preview"
import { setupFragmentLinks } from "./markdown-fragment-links"
import { markSessionLinks, setupSessionLinks } from "./markdown-session-links"
import { markdownClipboardHtml } from "./markdown-clipboard"

type RenderedBlock =
  | (MarkdownCacheEntry & { key: string; mode: Exclude<Block["mode"], "code"> })
  | {
      key: string
      mode: "code"
      raw: string
      hash: string
      language: string
      complete: boolean
      generation: number
      stable: MarkdownToken[]
      unstable: MarkdownToken[]
    }

type RenderResult = {
  text: string
  blocks: RenderedBlock[]
  ready: boolean
}

const renderedCodeTokens = new WeakMap<HTMLDivElement, RenderedCodeState>()

const renderedMarkdown = new WeakMap<
  HTMLDivElement,
  { renderer: ReturnType<typeof createMarkdownRenderer>; raw: string }
>()

type InlineCodeCheck = { pending?: Promise<void> }

const inlineCodeChecks = new WeakMap<HTMLDivElement, InlineCodeCheck>()

function escape(text: string) {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;")
}

function fallback(markdown: string) {
  return escape(markdown).replace(/\r\n?/g, "\n").replace(/\n/g, "<br>")
}

async function code(text: string, language: string | undefined, key: string, complete = false) {
  try {
    const result = await highlightStreamingCode(key, text, language ?? "text", complete)

    return {
      language: result.language,
      generation: result.generation,
      stable: result.stable,
      unstable: result.unstable,
    }
  } catch (error) {
    if (
      !(error instanceof MarkdownWorkerDisposedError) &&
      !(error instanceof MarkdownWorkerSupersededError) &&
      !(error instanceof MarkdownWorkerUnavailableError)
    )
      console.error("Markdown highlighting worker failed", error)

    const fallbackToken: MarkdownToken = [text, ""]

    return { language: language ?? "text", generation: 0, stable: [], unstable: [fallbackToken] }
  }
}

type CopyLabels = {
  copy: string
  copied: string
}

const SVG_NS = "http://www.w3.org/2000/svg"

function createSvgIcon(attrName: string, pathData: string) {
  const svg = document.createElementNS(SVG_NS, "svg")
  svg.setAttribute("data-slot", "icon-svg")
  svg.setAttribute(attrName, "")
  svg.setAttribute("width", "16")
  svg.setAttribute("height", "16")
  svg.setAttribute("viewBox", "0 0 16 16")
  svg.setAttribute("fill", "none")
  svg.setAttribute("aria-hidden", "true")
  const path = document.createElementNS(SVG_NS, "path")
  path.setAttribute("d", pathData)
  path.setAttribute("stroke", "currentColor")
  svg.appendChild(path)
  return svg
}

const urlPattern = /^https?:\/\/[^\s<>()`"']+$/

function codeUrl(text: string) {
  const href = text.trim().replace(/[),.;!?]+$/, "")

  if (!urlPattern.test(href)) return

  try {
    const url = new URL(href)

    return url.toString()
  } catch {
    return
  }
}

function createCopyButton(labels: CopyLabels) {
  const host = document.createElement("div")
  host.setAttribute("data-slot", "markdown-copy-button")

  const button = document.createElement("button")
  button.type = "button"
  button.setAttribute("data-component", "icon-button")
  button.setAttribute("data-size", "normal")
  button.setAttribute("data-variant", "ghost-muted")
  button.setAttribute("aria-label", labels.copy)
  button.setAttribute("title", labels.copy)
  button.appendChild(
    createSvgIcon("data-copy-icon", "M9.5 3.5V1.5H1.5V10.5H4.5M6.5 14.5V5.5H14.5V14.5H6.5Z"),
  )
  button.appendChild(
    createSvgIcon("data-check-icon", "M3.53613 8.17857L6.39328 11.75L12.4647 4.25"),
  )
  host.appendChild(button)

  return host
}

function setCopyState(host: HTMLElement, labels: CopyLabels, copied: boolean) {
  const label = copied ? labels.copied : labels.copy
  const button = host.querySelector("button")
  if (button) {
    button.setAttribute("aria-label", label)
    button.setAttribute("title", label)
  }

  if (copied) {
    host.setAttribute("data-copied", "true")
    return
  }

  host.removeAttribute("data-copied")
}

function disposeCopyButtons(_root: Element) {}

function disposeRenderedMarkdown(root: Element) {
  const blocks = [
    ...(root instanceof HTMLDivElement && root.hasAttribute("data-markdown-block") ? [root] : []),
    ...Array.from(root.querySelectorAll<HTMLDivElement>("[data-markdown-block]")),
  ]

  blocks.forEach((block) => {
    renderedMarkdown.get(block)?.renderer.dispose()
    renderedMarkdown.delete(block)
    inlineCodeChecks.delete(block)
  })
}

const shellLanguages = new Set(["bash", "sh", "shell", "zsh", "fish", "console", "terminal"])

function codeKind(language: string | undefined) {
  const value = language?.toLowerCase()

  if (!value) return

  if (shellLanguages.has(value)) return "shell"
}

function applyCodeMetadata(wrapper: HTMLElement, language: string | undefined) {
  if (language) wrapper.dataset.language = language
  else delete wrapper.dataset.language

  const kind = codeKind(language)

  if (kind) wrapper.dataset.codeKind = kind
  else delete wrapper.dataset.codeKind
}

function createDiagramAction(action: string, label: string, title: string) {
  const btn = document.createElement("button")
  btn.type = "button"
  btn.dataset.mermaidAction = action
  btn.textContent = label
  btn.title = title
  btn.setAttribute("aria-label", title)
  return btn
}

function createDiagramToolbar() {
  const bar = document.createElement("div")
  bar.dataset.slot = "mermaid-toolbar"
  bar.append(
    createDiagramAction("source", "</>", "Toggle diagram source"),
    createDiagramAction("copy-svg", "Copy SVG", "Copy SVG markup"),
    createDiagramAction("download-svg", "SVG ↓", "Download SVG file"),
    createDiagramAction("expand", "⤢", "Expand diagram (zoom & pan)"),
  )
  return bar
}

function setMermaidError(wrapper: HTMLElement, show: boolean) {
  const existing = wrapper.querySelector('[data-slot="mermaid-error-badge"]')
  if (!show) {
    delete wrapper.dataset.mermaidError
    existing?.remove()
    return
  }
  wrapper.dataset.mermaidError = "true"
  if (!existing) {
    const badge = document.createElement("div")
    badge.dataset.slot = "mermaid-error-badge"
    badge.textContent = "Diagram syntax error — showing source"
    wrapper.appendChild(badge)
  }
}

function decorateMermaid(wrapper: HTMLElement, code: HTMLElement, complete: boolean) {
  if (!code.classList.contains("language-mermaid") && !code.classList.contains("language-pele")) {
    clearMermaid(wrapper)

    return
  }

  const source = code.textContent ?? ""

  if (!source) return
  let diagram = wrapper.querySelector<HTMLElement>('[data-component="markdown-mermaid"]')
  if (!diagram) {
    diagram = document.createElement("div")
    diagram.setAttribute("data-component", "markdown-mermaid")
    wrapper.appendChild(diagram)
  }
  let svgHost = diagram.querySelector<HTMLElement>('[data-slot="mermaid-svg"]')
  if (!svgHost) {
    svgHost = document.createElement("div")
    svgHost.dataset.slot = "mermaid-svg"
    svgHost.setAttribute("role", "button")
    svgHost.setAttribute("tabindex", "0")
    svgHost.setAttribute("title", "Click to zoom & pan diagram")
    diagram.appendChild(svgHost)
  }
  if (!diagram.querySelector('[data-slot="mermaid-toolbar"]')) {
    diagram.insertBefore(createDiagramToolbar(), svgHost)
  }

  wrapper.dataset.mermaidPending = "true"
  const input = complete ? source : source.slice(0, source.lastIndexOf("\n") + 1)

  if (!input) return
  const attempt = `${complete ? "complete" : "streaming"}:${input.length}`

  if (wrapper.dataset.mermaidAttempt === attempt) return
  wrapper.dataset.mermaidAttempt = attempt
  void renderMermaidSvg(input)
    .then((svg) => {
      if (!wrapper.isConnected) return
      if (!svg) {
        if (complete && code.textContent === source) clearMermaid(wrapper)

        return
      }

      if (!(code.textContent ?? "").startsWith(input)) return
      svgHost.innerHTML = svg
      delete wrapper.dataset.mermaidPending
      setMermaidError(wrapper, false)
      wrapper.dataset.mermaidReady = "true"
    })
    .catch(async () => {
      if (!wrapper.isConnected) return
      if (!complete || code.textContent !== source) return
      const recognized = await detectMermaidType(source).catch(() => undefined)
      clearMermaid(wrapper)
      if (recognized && wrapper.isConnected) setMermaidError(wrapper, true)
    })
}

function clearMermaid(wrapper: HTMLElement) {
  delete wrapper.dataset.mermaidAttempt
  delete wrapper.dataset.mermaidPending
  delete wrapper.dataset.mermaidReady
  delete wrapper.dataset.showSource
  wrapper.querySelector('[data-slot="mermaid-error-badge"]')?.remove()
  wrapper.querySelector('[data-component="markdown-mermaid"]')?.remove()
}

const COLLAPSIBLE_CODE_MIN_LINES = 18

function countCodeLines(text: string) {
  if (!text) return 0
  let lines = 1
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) === 10) lines++
  }
  return text.endsWith("\n") ? lines - 1 : lines
}

function decorateCollapsibleCode(wrapper: HTMLElement, code: HTMLElement) {
  if (code.classList.contains("language-mermaid") || code.classList.contains("language-pele")) {
    const copyBtn = wrapper.querySelector('[data-slot="markdown-copy-button"]')
    if (copyBtn && copyBtn.parentElement !== wrapper) wrapper.appendChild(copyBtn)
    delete wrapper.dataset.collapsibleCode
    delete wrapper.dataset.collapsed
    wrapper.querySelector('[data-slot="markdown-code-header"]')?.remove()
    return
  }
  const lines = countCodeLines(code.textContent ?? "")
  if (lines < COLLAPSIBLE_CODE_MIN_LINES) {
    const copyBtn = wrapper.querySelector('[data-slot="markdown-copy-button"]')
    if (copyBtn && copyBtn.parentElement !== wrapper) wrapper.appendChild(copyBtn)
    delete wrapper.dataset.collapsibleCode
    delete wrapper.dataset.collapsed
    wrapper.querySelector('[data-slot="markdown-code-header"]')?.remove()
    return
  }
  wrapper.dataset.collapsibleCode = "true"
  let header = wrapper.querySelector<HTMLElement>('[data-slot="markdown-code-header"]')
  const lang = wrapper.dataset.language || "code"
  const metaText = `${lines} lines`
  if (!header) {
    header = document.createElement("div")
    header.dataset.slot = "markdown-code-header"
    const toggle = document.createElement("button")
    toggle.type = "button"
    toggle.dataset.codeToggle = ""
    toggle.setAttribute("aria-expanded", "true")
    const chevron = document.createElement("span")
    chevron.dataset.slot = "markdown-code-chevron"
    chevron.textContent = "▾"
    const langSpan = document.createElement("span")
    langSpan.dataset.slot = "markdown-code-lang"
    langSpan.textContent = lang
    const metaSpan = document.createElement("span")
    metaSpan.dataset.slot = "markdown-code-meta"
    metaSpan.textContent = metaText
    toggle.append(chevron, langSpan, metaSpan)
    header.appendChild(toggle)
    wrapper.prepend(header)
  } else {
    const langSpan = header.querySelector('[data-slot="markdown-code-lang"]')
    const metaSpan = header.querySelector('[data-slot="markdown-code-meta"]')
    if (langSpan && langSpan.textContent !== lang) langSpan.textContent = lang
    if (metaSpan && metaSpan.textContent !== metaText) metaSpan.textContent = metaText
  }
  const copyBtn = wrapper.querySelector('[data-slot="markdown-copy-button"]')
  if (copyBtn && copyBtn.parentElement !== header) header.appendChild(copyBtn)
}

function setupDiagramInteractions(root: HTMLDivElement): () => void {
  const onClick = (event: MouseEvent) => {
    const target = event.target as Element | null
    if (!target) return

    const codeToggle = target.closest<HTMLButtonElement>("[data-code-toggle]")
    if (codeToggle && root.contains(codeToggle)) {
      const wrapper = codeToggle.closest<HTMLElement>('[data-component="markdown-code"]')
      const header = codeToggle.closest<HTMLElement>('[data-slot="markdown-code-header"]')
      if (wrapper && header) {
        const collapsing = wrapper.dataset.collapsed !== "true"
        if (collapsing) {
          const stuck = header.getBoundingClientRect().top - wrapper.getBoundingClientRect().top
          if (stuck > 0) {
            let node: HTMLElement | null = wrapper.parentElement
            while (node) {
              const style = getComputedStyle(node)
              if (/(auto|scroll)/.test(style.overflowY)) {
                node.scrollBy({ top: -stuck, behavior: "instant" })
                break
              }
              node = node.parentElement
            }
          }
          wrapper.dataset.collapsed = "true"
          codeToggle.setAttribute("aria-expanded", "false")
        } else {
          delete wrapper.dataset.collapsed
          codeToggle.setAttribute("aria-expanded", "true")
        }
      }
      return
    }

    const actionBtn = target.closest<HTMLButtonElement>("[data-mermaid-action]")
    if (actionBtn && root.contains(actionBtn)) {
      const wrapper = actionBtn.closest<HTMLElement>('[data-component="markdown-code"]')
      const svg = wrapper?.querySelector<SVGSVGElement>('[data-slot="mermaid-svg"] svg')
      const action = actionBtn.dataset.mermaidAction
      if (action === "source" && wrapper) {
        if (wrapper.dataset.showSource === "true") delete wrapper.dataset.showSource
        else wrapper.dataset.showSource = "true"
      } else if (action === "expand" && svg) {
        openDiagramLightbox(svg)
      } else if (action === "copy-svg" && svg) {
        void navigator.clipboard?.writeText(serializeDiagramSvg(svg)).then(() => {
          actionBtn.textContent = "Copied"
          setTimeout(() => {
            actionBtn.textContent = "Copy SVG"
          }, 1500)
        })
      } else if (action === "download-svg" && svg) {
        downloadTextFile("diagram.svg", serializeDiagramSvg(svg), "image/svg+xml;charset=utf-8")
      }
      return
    }

    const host = target.closest<HTMLElement>('[data-slot="mermaid-svg"]')
    if (host && root.contains(host)) {
      if (target.closest("a")) return
      const svg = host.querySelector<SVGSVGElement>("svg")
      if (svg) openDiagramLightbox(svg)
    }
  }

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key !== "Enter" && event.key !== " ") return
    const host = (event.target as Element | null)?.closest<HTMLElement>('[data-slot="mermaid-svg"]')
    if (!host || !root.contains(host)) return
    event.preventDefault()
    const svg = host.querySelector<SVGSVGElement>("svg")
    if (svg) openDiagramLightbox(svg)
  }

  root.addEventListener("click", onClick)
  root.addEventListener("keydown", onKeyDown)
  return () => {
    root.removeEventListener("click", onClick)
    root.removeEventListener("keydown", onKeyDown)
  }
}

function markCodeLinks(root: HTMLDivElement) {
  const codeNodes = Array.from(root.querySelectorAll(":not(pre) > code"))

  for (const code of codeNodes) {
    const href = codeUrl(code.textContent ?? "")

    const parentLink =
      code.parentElement instanceof HTMLAnchorElement &&
      code.parentElement.classList.contains("external-link") &&
      !code.parentElement.hasAttribute("data-local-link")
        ? code.parentElement
        : null

    if (!href) {
      if (parentLink) parentLink.replaceWith(code)
      continue
    }

    if (parentLink) {
      parentLink.href = href
      continue
    }

    const link = document.createElement("a")
    link.href = href
    link.className = "external-link"
    link.target = "_blank"
    link.rel = "noopener noreferrer"
    code.parentNode?.replaceChild(link, code)
    link.appendChild(code)
  }
}

// Tables scroll inside a rounded frame with study toolbar, sorting & readability formatting.
function wrapTables(root: HTMLDivElement) {
  enhanceCallouts(root)
  enhanceTables(root)
}

// The icon is drawn by `.markdown-link-favicon::before` from bundled masks, so
// no third-party favicon request leaves the page.
function markExternalLinkFavicons(root: HTMLDivElement) {
  root.querySelectorAll<HTMLAnchorElement>("a.external-link[href]").forEach((link) => {
    if (!link.textContent?.trim() || link.querySelector(".markdown-link-favicon")) return

    if (!URL.canParse(link.href)) return
    const url = new URL(link.href)

    if (url.protocol !== "http:" && url.protocol !== "https:") return

    const favicon = document.createElement("span")
    favicon.className = "markdown-link-favicon"
    favicon.setAttribute("aria-hidden", "true")

    if (url.hostname.toLowerCase() === "github.com") favicon.dataset.github = ""

    link.insertBefore(favicon, link.firstChild)
  })
}

// A path becomes a link once `localFileExists` says the file exists. A streaming block skips the check: its last code
// span may still be half written, and the block renders again once it completes.
function markInlineCode(
  source: HTMLDivElement,
  target: HTMLDivElement,
  live: boolean,
  signal: AbortSignal,
  localFileExists?: MarkdownLocalFileExists,
) {
  const check: InlineCodeCheck = {}
  inlineCodeChecks.set(target, check)
  const checked = new Map<string, boolean | Promise<boolean>>()
  const pending: Promise<void>[] = []

  for (const code of source.querySelectorAll<HTMLElement>(":not(pre) > code")) {
    delete code.dataset.inlineCodeKind
    const text = (code.textContent ?? "").trim()
    const kind = inlineCodeKind(text)

    if (kind === "url") code.dataset.inlineCodeKind = kind

    // Code inside a link already goes where the link does.
    if (kind !== "path" || live || !localFileExists || code.closest("a")) continue

    const previous = checked.get(text)

    if (previous !== undefined) {
      if (previous === true) code.dataset.inlineCodeKind = "path"

      continue
    }

    const exists = localFileExists(text)
    checked.set(text, exists)

    // Decorate the source before it is inserted or copied into a live Markdown renderer.
    if (exists === true || exists === false) {
      if (exists) code.dataset.inlineCodeKind = "path"

      continue
    }

    pending.push(
      exists
        .then((exists) => {
          if (!exists || signal.aborted || inlineCodeChecks.get(target) !== check) return
          target.querySelectorAll<HTMLElement>(":not(pre) > code").forEach((node) => {
            if (!node.closest("a") && (node.textContent ?? "").trim() === text) node.dataset.inlineCodeKind = "path"
          })
        })
        .catch(() => undefined),
    )
  }

  if (pending.length === 0) return

  check.pending = Promise.all(pending).then(() => {
    if (inlineCodeChecks.get(target) === check) inlineCodeChecks.delete(target)
  })

  return check.pending
}

function localLinkTarget(target: EventTarget | null) {
  if (!(target instanceof Element)) return
  const link = target.closest("a[data-local-link]")

  if (link instanceof HTMLElement) return link.dataset.localLink
  // Bare inline paths such as `src/app.ts` open like links when the host can resolve them.
  const code = target.closest(':not(pre) > code[data-inline-code-kind="path"]')

  if (code instanceof HTMLElement && !code.closest("a")) return code.textContent?.trim() || undefined
}

function setupLocalLinks(root: HTMLDivElement, open: () => OpenMarkdownLocalFile | undefined) {
  const handleClick = (event: MouseEvent) => {
    if (event.defaultPrevented || event.button !== 0) return
    const path = localLinkTarget(event.target)

    if (!path) return
    const handler = open()

    if (!handler) return
    event.preventDefault()
    handler(path)
  }

  const handleKeyDown = (event: KeyboardEvent) => {
    if (event.key !== "Enter" || event.defaultPrevented) return

    if (!(event.target instanceof HTMLElement) || !event.target.matches("a[data-local-link]")) return
    const path = event.target.dataset.localLink
    const handler = open()

    if (!path || !handler) return
    event.preventDefault()
    handler(path)
  }

  root.addEventListener("click", handleClick)
  root.addEventListener("keydown", handleKeyDown)

  return () => {
    root.removeEventListener("click", handleClick)
    root.removeEventListener("keydown", handleKeyDown)
  }
}

function setupCodeCopy(root: HTMLDivElement, getLabels: () => CopyLabels) {
  const timeouts = new Map<HTMLElement, ReturnType<typeof setTimeout>>()

  const updateLabel = (button: HTMLElement) => {
    const labels = getLabels()
    const copied = button.getAttribute("data-copied") === "true"
    setCopyState(button, labels, copied)
  }

  const handleClick = async (event: MouseEvent) => {
    const target = event.target

    if (!(target instanceof Element)) return

    const button = target.closest('[data-slot="markdown-copy-button"]')

    if (!(button instanceof HTMLElement)) return
    const code = button.closest('[data-component="markdown-code"]')?.querySelector("code")
    const content = code?.textContent ?? ""

    if (!content) return
    const clipboard = navigator?.clipboard

    if (!clipboard) return
    await clipboard.writeText(content)
    const labels = getLabels()
    setCopyState(button, labels, true)
    const existing = timeouts.get(button)

    if (existing) clearTimeout(existing)
    const timeout = setTimeout(() => setCopyState(button, labels, false), 2000)
    timeouts.set(button, timeout)
  }

  const buttons = Array.from(root.querySelectorAll('[data-slot="markdown-copy-button"]'))

  for (const button of buttons) {
    if (button instanceof HTMLElement) updateLabel(button)
  }

  root.addEventListener("click", handleClick)

  return () => {
    root.removeEventListener("click", handleClick)

    for (const timeout of timeouts.values()) {
      clearTimeout(timeout)
    }

    disposeCopyButtons(root)
  }
}

// Selections that leave this message keep the browser's copy, since surrounding UI may hold hidden content.
function copySelection(event: ClipboardEvent & { currentTarget: HTMLDivElement }) {
  const selection = window.getSelection()

  if (event.defaultPrevented || !event.clipboardData || !selection || selection.isCollapsed) return
  const ranges = Array.from({ length: selection.rangeCount }, (_, index) => selection.getRangeAt(index))

  if (!ranges.every((range) => event.currentTarget.contains(range.commonAncestorContainer))) return
  event.preventDefault()
  event.clipboardData.setData("text/plain", selection.toString())
  event.clipboardData.setData(
    "text/html",
    `<meta charset="utf-8">${ranges.map((range) => markdownClipboardHtml(event.currentTarget, range)).join("")}`,
  )
}

function initialResult(
  text: string,
  key: string | undefined,
  projection: Projection,
  owner: string,
  deferUntilReady: boolean | undefined,
): RenderResult {
  if (!text) return { text, blocks: [], ready: true }
  const base = key ?? checksum(text)

  if (base) {
    const blocks = projection.blocks.flatMap((block, index) => {
      if (block.mode === "code") return []
      const cacheKey = `${base}:${index}:${block.mode}`
      const cached = block.mode === "full" ? getReadyMarkdown(block, cacheKey) : getCachedMarkdown(cacheKey)

      if (cached?.raw !== block.raw) return []

      if (block.mode !== "full") touchCachedMarkdown(cacheKey, cached)

      return [{ key: `${owner}:${cacheKey}`, mode: block.mode, ...cached }]
    })

    if (blocks.length === projection.blocks.length) return { text, blocks, ready: true }
  }

  if (deferUntilReady) return { text, blocks: [], ready: false }

  return {
    text,
    ready: false,
    blocks: [
      {
        key: "initial",
        mode: "full",
        raw: text,
        hash: checksum(text) ?? "",
        html: fallback(text),
      },
    ],
  }
}

function pendingProjection(text: string): Projection {
  return { text, blocks: text ? [{ raw: text, src: text, mode: "live" }] : [] }
}

export function Markdown(
  props: ComponentProps<"div"> & {
    text: string
    cacheKey?: string
    streaming?: boolean
    deferUntilReady?: boolean
    class?: string
    classList?: Record<string, boolean>
  },
) {
  const [local, others] = splitProps(props, ["text", "cacheKey", "streaming", "deferUntilReady", "class", "classList"])
  const i18n = useI18n()
  const markdown = useMarkdown()
  const previewImages = createImagePreview()
  const [root, setRoot] = createSignal<HTMLDivElement>()
  const owner = createUniqueId()
  const lifetime = new AbortController()
  const activeCodeKeys = new Set<string>()
  const completedCode = new Map<string, Extract<RenderedBlock, { mode: "code" }>>()
  const settledMarkdown = new Map<string, Exclude<RenderedBlock, { mode: "code" }>>()
  let renderedBlocks: RenderedBlock[] = []
  let streamed = false

  const [projection] = createResource(
    () => {
      if (isServer) return
      const live = local.streaming ?? false

      if (live) streamed = true

      if (!live && !streamed) return

      return { key: owner, text: local.text, live }
    },
    (src) => projectMarkdown(src.key, src.text, src.live),
    { initialValue: pendingProjection("") },
  )

  const currentProjection = () => {
    if (!(local.streaming ?? false) && !streamed) return completedProjection(local.text)
    const value = projection.latest

    if (value?.text === local.text) return value

    if (value?.text) return value

    return pendingProjection(local.text)
  }

  const initial = initialResult(
    local.text,
    local.cacheKey,
    local.streaming ? pendingProjection(local.text) : completedProjection(local.text),
    owner,
    local.deferUntilReady,
  )

  const [html] = createResource(
    () => {
      if (isServer)
        return {
          text: local.text,
          key: local.cacheKey,
          projection: pendingProjection(local.text),
        }
      const value = !(local.streaming ?? false) && !streamed ? completedProjection(local.text) : projection.latest

      if (!value || value.text !== local.text) return

      return {
        text: local.text,
        key: local.cacheKey,
        projection: value,
      }
    },
    (src): RenderResult | Promise<RenderResult> => {
      if (isServer)
        return {
          text: src.text,
          ready: true,
          blocks: [
            {
              key: "server",
              mode: "full" as const,
              raw: src.text,
              hash: checksum(src.text) ?? "",
              html: fallback(src.text),
            },
          ],
        } satisfies RenderResult

      if (!src.text) return { text: src.text, blocks: [], ready: true } satisfies RenderResult

      if (!streamed && initial.ready && initial.text === src.text) return initial

      const base = src.key ?? (!streamed ? checksum(src.text) : undefined)

      return Promise.all(
        src.projection.blocks.map(async (block, index) => {
          const key = base ? `${base}:${index}:${block.mode}` : undefined
          const blockKey = markdownBlockKey(owner, src.key, index, block.mode)

          if (block.mode === "code") {
            const cached = completedCode.get(blockKey)

            if (block.complete && cached?.raw === block.raw) return cached
            const result = await code(block.src, block.language, blockKey, block.complete)

            const rendered = {
              key: blockKey,
              mode: block.mode,
              raw: block.raw,
              hash: String(block.raw.length),
              complete: !!block.complete,
              ...result,
            }

            if (block.complete) completedCode.set(blockKey, rendered)

            return rendered
          }

          if (block.mode === "full") {
            const settled = settledMarkdown.get(blockKey)

            if (settled && (settled.src ?? settled.raw) === block.src) {
              if (key) {
                const cached = getCachedMarkdown(key)

                if (cached) touchCachedMarkdown(key, cached)
              }

              return settled
            }
          }

          const ready = block.mode === "full" ? getReadyMarkdown(block, key) : undefined
          const entry = ready ?? (await renderCachedMarkdown(block, key, lifetime.signal))

          if (block.mode === "full") {
            const settled = {
              key: blockKey,
              mode: block.mode,
              ...entry,
            }

            settledMarkdown.set(blockKey, settled)

            return settled
          }

          return {
            key: blockKey,
            mode: block.mode,
            ...entry,
          }
        }),
      )
        .then((blocks) => ({ text: src.text, blocks, ready: true }) satisfies RenderResult)
        .catch(
          () =>
            (lifetime.signal.aborted
              ? { text: src.text, blocks: [], ready: false }
              : {
                  text: src.text,
                  ready: true,
                  blocks: [
                    {
                      key: base ?? "fallback",
                      mode: "full" as const,
                      raw: src.text,
                      hash: checksum(src.text) ?? "",
                      html: fallback(src.text),
                    },
                  ],
                }) satisfies RenderResult,
        )
    },
    { initialValue: initial },
  )

  let copyCleanup: (() => void) | undefined
  let linkCleanup: (() => void) | undefined
  let sessionLinkCleanup: (() => void) | undefined
  let fragmentLinkCleanup: (() => void) | undefined
  let tableCleanup: (() => void) | undefined
  let diagramCleanup: (() => void) | undefined
  let readImage: ReadMarkdownImage | undefined
  let images: ReturnType<typeof createMarkdownImages> | undefined

  createEffect(() => {
    const container = root()
    const result = html.latest ?? html()
    const projected = currentProjection()
    const content = local.text ? pendingBlocks(result, projected, local.cacheKey, owner, local.deferUntilReady) : []

    if (!container) return

    if (isServer) return

    if (readImage !== markdown?.readImage) {
      images?.dispose()
      readImage = markdown?.readImage
      images = readImage ? createMarkdownImages(readImage) : undefined
    }

    delete container.dataset.markdownReady

    if (content.length === 0) {
      renderedBlocks = []
      disposeCopyButtons(container)
      disposeRenderedMarkdown(container)
      container.innerHTML = ""
      images?.update(container)

      if (result?.ready && result.text === local.text) container.dataset.markdownReady = ""

      return
    }

    const labels = {
      copy: i18n.t("ui.message.copy"),
      copied: i18n.t("ui.message.copied"),
    }

    const nextCodeKeys = new Set(content.filter((block) => block.mode === "code").map((block) => block.key))
    activeCodeKeys.forEach((key) => {
      if (!nextCodeKeys.has(key)) disposeCode(key)
    })
    activeCodeKeys.clear()
    nextCodeKeys.forEach((key) => activeCodeKeys.add(key))
    const sessionLinks = markdown?.sessionTitle
    const localFileExists = markdown?.localFileExists

    const pending = content.flatMap((block, index) => {
      const current = container.children[index]

      const check =
        renderedBlocks[index] === block && current instanceof HTMLDivElement
          ? inlineCodeChecks.get(current)?.pending
          : updateBlock(container, index, block, labels, sessionLinks, lifetime.signal, localFileExists)

      return check ? [check] : []
    })

    renderedBlocks = content

    if (sessionLinks) markSessionLinks(container, sessionLinks)

    while (container.children.length > content.length) {
      const child = container.lastElementChild

      if (!child) break
      disposeCopyButtons(child)
      disposeRenderedMarkdown(child)
      child.remove()
    }

    images?.update(container)
    previewImages(container)
    container.querySelectorAll<HTMLImageElement>("img[data-markdown-favicon]").forEach((image) => {
      if (image.complete && image.naturalWidth > 0) image.dataset.loaded = ""
    })
    container
      .querySelectorAll<HTMLElement>('[data-slot="markdown-copy-button"]')
      .forEach((button) => setCopyState(button, labels, button.dataset.copied === "true"))

    if (!copyCleanup)
      copyCleanup = setupCodeCopy(container, () => ({
        copy: i18n.t("ui.message.copy"),
        copied: i18n.t("ui.message.copied"),
      }))

    if (!linkCleanup) linkCleanup = setupLocalLinks(container, () => markdown?.openLocalFile)

    if (!sessionLinkCleanup) sessionLinkCleanup = setupSessionLinks(container, () => markdown?.openSession)

    if (!fragmentLinkCleanup) fragmentLinkCleanup = setupFragmentLinks(container)

    if (!tableCleanup) tableCleanup = setupTableInteractions(container)

    if (!diagramCleanup) diagramCleanup = setupDiagramInteractions(container)

    container.toggleAttribute("data-local-links", !!markdown?.openLocalFile)

    if (!result?.ready || result.text !== local.text) return

    if (local.streaming || pending.length === 0) {
      container.dataset.markdownReady = ""

      return
    }

    // Cold timelines already wait for Markdown readiness before measuring and revealing their content. Include
    // path classification so the first visible frame uses the final blue-link styling and padding.
    void Promise.all(pending).then(() => {
      if (lifetime.signal.aborted || renderedBlocks !== content || result.text !== local.text) return
      container.dataset.markdownReady = ""
    })
  })

  onCleanup(() => {
    abort(lifetime)
    images?.dispose()

    if (copyCleanup) copyCleanup()

    if (linkCleanup) linkCleanup()

    if (sessionLinkCleanup) sessionLinkCleanup()

    if (fragmentLinkCleanup) fragmentLinkCleanup()

    if (tableCleanup) tableCleanup()

    if (diagramCleanup) diagramCleanup()

    const container = root()

    if (container) disposeRenderedMarkdown(container)

    if (streamed) disposeMarkdownProjection(owner)
    activeCodeKeys.forEach(disposeCode)
    completedCode.clear()
    settledMarkdown.clear()
    renderedBlocks = []
  })

  return (
    <div
      data-component="markdown"
      data-streaming={local.streaming ? "" : undefined}
      dir="auto"
      classList={{
        ...local.classList,
        [local.class ?? ""]: !!local.class,
      }}
      ref={setRoot}
      onCopy={copySelection}
      {...others}
    />
  )
}

function pendingBlocks(
  result: RenderResult | undefined,
  projection: Projection | undefined,
  cacheKey: string | undefined,
  owner: string,
  deferUntilReady: boolean | undefined,
) {
  if (!result) return []

  if (!projection || result.text === projection.text) return result.blocks

  if (deferUntilReady) return result.blocks
  const initial = result.blocks.length === 1 && result.blocks[0]?.key === "initial"

  return projection.blocks.map((block, index) => {
    const current = initial ? undefined : result.blocks[index]

    if (current && canReusePendingBlock(current, block)) return current
    const key = markdownBlockKey(owner, cacheKey, index, block.mode)

    if (block.mode !== "code")
      return { key, mode: block.mode, raw: block.raw, hash: String(block.raw.length), html: fallback(block.src) }

    const fallbackToken: MarkdownToken = [block.src, ""]

    return {
      key,
      mode: block.mode,
      raw: block.raw,
      hash: String(block.raw.length),
      language: block.language ?? "text",
      complete: !!block.complete,
      stable: [],
      generation: 0,
      unstable: [fallbackToken],
    }
  })
}

function disposeCode(key: string) {
  disposeStreamingCode(key)
}

function updateBlock(
  container: HTMLDivElement,
  index: number,
  block: RenderedBlock,
  labels: CopyLabels,
  sessionLinks: ((id: string) => string | undefined) | undefined,
  signal: AbortSignal,
  localFileExists?: MarkdownLocalFileExists,
) {
  const current = container.children[index]

  if (block.mode === "code") {
    updateCodeBlock(container, current, block, labels)

    return
  }

  const existing =
    current instanceof HTMLDivElement && current.dataset.markdownKey === block.key && !renderedCodeTokens.has(current)
      ? current
      : undefined

  if (existing?.dataset.markdownHash === block.hash) {
    // A block that finishes streaming keeps its DOM and the user's selection; only its file paths get checked now.
    if (existing.dataset.markdownMode === "live" && block.mode !== "live") {
      existing.dataset.markdownMode = block.mode

      return markInlineCode(existing, existing, false, signal, localFileExists)
    }

    return inlineCodeChecks.get(existing)?.pending
  }

  const next = existing ?? document.createElement("div")
  next.dataset.markdownBlock = ""
  next.dataset.markdownKey = block.key
  next.dataset.markdownHash = block.hash
  next.dataset.markdownMode = block.mode
  next.style.display = "contents"
  const rendered = renderedMarkdown.get(next)
  // Keep live renderers in control of their DOM, including after completion.
  const source = rendered || block.mode === "live" ? document.createElement("div") : next

  if (source === next) disposeCopyButtons(next)
  source.innerHTML = block.html
  const pending = markInlineCode(source, next, block.mode === "live", signal, localFileExists)
  markCodeLinks(source)
  wrapTables(source)

  if (sessionLinks) markSessionLinks(source, sessionLinks)
  markExternalLinkFavicons(source)

  if (rendered) {
    rendered.renderer.update(source.innerHTML, block.mode === "live", rendered.raw !== block.raw)
    rendered.raw = block.raw

    return pending
  }

  if (block.mode === "live") {
    next.replaceChildren()
    renderedMarkdown.set(next, {
      renderer: createMarkdownRenderer(next, source.innerHTML, true),
      raw: block.raw,
    })
  }

  if (block.mode !== "live") {
    next.querySelectorAll<HTMLElement>("pre > code").forEach((code) => {
      const pre = code.parentElement!
      const wrapper = document.createElement("div")
      wrapper.dataset.component = "markdown-code"
      applyCodeMetadata(
        wrapper,
        Array.from(code.classList)
          .find((name) => name.startsWith("language-"))
          ?.slice(9),
      )
      pre.replaceWith(wrapper)
      wrapper.appendChild(pre)
      wrapper.appendChild(createCopyButton(labels))
      decorateMermaid(wrapper, code, true)
      decorateCollapsibleCode(wrapper, code)
    })
  }

  if (existing) return pending

  if (!current) {
    container.appendChild(next)

    return pending
  }

  disposeCopyButtons(current)
  disposeRenderedMarkdown(current)
  current.replaceWith(next)

  return pending
}

function updateCodeBlock(
  container: HTMLDivElement,
  current: Element | undefined,
  block: Extract<RenderedBlock, { mode: "code" }>,
  labels: CopyLabels,
) {
  const existing =
    current instanceof HTMLDivElement && current.dataset.markdownKey === block.key && renderedCodeTokens.has(current)
      ? current
      : undefined

  const next = existing ?? document.createElement("div")
  next.dataset.markdownBlock = ""
  next.dataset.markdownKey = block.key
  next.dataset.markdownHash = block.hash
  next.dataset.markdownComplete = block.complete ? "true" : "false"
  next.style.display = "contents"

  const code = existing?.querySelector("code")

  if (code instanceof HTMLElement) {
    const wrapper = code.closest('[data-component="markdown-code"]')

    if (wrapper instanceof HTMLElement) applyCodeMetadata(wrapper, block.language)
    code.className = `language-${block.language}`
    const previous = renderedCodeTokens.get(next)

    const reset = shouldResetCodeTokens(previous, {
      language: block.language,
      generation: block.generation,
      stableCount: block.stable.length,
      raw: block.raw,
    })

    const stableCount = reset ? 0 : previous!.stableCount
    const tail = [...block.stable.slice(stableCount), ...block.unstable]
    const prior = reset ? [] : previous!.unstable
    const prefix = prior.findIndex((token, index) => !sameToken(token, tail[index]))
    const keep = stableCount + (prefix < 0 ? Math.min(prior.length, tail.length) : prefix)

    while (code.children.length > keep) code.lastElementChild?.remove()
    tail
      .slice(keep - stableCount)
      .map(createTokenSpan)
      .forEach((span) => code.appendChild(span))
    renderedCodeTokens.set(next, {
      language: block.language,
      generation: block.generation,
      stableCount: block.stable.length,
      unstable: block.unstable,
      raw: block.raw,
    })

    if (wrapper instanceof HTMLElement) {
      decorateMermaid(wrapper, code, block.complete)
      decorateCollapsibleCode(wrapper, code)
    }

    return
  }

  const wrapper = document.createElement("div")
  wrapper.setAttribute("data-component", "markdown-code")
  applyCodeMetadata(wrapper, block.language)
  const pre = document.createElement("pre")
  pre.className = "highlights"
  const codeElement = document.createElement("code")
  codeElement.className = `language-${block.language}`
  ;[...block.stable, ...block.unstable].map(createTokenSpan).forEach((span) => codeElement.appendChild(span))
  pre.appendChild(codeElement)
  wrapper.appendChild(pre)
  wrapper.appendChild(createCopyButton(labels))
  decorateMermaid(wrapper, codeElement, block.complete)
  decorateCollapsibleCode(wrapper, codeElement)
  next.appendChild(wrapper)
  renderedCodeTokens.set(next, {
    language: block.language,
    generation: block.generation,
    stableCount: block.stable.length,
    unstable: block.unstable,
    raw: block.raw,
  })

  if (current) {
    disposeCopyButtons(current)
    disposeRenderedMarkdown(current)
    current.replaceWith(next)

    return
  }

  container.appendChild(next)
}

function sameToken(left: MarkdownToken, right: MarkdownToken | undefined) {
  return !!right && left[0] === right[0] && left[1] === right[1]
}

function createTokenSpan(token: MarkdownToken) {
  const span = document.createElement("span")
  span.setAttribute("style", token[1])
  span.textContent = token[0]

  return span
}
