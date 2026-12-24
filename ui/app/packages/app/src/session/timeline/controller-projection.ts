import type { ModelRef, SessionInboxInfo, SessionMessageInfo } from "@escape/client/promise"
import type { SessionMessageHandoff } from "@/session/handoff"

// Projects a submitted prompt, and the agent and model switches it makes, until the server's echoes replace them.
// The session's live selection takes each switch's echo, so a switch projects only while the session still differs.
export function applyTimelineMessageHandoff(
  messages: SessionMessageInfo[],
  handoff: SessionMessageHandoff | undefined,
  session: { agent?: string; model?: ModelRef; revert?: { messageID: string } } | undefined,
) {
  if (!handoff) return messages
  const revertMessageID = session?.revert?.messageID
  if (revertMessageID && handoff.message.id >= revertMessageID) return messages
  const notices = handoffNotices(handoff, session)
  const index = messages.findIndex((message) => message.id === handoff.message.id)

  if (index < 0) return [...messages, ...notices, handoff.message]
  const message = messages[index]
  const filled = message.type === "user" && !message.files?.length

  if (!filled && notices.length === 0) return messages

  return [
    ...messages.slice(0, index),
    ...notices,
    filled ? { ...message, files: handoff.message.files } : message,
    ...messages.slice(index + 1),
  ]
}

function handoffNotices(
  handoff: SessionMessageHandoff,
  session: { agent?: string; model?: ModelRef } | undefined,
): SessionMessageInfo[] {
  const time = { created: handoff.message.time.created }
  const selection = handoff.selection

  const effectiveVariant = (variant: string | undefined) => {
    const trimmed = variant?.trim()
    return trimmed && trimmed.toLowerCase() !== "default" ? trimmed : undefined
  }

  return [
    ...(session?.agent && session.agent !== selection.agent
      ? [
          {
            id: `${handoff.message.id}_agent`,
            type: "agent-switched" as const,
            agent: selection.agent,
            previous: session.agent,
            time,
          },
        ]
      : []),
    ...(session?.model &&
    (session.model.providerID !== selection.model.providerID ||
      session.model.id !== selection.model.id ||
      effectiveVariant(session.model.variant) !== effectiveVariant(selection.model.variant))
      ? [
          {
            id: `${handoff.message.id}_model`,
            type: "model-switched" as const,
            model: selection.model,
            previous: session.model,
            time,
          },
        ]
      : []),
  ]
}

export function visibleTimelineMessages(
  messages: SessionMessageInfo[],
  pending: SessionInboxInfo[],
  revertMessageID?: string,
  options?: { includeQueued?: boolean; includeQueuedSynthetic?: boolean },
) {
  const includeQueuedUser = options?.includeQueued ?? false
  const includeQueuedSynthetic = options?.includeQueuedSynthetic ?? includeQueuedUser

  const queuedUser = new Set(
    pending.flatMap((item) => (item.type === "user" && item.delivery === "queue" ? [item.id] : [])),
  )

  const queuedSynthetic = new Set(
    pending.flatMap((item) => (item.type === "synthetic" && item.delivery === "queue" ? [item.id] : [])),
  )

  const inputs = new Set(
    pending.flatMap((item) =>
      (item.type === "user" && item.delivery === "steer") || (item.type === "synthetic" && item.delivery !== "queue")
        ? [item.id]
        : [],
    ),
  )

  if (queuedUser.size === 0 && queuedSynthetic.size === 0 && inputs.size === 0 && !revertMessageID) return messages

  const visible = messages.filter((message) => {
    if (revertMessageID && message.id >= revertMessageID) return false
    if (!includeQueuedUser && queuedUser.has(message.id)) return false
    if (!includeQueuedSynthetic && queuedSynthetic.has(message.id)) return false
    return true
  })

  const queuedVisibleSet = new Set([
    ...(includeQueuedUser ? queuedUser : []),
    ...(includeQueuedSynthetic ? queuedSynthetic : []),
  ])
  const queuedVisible = queuedVisibleSet.size > 0
  if (inputs.size === 0 && !queuedVisible) return visible

  const tailSet = new Set([...inputs, ...queuedVisibleSet])
  const withoutTail = visible.filter((message) => !tailSet.has(message.id))
  const steerRows = visible.filter((message) => inputs.has(message.id))
  const queuedRows = queuedVisible
    ? visible.filter((message) => queuedVisibleSet.has(message.id) && !inputs.has(message.id))
    : []

  // Undelivered inputs do not own assistant work, so they stay below the active work like the TUI.
  // They keep admission order: the server delivers steers in that order, so delivery moves nothing.
  // Queued subagent inputs wait below active work and steers until the current turn settles.
  // A pre-promotion failure ends in a failed idle marker with no assistant work, so keep that marker
  // after the input that triggered it.
  const tail = withoutTail.at(-1)

  if (tail?.type === "idle" && tail.outcome === "failed" && steerRows.length > 0) {
    const start = visible.slice(0, -1).findLastIndex((message) => message.type === "idle") + 1

    if (
      visible.slice(start, -1).some((message) => inputs.has(message.id)) &&
      !visible.slice(start, -1).some((message) => message.type === "assistant")
    ) {
      const rest = visible.slice(0, -1)

      return [
        ...rest.filter((message) => !tailSet.has(message.id)),
        ...rest.filter((message) => inputs.has(message.id)),
        tail,
        ...queuedRows,
      ]
    }
  }

  return [...withoutTail, ...steerRows, ...queuedRows]
}

export function timelineChildTitle(input: {
  parentID?: string
  taskDescription?: string
  title?: string
  fallback: string
}) {
  if (!input.parentID) return input.title ?? ""

  if (input.taskDescription) return input.taskDescription

  return input.title?.replace(/\s+\(@[^)]+ subagent\)$/, "") || input.fallback
}
