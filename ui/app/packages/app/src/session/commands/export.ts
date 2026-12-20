import type { SessionInfo, SessionMessageInfo } from "@escape/client/promise"
import type { ServerApi } from "@/runtime/server/api"
import type { Platform } from "@/runtime/platform/platform"

export type SessionExportMode = "raw" | "clean" | "mid" | "low"

export const SESSION_EXPORT_MODES: readonly SessionExportMode[] = ["raw", "clean", "mid", "low"]

export type SessionExportData = {
  info: SessionInfo
  messages: SessionMessageInfo[]
}

export async function fetchSessionExport(input: {
  sessionID: string
  api: Pick<ServerApi, "session" | "message">
}): Promise<SessionExportData> {
  const [info, first] = await Promise.all([
    input.api.session.get({ sessionID: input.sessionID }),
    input.api.message.list({ sessionID: input.sessionID, limit: 200, order: "asc" }, { mediaRefs: false }),
  ])

  const pages = [first]

  while (pages.at(-1)?.cursor.next) {
    pages.push(
      await input.api.message.list(
        {
          sessionID: input.sessionID,
          limit: 200,
          cursor: pages.at(-1)!.cursor.next ?? undefined,
        },
        { mediaRefs: false },
      ),
    )
  }

  return {
    info,
    messages: pages.flatMap((page) => page.data),
  }
}

export function sessionExportFilename(
  session: { id: string; title?: string; slug?: string },
  mode: SessionExportMode = "raw",
) {
  const name = session.title || session.slug || session.id

  const clean = name
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/gi, "-")
    .replace(/^-+|-+$/g, "")

  const suffix = mode === "raw" ? "" : `-${mode}`
  return `${clean || session.id}${suffix}.json`
}

const MID_INPUT_STR_LIMIT = 600
const MID_OUTPUT_LIMIT = 1_500
const MID_ERROR_LIMIT = 2_000
const INLINE_DATA_URI_RE = /data:([a-zA-Z0-9.+/-]+);base64,[A-Za-z0-9+/=\r\n_-]{256,}/g

function stripInlineDataUris(text: string): string {
  return text.replace(INLINE_DATA_URI_RE, (match, mime: string) => {
    const comma = match.indexOf(",")
    const bytes = Math.round(((match.length - comma - 1) * 3) / 4)
    return `[binary ${mime}: ${bytes} bytes]`
  })
}

function truncateMiddle(text: string, limit: number): string {
  if (text.length <= limit) return text
  const head = Math.floor(limit * 0.65)
  const tail = Math.max(0, limit - head)
  const omitted = text.length - head - tail
  return `${text.slice(0, head)}\n... [${omitted} chars omitted] ...\n${text.slice(text.length - tail)}`
}

function cleanValue(value: unknown, strLimit?: number): unknown {
  if (value === null || value === undefined) return undefined
  if (typeof value === "string") {
    const cleaned = stripInlineDataUris(value)
    return strLimit ? truncateMiddle(cleaned, strLimit) : cleaned
  }
  if (Array.isArray(value)) {
    const out = value.map((item) => cleanValue(item, strLimit)).filter((item) => item !== undefined)
    return out.length > 0 ? out : undefined
  }
  if (typeof value === "object") {
    const out: Record<string, unknown> = {}
    for (const [key, val] of Object.entries(value as Record<string, unknown>)) {
      if (key === "data" && typeof val === "string" && val.length > 256) {
        const mime =
          typeof (value as Record<string, unknown>).mime === "string"
            ? String((value as Record<string, unknown>).mime)
            : "binary"
        out[key] = `[binary ${mime}: ${Math.round((val.length * 3) / 4)} bytes]`
        continue
      }
      const next = cleanValue(val, strLimit)
      if (next !== undefined) out[key] = next
    }
    return Object.keys(out).length > 0 ? out : undefined
  }
  return value
}

function compactInfo(info: SessionInfo, mode: SessionExportMode) {
  const base: Record<string, unknown> = { id: info.id }
  if (info.title) base.title = info.title
  if (info.directory) base.directory = info.directory
  if (info.model) base.model = `${info.model.providerID}/${info.model.id}`
  if (mode !== "low") {
    if (info.agent) base.agent = info.agent
    if (info.parentID) base.parentID = info.parentID
    if (info.time?.created) base.created = info.time.created
    if (info.time?.updated) base.updated = info.time.updated
  }
  return base
}

function toolTarget(input: unknown): string | undefined {
  if (!input || typeof input !== "object" || Array.isArray(input)) return undefined
  const rec = input as Record<string, unknown>
  for (const key of ["filePath", "path", "target", "command", "pattern", "query", "name", "description", "url"]) {
    const val = rec[key]
    if (typeof val === "string" && val.trim()) {
      const compact = val.replace(/\s+/g, " ").trim()
      return compact.length <= 160 ? compact : `${compact.slice(0, 159)}…`
    }
  }
  return undefined
}

function flattenToolContent(content: unknown, limit?: number): string | undefined {
  if (!Array.isArray(content)) return undefined
  const chunks: string[] = []
  for (const item of content) {
    if (!item || typeof item !== "object") continue
    const rec = item as Record<string, unknown>
    if (rec.type === "text" && typeof rec.text === "string" && rec.text.trim()) {
      chunks.push(stripInlineDataUris(rec.text))
    } else if (rec.type === "file") {
      const mime = typeof rec.mime === "string" ? rec.mime : "file"
      const name = typeof rec.name === "string" && rec.name ? ` (${rec.name})` : ""
      chunks.push(`[file ${mime}${name}]`)
    }
  }
  if (chunks.length === 0) return undefined
  const joined = chunks.join("\n")
  return limit ? truncateMiddle(joined, limit) : joined
}

function formatFilesList(files: unknown): string[] | undefined {
  if (!Array.isArray(files) || files.length === 0) return undefined
  const out: string[] = []
  for (const f of files) {
    if (!f || typeof f !== "object") continue
    const rec = f as Record<string, unknown>
    const name = typeof rec.name === "string" && rec.name ? rec.name : "attachment"
    const mime = typeof rec.mime === "string" && rec.mime ? ` (${rec.mime})` : ""
    out.push(`${name}${mime}`)
  }
  return out.length > 0 ? out : undefined
}

function transformMessage(msg: SessionMessageInfo, mode: Exclude<SessionExportMode, "raw">): unknown {
  if (msg.type === "compaction") {
    const summary = "summary" in msg && typeof msg.summary === "string" ? msg.summary.trim() : ""
    if (!summary) return undefined
    return { type: "compaction", summary }
  }
  if (msg.type === "user") {
    const text = "text" in msg && typeof msg.text === "string" ? stripInlineDataUris(msg.text).trim() : ""
    const files = "files" in msg ? formatFilesList(msg.files) : undefined
    if (!text && !files) return undefined
    const out: Record<string, unknown> = { role: "user" }
    if (text) out.text = text
    if (files) out.files = files
    return out
  }
  if (msg.type === "system" || msg.type === "skill") {
    if (mode === "low") return undefined
    const text = "text" in msg && typeof msg.text === "string" ? stripInlineDataUris(msg.text).trim() : ""
    if (!text) return undefined
    return { role: msg.type, text: mode === "mid" ? truncateMiddle(text, MID_OUTPUT_LIMIT) : text }
  }
  if (msg.type === "synthetic") {
    const text = "text" in msg && typeof msg.text === "string" ? stripInlineDataUris(msg.text).trim() : ""
    if (!text) return undefined
    if (mode === "low") {
      const meta = "metadata" in msg ? (msg.metadata as Record<string, unknown> | undefined) : undefined
      if (meta?.source !== "peer") return undefined
    }
    return { role: "note", text: mode === "mid" ? truncateMiddle(text, MID_OUTPUT_LIMIT) : text }
  }
  if (msg.type === "shell") {
    const cmd = typeof msg.command === "string" ? msg.command : ""
    if (mode === "low") return { role: "shell", command: cmd }
    const outText = typeof msg.output?.output === "string" ? stripInlineDataUris(msg.output.output) : undefined
    const entry: Record<string, unknown> = { role: "shell", command: cmd }
    if (outText) entry.output = mode === "mid" ? truncateMiddle(outText, MID_OUTPUT_LIMIT) : outText
    return entry
  }
  if (msg.type === "assistant") {
    const texts: string[] = []
    const reasoning: string[] = []
    const tools: unknown[] = []
    for (const part of msg.content) {
      if (part.type === "text" && part.text.trim()) {
        texts.push(stripInlineDataUris(part.text))
      } else if (part.type === "reasoning" && part.text.trim()) {
        reasoning.push(stripInlineDataUris(part.text))
      } else if (part.type === "tool") {
        const status = part.state.status
        if (mode === "low") {
          const entry: Record<string, unknown> = { tool: part.name, status }
          const target = toolTarget(part.state.input)
          if (target) entry.target = target
          if (status === "error" && "error" in part.state && part.state.error?.message) {
            entry.error = truncateMiddle(stripInlineDataUris(part.state.error.message), 240)
          }
          tools.push(entry)
        } else {
          const entry: Record<string, unknown> = { tool: part.name, status }
          const cleanedInput = cleanValue(part.state.input, mode === "mid" ? MID_INPUT_STR_LIMIT : undefined)
          if (cleanedInput !== undefined) entry.input = cleanedInput
          if ("content" in part.state) {
            const flat = flattenToolContent(part.state.content, mode === "mid" ? MID_OUTPUT_LIMIT : undefined)
            if (flat) entry.output = flat
          }
          if ("error" in part.state && part.state.error?.message) {
            const errText = stripInlineDataUris(part.state.error.message)
            entry.error = mode === "mid" ? truncateMiddle(errText, MID_ERROR_LIMIT) : errText
          }
          tools.push(entry)
        }
      }
    }
    if (texts.length === 0 && tools.length === 0 && (mode !== "clean" || reasoning.length === 0)) {
      return undefined
    }
    const out: Record<string, unknown> = { role: "assistant" }
    if (mode === "clean" && reasoning.length > 0) {
      out.reasoning = reasoning.join("\n")
    } else if (mode === "mid" && reasoning.length > 0) {
      out.reasoningChars = reasoning.reduce((sum, s) => sum + s.length, 0)
    }
    if (texts.length > 0) out.text = texts.join("\n")
    if (tools.length > 0) out.tools = tools
    return out
  }
  return undefined
}

export function formatSessionExport(data: SessionExportData, mode: SessionExportMode): unknown {
  if (mode === "raw") return data
  return {
    mode,
    info: compactInfo(data.info, mode),
    messages: data.messages.map((msg) => transformMessage(msg, mode)).filter((msg) => msg !== undefined),
  }
}

export function downloadSessionExport(filename: string, data: unknown) {
  const json = JSON.stringify(data, null, 2)
  const blob = new Blob([json], { type: "application/json" })
  const url = URL.createObjectURL(blob)
  const a = document.createElement("a")
  a.href = url
  a.download = filename
  document.body.appendChild(a)
  a.click()
  document.body.removeChild(a)
  URL.revokeObjectURL(url)
}

export async function saveSessionExport(
  filename: string,
  data: unknown,
  platform: Pick<Platform, "saveFile">,
) {
  if (!platform.saveFile) {
    downloadSessionExport(filename, data)
    return true
  }

  return platform.saveFile({ defaultPath: filename }, JSON.stringify(data, null, 2))
}
