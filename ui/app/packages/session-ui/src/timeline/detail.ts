import type { SessionMessageAssistant, SessionMessageInfo } from "@escape/client/promise"
import { shellResultFailed } from "../message/current-tool-state"
import {
  classifyCanonicalTool,
  isExecCanonicalTool,
  isFileChangeCanonicalTool,
} from "../tools/canonical-tool"

export const timelineCategories = ["shell", "edit", "thinking", "subagents", "notices", "tools", "commentary"] as const

export type TimelineCategory = (typeof timelineCategories)[number]

export type TimelinePlacement = "separate" | "grouped" | "hidden"

export type TimelineExpansion = "collapsed" | "expanded"

export type TimelineDetail = {
  shell: { placement: TimelinePlacement; details: TimelineExpansion }
  edit: { placement: TimelinePlacement; details: TimelineExpansion }
  thinking: { placement: TimelinePlacement; details: TimelineExpansion }
  subagents: { placement: TimelinePlacement }
  notices: { placement: TimelinePlacement }
  tools: { placement: TimelinePlacement }
  commentary: { placement: TimelinePlacement }
}

export const timelinePresets = [
  {
    id: "everything",
    value: {
      shell: { placement: "separate", details: "expanded" },
      edit: { placement: "separate", details: "expanded" },
      thinking: { placement: "separate", details: "expanded" },
      subagents: { placement: "separate" },
      notices: { placement: "separate" },
      tools: { placement: "separate" },
      commentary: { placement: "separate" },
    },
  },
  {
    id: "detailed",
    value: {
      shell: { placement: "separate", details: "expanded" },
      edit: { placement: "separate", details: "expanded" },
      thinking: { placement: "grouped", details: "collapsed" },
      subagents: { placement: "separate" },
      notices: { placement: "grouped" },
      tools: { placement: "grouped" },
      commentary: { placement: "separate" },
    },
  },
  {
    id: "compact",
    value: {
      shell: { placement: "grouped", details: "collapsed" },
      edit: { placement: "grouped", details: "collapsed" },
      thinking: { placement: "grouped", details: "collapsed" },
      subagents: { placement: "separate" },
      notices: { placement: "grouped" },
      tools: { placement: "grouped" },
      commentary: { placement: "separate" },
    },
  },
  {
    id: "quiet",
    value: {
      shell: { placement: "hidden", details: "collapsed" },
      edit: { placement: "grouped", details: "collapsed" },
      thinking: { placement: "hidden", details: "collapsed" },
      subagents: { placement: "separate" },
      notices: { placement: "hidden" },
      tools: { placement: "hidden" },
      commentary: { placement: "separate" },
    },
  },
  {
    id: "text-only",
    value: {
      shell: { placement: "hidden", details: "collapsed" },
      edit: { placement: "hidden", details: "collapsed" },
      thinking: { placement: "hidden", details: "collapsed" },
      subagents: { placement: "hidden" },
      notices: { placement: "hidden" },
      tools: { placement: "hidden" },
      commentary: { placement: "separate" },
    },
  },
] as const satisfies readonly { id: string; value: TimelineDetail }[]

export function timelinePreset(value: TimelineDetail) {
  return timelinePresets.find((preset) =>
    timelineCategories.every((category) => {
      const current = value[category]
      const expected = preset.value[category]

      return (
        current.placement === expected.placement &&
        (current.placement === "hidden" ||
          !("details" in current) ||
          ("details" in expected && current.details === expected.details))
      )
    }),
  )
}

export function timelineCategory(
  content: SessionMessageAssistant["content"][number],
): keyof TimelineDetail | undefined {
  if (content.type === "text") return

  if (content.type === "reasoning") return "thinking"

  if (isExecCanonicalTool(content.name)) return "shell"

  if (isFileChangeCanonicalTool(content.name)) return "edit"

  if (classifyCanonicalTool(content.name) === "subagent") return "subagents"

  return "tools"
}

export function isPeerNotice(message: SessionMessageInfo): boolean {
  if (message.type !== "synthetic") return false
  const hasPeerFlag = "peer" in message && message.peer === true

  return (message.metadata?.source === "peer" || hasPeerFlag) && !!message.text.trim()
}

export type StructuredFeedCategory = "peer" | "subagent" | "job" | "observer" | "runtime"

export type ParsedJobCompleted = {
  id?: string
  lane?: string
  status?: string
  durationMs?: number
  exit?: string
  reason?: string
  outputPath?: string
  command?: string
  tail?: string
}

export function parseJobCompletedText(text: string): ParsedJobCompleted | undefined {
  const trimmed = text.trim()
  const match =
    trimmed.match(/^<job-completed\b([^>]*)>([\s\S]*?)<\/job-completed>/i) ??
    trimmed.match(/^<job-completed\b([^>]*)>([\s\S]*)$/i)
  if (!match) return undefined
  const attrs = match[1] ?? ""
  const body = match[2] ?? ""
  const attr = (name: string) => {
    const quoted = attrs.match(new RegExp(`\\b${name}="([^"]*)"`, "i"))
    if (quoted?.[1] !== undefined) return quoted[1]
    const bare = attrs.match(new RegExp(`\\b${name}=([^\\s>]+)`, "i"))
    return bare?.[1]
  }
  const durationRaw = attr("duration_ms")
  const durationMs = durationRaw !== undefined && Number.isFinite(Number(durationRaw)) ? Number(durationRaw) : undefined
  const lines = body.replace(/^\r?\n/, "").split(/\r?\n/)
  let command: string | undefined
  let tailStart = 0
  if (lines[0] && /^\s*command:\s*(.*)$/i.test(lines[0])) {
    command = lines[0].replace(/^\s*command:\s*/i, "").trim() || undefined
    tailStart = 1
    while (tailStart < lines.length && !lines[tailStart]?.trim()) tailStart += 1
  }
  const tail = lines.slice(tailStart).join("\n").trim() || undefined
  return {
    id: attr("id"),
    lane: attr("lane"),
    status: attr("status"),
    durationMs,
    exit: attr("exit"),
    reason: attr("reason"),
    outputPath: attr("output_path"),
    command,
    tail,
  }
}

export type ParsedJobRestart = {
  id?: string
  downtimeMs?: number
  reason?: string
  prompt?: string
  body?: string
}

export function parseJobRestartText(text: string): ParsedJobRestart | undefined {
  const trimmed = text.trim()
  const match =
    trimmed.match(/^<job-restart-complete\b([^>]*)>([\s\S]*?)<\/job-restart-complete>/i) ??
    trimmed.match(/^<job-restart-complete\b([^>]*)>([\s\S]*)$/i)
  if (!match) return undefined
  const attrs = match[1] ?? ""
  const body = (match[2] ?? "").trim()
  const attr = (name: string) => attrs.match(new RegExp(`\\b${name}="([^"]*)"`, "i"))?.[1]
  const downtimeRaw = attr("downtime_ms")
  const downtimeMs =
    downtimeRaw !== undefined && Number.isFinite(Number(downtimeRaw)) ? Number(downtimeRaw) : undefined
  const firstLine = body.split("\n").map((line) => line.trim()).find(Boolean)
  return {
    id: attr("id"),
    downtimeMs,
    reason: attr("reason"),
    prompt: firstLine,
    body: body || undefined,
  }
}

export type ParsedScheduledJob = {
  id?: string
  run?: string
  prompt?: string
  body?: string
}

export function parseScheduledJobText(text: string): ParsedScheduledJob | undefined {
  const match = text.trim().match(/^\[Scheduled Job\s+`([^`]+)`(?:\s+\(run\s+#(\d+)\))?\]\s*([\s\S]*)$/i)
  if (!match) return undefined
  const body = (match[3] ?? "").trim()
  const prompt = body.split("\n").map((line) => line.trim()).find(Boolean)
  return {
    id: match[1],
    run: match[2],
    prompt,
    body: body || undefined,
  }
}

export type ParsedSubagentMessage = {
  id?: string
  state?: string
  agent?: string
  model?: string
  summary?: string
  body?: string
}

export function parseSubagentText(text: string): ParsedSubagentMessage | undefined {
  const trimmed = text.trim()
  const match =
    trimmed.match(/^<subagent\b([^>]*)>([\s\S]*?)<\/subagent>/i) ??
    trimmed.match(/^<subagent\b([^>]*)>([\s\S]*)$/i)
  if (!match) return undefined
  const attrs = match[1] ?? ""
  const body = (match[2] ?? "").trim()
  const attr = (name: string) => attrs.match(new RegExp(`\\b${name}="([^"]*)"`, "i"))?.[1]
  const summary = body.split("\n").map((line) => line.trim()).find(Boolean)
  return {
    id: attr("id") ?? attr("sessionID") ?? attr("session_id"),
    state: attr("state"),
    agent: attr("agent"),
    model: attr("model"),
    summary,
    body: body || undefined,
  }
}

export type ParsedObserverMessage = {
  kind?: string
  summary?: string
  body?: string
}

export type ParsedRuntimeMessage = {
  variant: "retry" | "resume" | "continuation" | "automation" | "generic"
  label: string
  summary?: string
  body?: string
}

export type StructuredEventPayload =
  | { kind: "job_completed"; category: "job"; data: ParsedJobCompleted }
  | { kind: "job_restart"; category: "job"; data: ParsedJobRestart }
  | { kind: "scheduled_job"; category: "runtime"; data: ParsedScheduledJob }
  | { kind: "subagent"; category: "subagent"; data: ParsedSubagentMessage }
  | { kind: "observer"; category: "observer"; data: ParsedObserverMessage }
  | { kind: "runtime"; category: "runtime"; data: ParsedRuntimeMessage }

function firstNonEmptyLine(text: string): string | undefined {
  return text.split(/\r?\n/).map((line) => line.trim()).find(Boolean)
}

export function parseStructuredEventPayload(
  text: string,
  metadata?: Record<string, unknown>,
  description?: string,
): StructuredEventPayload | undefined {
  const trimmed = text.trim()
  const source = typeof metadata?.source === "string" && metadata.source ? metadata.source : undefined

  const jobCompleted = parseJobCompletedText(trimmed)
  if (jobCompleted) return { kind: "job_completed", category: "job", data: jobCompleted }
  if (source === "job") {
    return {
      kind: "job_completed",
      category: "job",
      data: {
        id: typeof metadata?.jobID === "string" ? metadata.jobID : undefined,
        status: typeof metadata?.status === "string" ? metadata.status : undefined,
        command: description ?? firstNonEmptyLine(trimmed),
        tail: trimmed || undefined,
      },
    }
  }

  const jobRestart = parseJobRestartText(trimmed)
  if (jobRestart) return { kind: "job_restart", category: "job", data: jobRestart }
  if (source === "job_restart") {
    return {
      kind: "job_restart",
      category: "job",
      data: {
        id: typeof metadata?.jobID === "string" ? metadata.jobID : undefined,
        reason: typeof metadata?.reason === "string" ? metadata.reason : undefined,
        prompt: description ?? firstNonEmptyLine(trimmed),
        body: trimmed || undefined,
      },
    }
  }

  const scheduled = parseScheduledJobText(trimmed)
  if (scheduled) return { kind: "scheduled_job", category: "runtime", data: scheduled }
  if (source === "scheduled_job") {
    return {
      kind: "scheduled_job",
      category: "runtime",
      data: {
        id: typeof metadata?.jobID === "string" ? metadata.jobID : undefined,
        run:
          typeof metadata?.runNumber === "number" || typeof metadata?.runNumber === "string"
            ? String(metadata.runNumber)
            : undefined,
        prompt: description ?? firstNonEmptyLine(trimmed),
        body: trimmed || undefined,
      },
    }
  }

  const subagent = parseSubagentText(trimmed)
  if (subagent) return { kind: "subagent", category: "subagent", data: subagent }
  if (source === "subagent") {
    return {
      kind: "subagent",
      category: "subagent",
      data: {
        id: typeof metadata?.childID === "string" ? metadata.childID : undefined,
        state: typeof metadata?.state === "string" ? metadata.state : undefined,
        agent: typeof metadata?.agent === "string" ? metadata.agent : undefined,
        summary: description ?? firstNonEmptyLine(trimmed),
        body: trimmed || undefined,
      },
    }
  }

  const obsMatch = trimmed.match(/^\[observer(?:\s+([^\]]+))?\]\s*([\s\S]*)$/i)
  if (source === "observer" || obsMatch) {
    const body = obsMatch ? (obsMatch[2] ?? "").trim() : trimmed
    return {
      kind: "observer",
      category: "observer",
      data: {
        kind: obsMatch?.[1]?.trim() || (typeof metadata?.kind === "string" ? metadata.kind : undefined),
        summary: description ?? firstNonEmptyLine(body),
        body: body || undefined,
      },
    }
  }

  const contMatch = trimmed.match(/^\[Step Budget Continuation\]\s*([\s\S]*)$/i)
  if (contMatch) {
    const body = (contMatch[1] ?? "").trim()
    return {
      kind: "runtime",
      category: "runtime",
      data: {
        variant: "continuation",
        label: "Step budget continuation",
        summary: firstNonEmptyLine(body) ?? description,
        body: body || undefined,
      },
    }
  }

  if (source === "automation") {
    return {
      kind: "runtime",
      category: "runtime",
      data: {
        variant: "automation",
        label: "Automation",
        summary: description ?? firstNonEmptyLine(trimmed),
        body: trimmed || undefined,
      },
    }
  }

  if (source?.startsWith("runtime:")) {
    const variant =
      source === "runtime:auto_retry"
        ? "retry"
        : source === "runtime:recovery_resume"
          ? "resume"
          : "generic"
    const label =
      variant === "retry"
        ? "Auto retry"
        : variant === "resume"
          ? "Recovery resume"
          : source.slice("runtime:".length).replaceAll("_", " ")
    return {
      kind: "runtime",
      category: "runtime",
      data: {
        variant,
        label,
        summary: description ?? firstNonEmptyLine(trimmed),
        body: trimmed || undefined,
      },
    }
  }

  return undefined
}

export function isLegacyStructuredUserMessage(message: SessionMessageInfo): boolean {
  if (message.type !== "user") return false
  return parseStructuredEventPayload(message.text, message.metadata) !== undefined
}

export function isStructuredSyntheticNotice(message: SessionMessageInfo): boolean {
  if (message.type !== "synthetic" || isPeerNotice(message)) return false
  return parseStructuredEventPayload(message.text, message.metadata, message.description) !== undefined
}

// Like the TUI, background work reports its outcome as its own row where it finished, never folded into a group.
// A subagent's outcome follows the subagent setting, so it shows wherever its launch does.
export function timelineNoticePlacement(message: SessionMessageInfo, detail: TimelineDetail): TimelinePlacement {
  if (isPeerNotice(message)) return "separate"
  const source = message.type === "synthetic" ? message.metadata?.source : undefined
  const placement = source === "subagent" ? detail.subagents.placement : detail.notices.placement

  if (placement === "hidden") return timelineNoticeRequired(message) ? "separate" : "hidden"

  return source === "subagent" || source === "shell" || source === "job" || source === "job_restart"
    ? "separate"
    : placement
}

export function timelineNoticeRequired(message: SessionMessageInfo) {
  if (message.type === "compaction") return message.status !== "completed" || Boolean(message.metadata?.handoff)

  if (message.type !== "synthetic") return false
  if (isPeerNotice(message)) return true
  const metadata = message.metadata
  if (metadata?.source === "job") {
    const parsed = parseJobCompletedText(message.text.trim())
    if (parsed?.status === "failed") return true
  }

  return (
    metadata?.state === "error" ||
    (metadata?.source === "shell" && metadata.state === "completed" && shellResultFailed(metadata))
  )
}
