import { createSignal } from "solid-js"
import type { ServerSDK } from "@/runtime/server/client"
import { isConfigObject } from "@/settings/agentic/config"

export interface AcpStreamItem {
  id: string
  sessionId: string
  kind: "assistant" | "thought" | "plan" | "tool" | "error" | "system"
  title?: string
  text: string
  timestamp: number
}

const [bySession, setBySession] = createSignal<Record<string, AcpStreamItem[]>>({})
const [busySessions, setBusySessions] = createSignal<Record<string, boolean>>({})
const [lastSwitch, setLastSwitch] = createSignal<{ profileID: string; reason: string; at: number }>()

let nextItemSeq = 1
const MAX_STREAM_ITEMS = 80

function pushOrAppendChunk(
  sessionId: string,
  kind: "assistant" | "thought",
  text: string,
) {
  if (!text) return
  setBySession((cur) => {
    const prev = cur[sessionId] ?? []
    const last = prev[prev.length - 1]
    const nextList =
      last && last.kind === kind && Date.now() - last.timestamp < 5_000
        ? [...prev.slice(0, -1), { ...last, text: last.text + text, timestamp: Date.now() }]
        : [
            ...prev.slice(-(MAX_STREAM_ITEMS - 1)),
            {
              id: `acp_item_${nextItemSeq++}`,
              sessionId,
              kind,
              text,
              timestamp: Date.now(),
            },
          ]
    return { ...cur, [sessionId]: nextList }
  })
}

function appendDiscreteItem(
  sessionId: string,
  kind: AcpStreamItem["kind"],
  text: string,
  title?: string,
) {
  setBySession((cur) => {
    const prev = cur[sessionId] ?? []
    return {
      ...cur,
      [sessionId]: [
        ...prev.slice(-(MAX_STREAM_ITEMS - 1)),
        {
          id: `acp_item_${nextItemSeq++}`,
          sessionId,
          kind,
          title,
          text,
          timestamp: Date.now(),
        },
      ],
    }
  })
}

export function clearAcpSessionStream(sessionId: string) {
  setBySession((cur) => ({ ...cur, [sessionId]: [] }))
}

export function setAcpSessionBusy(sessionId: string, busy: boolean) {
  setBusySessions((cur) => ({ ...cur, [sessionId]: busy }))
}

export function acpSessionItems(sessionId: string): AcpStreamItem[] {
  return bySession()[sessionId] ?? []
}

export function isAcpSessionBusy(sessionId: string): boolean {
  return busySessions()[sessionId] === true
}

export function lastAcpProfileSwitch() {
  return lastSwitch()
}

function formatPlanText(update: Record<string, unknown>): string {
  const entries = Array.isArray(update.entries) ? update.entries.filter(isConfigObject) : []
  if (entries.length === 0) return "Plan updated"
  return entries
    .map((entry) => {
      const status = typeof entry.status === "string" ? entry.status : "pending"
      const content = typeof entry.content === "string" ? entry.content : ""
      return `[${status}] ${content}`
    })
    .join("\n")
}

function extractTextDelta(update: Record<string, unknown>): string {
  const content = isConfigObject(update.content) ? update.content : undefined
  if (content && typeof content.text === "string") return content.text
  if (typeof update.text === "string") return update.text
  return ""
}

/**
 * Subscribe to real-time `antigravity.acp.*` SSE events on the active ServerSDK.
 * Returns an unsubscribe cleanup callback.
 */
function readSessionId(data: Record<string, unknown>): string | undefined {
  if (typeof data.sessionID === "string") return data.sessionID
  if (typeof data.sessionId === "string") return data.sessionId
  return undefined
}

export function attachAcpEventStream(
  sdk: ServerSDK,
  callbacks: {
    invalidateStatus: () => void
    invalidateQuotas: () => void
  },
): () => void {
  return sdk.event.listen((raw) => {
    const event = raw as { type: string; data: unknown }
    const data = isConfigObject(event.data) ? event.data : {}
    switch (event.type) {
      case "antigravity.acp.session_update": {
        const sessionId = readSessionId(data)
        const update = isConfigObject(data.update) ? data.update : undefined
        if (!sessionId || !update) return
        setAcpSessionBusy(sessionId, true)
        const kind = typeof update.sessionUpdate === "string" ? update.sessionUpdate : ""
        if (kind === "agent_message_chunk") {
          pushOrAppendChunk(sessionId, "assistant", extractTextDelta(update))
        } else if (kind === "agent_thought_chunk") {
          pushOrAppendChunk(sessionId, "thought", extractTextDelta(update))
        } else if (kind === "plan") {
          appendDiscreteItem(sessionId, "plan", formatPlanText(update), "Plan")
        } else if (kind === "tool_call" || kind === "tool_call_update") {
          const title = typeof update.title === "string" ? update.title : "Tool execution"
          const status = typeof update.status === "string" ? update.status : ""
          const toolId = typeof update.toolCallId === "string" ? update.toolCallId : ""
          appendDiscreteItem(sessionId, "tool", `${title}${status ? ` (${status})` : ""}`, toolId)
        }
        return
      }
      case "antigravity.acp.turn_completed": {
        const sessionId = readSessionId(data)
        const reason = typeof data.stopReason === "string" ? data.stopReason : "end_turn"
        if (sessionId) {
          setAcpSessionBusy(sessionId, false)
          appendDiscreteItem(sessionId, "system", `Turn completed (${reason})`)
        }
        callbacks.invalidateStatus()
        callbacks.invalidateQuotas()
        return
      }
      case "antigravity.acp.turn_failed": {
        const sessionId = readSessionId(data)
        const failure = isConfigObject(data.failure) ? data.failure : undefined
        const error =
          (failure && typeof failure.message === "string" && failure.message) ||
          (typeof data.error === "string" && data.error) ||
          "Turn failed"
        if (sessionId) {
          setAcpSessionBusy(sessionId, false)
          appendDiscreteItem(sessionId, "error", error)
        }
        callbacks.invalidateStatus()
        return
      }
      case "antigravity.acp.permission_requested":
      case "antigravity.acp.permission_resolved":
      case "antigravity.acp.question_requested":
      case "antigravity.acp.question_resolved":
        callbacks.invalidateStatus()
        return
      case "antigravity.acp.profile_switched": {
        const profileID = typeof data.profileID === "string" ? data.profileID : "default"
        const reason = typeof data.reason === "string" ? data.reason : "manual"
        setLastSwitch({ profileID, reason, at: Date.now() })
        callbacks.invalidateStatus()
        callbacks.invalidateQuotas()
        return
      }
      case "antigravity.acp.usage_updated":
        callbacks.invalidateStatus()
        callbacks.invalidateQuotas()
        return
    }
  })
}
