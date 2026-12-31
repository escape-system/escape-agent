import type {
  ModelRef,
  SessionMessageAssistant,
  SessionMessageIdle,
  SessionMessageInfo,
  SessionMessageShell,
  SessionMessageUser,
  SessionStatus,
} from "@escape/client/promise"
import { Effect, Option, Predicate, Schema } from "effect"
import { createMemo, mapArray, type Accessor } from "solid-js"
import {
  currentContentDefaultOpen,
  currentToolFailed,
  currentToolGroupedRead,
  currentToolHasLoadedFiles,
} from "../message/current-tool-state"
import { TimelineRow, type PartGroup, type PartRef, type TimelineRowMap } from "./timeline-row"
import {
  isPeerNotice,
  isStructuredSyntheticNotice,
  timelineCategory,
  timelineNoticePlacement,
  timelineNoticeRequired,
  type TimelineDetail,
} from "./detail"
import { compactionInFlight, emptyCompaction, foldCompaction, type CompactionState } from "./compaction-state"
import type { SessionSummary } from "../context"
import {
  classifyCanonicalTool,
  isExecCanonicalTool,
  isFileChangeCanonicalTool,
} from "../tools/canonical-tool"

export { TimelineRow, type PartGroup, type PartRef, type TimelineRowMap }
export { selectAttachedSubagents } from "../tools/subagent-workers"

export type ReasoningMode = "hidden" | "compact" | "full"

type Notice = Exclude<SessionMessageInfo, { type: "user" | "assistant" | "shell" | "idle" }>

type Peer = Extract<SessionMessageInfo, { type: "synthetic" }>

type FailedIdle = SessionMessageIdle & {
  outcome: "failed"
  error: NonNullable<SessionMessageIdle["error"]>
}

type Entry =
  | { type: "assistant"; message: SessionMessageAssistant }
  | { type: "subagent"; session: SessionSummary }
  | { type: "notice"; message: Notice }
  | { type: "idle"; message: FailedIdle }
  | { type: "diff"; message: SessionMessageIdle; from: string; files: string[] }

type Content = SessionMessageAssistant["content"][number]

type GroupRow = Extract<TimelineRow.TimelineRow, { _tag: "AssistantPart" }>

type PriorGroup = { index: number; row: GroupRow }

const decodeJson = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Unknown))

const decodeString = Schema.decodeUnknownOption(Schema.String)

// A field of the wrong type decodes as absent, so one bad field does not discard its neighbours.
function lenient<S extends Schema.Top>(schema: S) {
  return Schema.optionalKey(schema.pipe(Schema.catchDecoding(() => Effect.succeedNone)))
}

const decodeLocalAgent = Schema.decodeUnknownOption(Schema.Struct({ agent: Schema.String }))

const decodeLocalModel = Schema.decodeUnknownOption(
  Schema.Struct({
    model: Schema.Struct({
      id: lenient(Schema.String),
      modelID: lenient(Schema.String),
      providerID: Schema.String,
      variant: lenient(Schema.String),
    }),
  }),
)

const decodeErrorEnvelope = Schema.decodeUnknownOption(
  Schema.Struct({ error: Schema.optionalKey(Schema.Unknown), message: lenient(Schema.String) }),
)

const decodeErrorDetails = Schema.decodeUnknownOption(
  Schema.Struct({ type: lenient(Schema.String), message: lenient(Schema.String), code: lenient(Schema.String) }),
)

export type TimelineProjectionInput = {
  sessionMessages: SessionMessageInfo[]
  status: SessionStatus
  reasoningMode: ReasoningMode
  shellToolDefaultOpen?: boolean
  editToolDefaultOpen?: boolean
  timelineDetail?: TimelineDetail
  pendingInputIDs?: ReadonlySet<string>
  queuedCompactionIDs?: readonly string[]
  /** The session's folded compaction record; the timeline renders at most one row from it. */
  compaction?: CompactionState
  turnDiffs?: boolean
  previousRows?: TimelineRow.TimelineRow[]
  /** Coordinator-attached child sessions surfaced inline as native subagent rows. */
  subagentSessions?: readonly SessionSummary[]
}

/**
 * A queued-only record for callers that still pass raw inbox IDs. Folding them keeps one
 * code path, so a duplicate ID can never mint a second row.
 */
export function queuedCompactionState(ids: readonly string[]): CompactionState {
  return ids.reduce((state, inboxID, index) => foldCompaction(state, { type: "queued", at: index + 1, inboxID }), emptyCompaction)
}

export function createTimelineProjection(input: TimelineProjectionInput) {
  const sessionMessageByID = new Map(input.sessionMessages.map((message) => [message.id, message] as const))
  const compaction = input.compaction ?? queuedCompactionState(input.queuedCompactionIDs ?? [])

  const projection = Timeline.constructSessionMessageRows(
    input.sessionMessages,
    input.reasoningMode !== "hidden",
    input.status,
    input.pendingInputIDs,
    input.shellToolDefaultOpen ?? false,
    input.editToolDefaultOpen ?? false,
    undefined,
    input.timelineDetail,
    input.queuedCompactionIDs,
    input.turnDiffs,
    compaction,
    input.subagentSessions,
  )

  const rows = reuseTimelineRows(input.previousRows, projection.rows)
  const rowByKey = new Map(rows.map((row) => [TimelineRow.key(row), row] as const))
  const messageRowIndex = new Map<string, number>()
  const messageLastRowIndex = new Map<string, number>()
  const lastAssistantGroupKey = new Map<string, string>()

  rows.forEach((row, index) => {
    if (!messageRowIndex.has(row.userMessageID)) messageRowIndex.set(row.userMessageID, index)
    messageLastRowIndex.set(row.userMessageID, index)

    if (Predicate.isTagged(row, "AssistantPart")) lastAssistantGroupKey.set(row.userMessageID, row.group.key)
  })

  return {
    activeMessageID: projection.activeMessageID,
    assistantMessagesByParent: indexAssistantMessages(input.sessionMessages),
    lastAssistantGroupKey,
    messageByID: sessionMessageByID,
    messageRowIndex,
    messageLastRowIndex,
    rowByKey,
    rows,
    sessionMessageByID,
    userContextByID: indexUserContext(input.sessionMessages),
  }
}

export function createReactiveTimelineProjection(input: {
  sessionMessages: Accessor<SessionMessageInfo[]>
  status: Accessor<SessionStatus>
  reasoningMode: Accessor<ReasoningMode>
  shellToolDefaultOpen?: Accessor<boolean>
  editToolDefaultOpen?: Accessor<boolean>
  timelineDetail?: Accessor<TimelineDetail>
  pendingInputIDs?: Accessor<ReadonlySet<string>>
  queuedCompactionIDs?: Accessor<readonly string[]>
  compaction?: Accessor<CompactionState>
  /** Summarize each finished turn's changed files after it. */
  turnDiffs?: Accessor<boolean>
  /** Coordinator-attached child sessions surfaced inline as native subagent rows. */
  subagentSessions?: Accessor<readonly SessionSummary[]>
}) {
  const sessionMessages = createMemo(() => input.sessionMessages())

  const sessionMessageByID = createMemo(
    () => new Map(sessionMessages().map((message) => [message.id, message] as const)),
  )

  const userContextByID = createMemo(() => indexUserContext(sessionMessages()))
  const assistantMessagesByParent = createMemo(() => indexAssistantMessages(sessionMessages()))

  // Row structure depends on the empty/non-empty boundary, not each text delta.
  // Keep the original content objects so row renderers still read live text.
  const textParts = mapArray(
    () =>
      sessionMessages().flatMap((message) =>
        message.type === "assistant" ? message.content.filter((content) => content.type !== "tool") : [],
      ),
    (content) => [content, createMemo(() => !!content.text.trim())] as const,
  )

  const textVisible = createMemo(() => new Map<Content, Accessor<boolean>>(textParts()))

  const projection = createMemo(() =>
    Timeline.constructSessionMessageRows(
      sessionMessages(),
      input.reasoningMode() !== "hidden",
      input.status(),
      input.pendingInputIDs?.(),
      input.shellToolDefaultOpen?.() ?? false,
      input.editToolDefaultOpen?.() ?? false,
      (content, showReasoning, detail) => {
        if (content.type === "tool") return renderable(content, showReasoning, detail)
        if (!(content.type === "text" || (detail ? detail.thinking.placement !== "hidden" : showReasoning))) {
          return false
        }
        const visible = textVisible().get(content)
        return visible ? visible() : !!content.text.trim()
      },
      input.timelineDetail?.(),
      input.queuedCompactionIDs?.(),
      input.turnDiffs?.(),
      input.compaction?.() ?? queuedCompactionState(input.queuedCompactionIDs?.() ?? []),
      input.subagentSessions?.(),
    ),
  )

  const activeMessageID = createMemo(() => projection().activeMessageID)

  const rows = createMemo((previous: TimelineRow.TimelineRow[] | undefined) =>
    reuseTimelineRows(previous, projection().rows),
  )

  const rowByKey = createMemo(() => new Map(rows().map((row) => [TimelineRow.key(row), row] as const)))

  const messageRowIndex = createMemo(() => {
    const result = new Map<string, number>()
    rows().forEach((row, index) => {
      if (result.has(row.userMessageID)) return
      result.set(row.userMessageID, index)
    })

    return result
  })

  const messageLastRowIndex = createMemo(() => {
    const result = new Map<string, number>()
    rows().forEach((row, index) => result.set(row.userMessageID, index))

    return result
  })

  const lastAssistantGroupKey = createMemo(() => {
    const result = new Map<string, string>()
    rows().forEach((row) => {
      if (Predicate.isTagged(row, "AssistantPart")) result.set(row.userMessageID, row.group.key)
    })

    return result
  })

  return {
    activeMessageID,
    assistantMessagesByParent,
    lastAssistantGroupKey,
    messageByID: sessionMessageByID,
    messageRowIndex,
    messageLastRowIndex,
    rowByKey,
    rows,
    sessionMessageByID,
    userContextByID,
  }
}

export namespace Timeline {
  export function constructSessionMessageRows(
    messages: SessionMessageInfo[],
    showReasoning: boolean,
    status: SessionStatus,
    pendingInputIDs?: ReadonlySet<string>,
    shellToolDefaultOpen = false,
    editToolDefaultOpen = false,
    isRenderable = renderable,
    detail?: TimelineDetail,
    queuedCompactionIDs: readonly string[] = [],
    turnDiffs = false,
    compaction?: CompactionState,
    subagentSessions: readonly SessionSummary[] = [],
  ) {
    type Turn = {
      id: string
      time: { created: number }
      user?: SessionMessageUser
      peer?: Peer
      /** A peer row that replies to an earlier question: it never opens a Q&A pair. */
      answer?: boolean
      replyTo?: string
      shell?: SessionMessageShell
      entries: Entry[]
    }

    const turns: Turn[] = []
    const turnByUserID = new Map<string, Turn>()
    const leading: Notice[] = []
    let current: Turn | undefined
    let lastDeliveredTurn: Turn | undefined
    // Everything since the last idle marker is one turn, including prompts steered in meanwhile.
    let execution: { opener: string; turn: Turn; files: Set<string> } | undefined

    // A live compaction owns the session's single compaction row, so its running message must not
    // also render as a notice: that duplication is what showed "queued" and "running" together.
    // A caller that still passes raw inbox IDs folds them here, so every path shares one row.
    const record = compaction ?? queuedCompactionState(queuedCompactionIDs)
    const liveCompaction = compactionInFlight(record) ? record : undefined
    const source = liveCompaction
      ? messages.filter((message) => !(message.type === "compaction" && message.status === "running"))
      : messages

    const toolSessionIDs = new Set<string>()
    source.forEach((message) => {
      if (message.type !== "assistant") return
      message.content.forEach((content) => {
        if (content.type !== "tool" || (content.name !== "subagent" && content.name !== "task")) return
        const meta =
          content.state.status === "running" || content.state.status === "completed"
            ? (content.state.metadata as { sessionID?: unknown; sessionId?: unknown } | undefined)
            : undefined
        const id =
          typeof meta?.sessionID === "string" && meta.sessionID
            ? meta.sessionID
            : typeof meta?.sessionId === "string" && meta.sessionId
              ? meta.sessionId
              : undefined
        if (id) toolSessionIDs.add(id)
      })
    })

    const seenAttached = new Set<string>()
    const attachedSubagents = subagentSessions
      .filter((session) => {
        if (!session?.id || seenAttached.has(session.id) || toolSessionIDs.has(session.id)) return false
        if ((session as { time?: { archived?: number } }).time?.archived) return false
        const failed = session.outcome === "failed" || session.outcome === "interrupted"
        if (detail?.subagents.placement === "hidden" && !failed) return false
        seenAttached.add(session.id)
        return true
      })
      .slice()
      .sort((a, b) => (a.time.created ?? 0) - (b.time.created ?? 0) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))

    let nextAttached = 0
    const pushAttached = (target: Turn | undefined, session: SessionSummary) => {
      const owner =
        target ??
        (() => {
          const fallback: Turn = { id: session.id, time: { created: session.time.created ?? 0 }, entries: [] }
          turns.push(fallback)
          current = fallback
          lastDeliveredTurn = fallback
          return fallback
        })()
      owner.entries.push({ type: "subagent", session })
    }

    source.forEach((message) => {
      if (pendingInputIDs?.has(message.id)) {
        while (nextAttached < attachedSubagents.length) {
          pushAttached(lastDeliveredTurn ?? current, attachedSubagents[nextAttached++]!)
        }
      } else {
        const messageTime = message.time?.created ?? 0
        while (
          nextAttached < attachedSubagents.length &&
          (attachedSubagents[nextAttached]!.time.created ?? 0) < messageTime
        ) {
          pushAttached(lastDeliveredTurn ?? current, attachedSubagents[nextAttached++]!)
        }
      }

      if (message.type === "synthetic" && isPeerNotice(message)) {
        if (turnByUserID.has(message.id)) return
        const cancelled = message.metadata?.cancelled === true
        const replyTo = peerReplyTo(message)
        const turn: Turn = {
          id: message.id,
          time: message.time,
          peer: message,
          entries: [],
          ...(message.metadata?.kind === "answer" ? { answer: true } : {}),
          ...(replyTo ? { replyTo } : {}),
        }
        turns.push(turn)
        turnByUserID.set(message.id, turn)
        if (cancelled) return
        current = turn

        // Undelivered input has not joined the turn yet.
        if (!pendingInputIDs?.has(message.id)) {
          lastDeliveredTurn = turn
          execution = { opener: execution?.opener ?? message.id, turn, files: execution?.files ?? new Set() }
        }

        return
      }

      if (isNotice(message)) {
        if (current) current.entries.push({ type: "notice", message })

        if (!current) leading.push(message)

        return
      }

      if (message.type === "shell") {
        const turn: Turn = { id: message.id, time: message.time, shell: message, entries: [] }
        turns.push(turn)
        current = turn
        lastDeliveredTurn = turn

        return
      }

      if (message.type === "user") {
        if (turnByUserID.has(message.id)) return
        const cancelled = message.metadata?.cancelled === true
        const turn: Turn = { id: message.id, time: message.time, user: message, entries: [] }
        turns.push(turn)
        turnByUserID.set(message.id, turn)
        if (cancelled) return
        current = turn

        // Undelivered input has not joined the turn yet.
        if (!pendingInputIDs?.has(message.id)) {
          lastDeliveredTurn = turn
          execution = { opener: execution?.opener ?? message.id, turn, files: execution?.files ?? new Set() }
        }

        return
      }

      if (message.type === "idle") {
        appendIdle(message)

        // The summary follows the turn's last prompt, after any failure the marker reports.
        // Sorted like the diff route's git order, so the list keeps its order when the diffs arrive.
        if (turnDiffs && execution?.files.size)
          execution.turn.entries.push({
            type: "diff",
            message,
            from: execution.opener,
            files: [...execution.files].sort(),
          })
        execution = undefined

        return
      }

      if (message.type !== "assistant") return
      message.snapshot?.files?.forEach((file) => execution?.files.add(file))
      const existing = current?.user || current?.peer ? current : undefined

      if (existing) {
        existing.entries.push({ type: "assistant", message })
        current = existing
        lastDeliveredTurn = existing

        return
      }

      if (current && !current.user && !current.peer && !current.shell) {
        current.entries.push({ type: "assistant", message })
        lastDeliveredTurn = current

        return
      }

      const turn: Turn = { id: message.id, time: message.time, entries: [{ type: "assistant", message }] }
      turns.push(turn)
      current = turn
      lastDeliveredTurn = turn
    })

    while (nextAttached < attachedSubagents.length) {
      pushAttached(lastDeliveredTurn ?? current, attachedSubagents[nextAttached++]!)
    }

    // A peer answer follows the question it replies to, so the pair reads in order even when the
    // answer reaches this client first. Answers with no resolvable question keep their place.
    const orderedTurns = (() => {
      if (!turns.some((turn) => turn.answer)) return turns
      const ordered: Turn[] = []
      const answers: Turn[] = []
      turns.forEach((turn) => (turn.answer && turn.replyTo ? answers.push(turn) : ordered.push(turn)))
      answers.forEach((answer) => {
        const at = ordered.findIndex((turn) => turn.id === answer.replyTo)
        if (at < 0) ordered.push(answer)
        else ordered.splice(at + 1, 0, answer)
      })

      return ordered
    })()

    function appendIdle(message: SessionMessageIdle) {
      if (!isFailedIdle(message)) return
      const last = current?.entries.at(-1)

      if (
        last?.type === "notice" &&
        last.message.type === "compaction" &&
        last.message.status === "failed" &&
        !isInterrupted(last.message.error)
      )
        return

      const lastStep = current?.entries.findLast((entry) => entry.type === "assistant" || entry.type === "idle")

      if (lastStep?.type === "assistant" && lastStep.message.error && !isInterrupted(lastStep.message.error)) return

      if (current && !current.shell) {
        current.entries.push({ type: "idle", message })

        return
      }

      const turn: Turn = { id: message.id, time: message.time, entries: [{ type: "idle", message }] }
      turns.push(turn)
      current = turn
    }

    const activeMessageID =
      orderedTurns.findLast(
        (turn) => !pendingInputIDs?.has(turn.id) || turn.entries.some((entry) => entry.type === "idle"),
      )?.id ?? orderedTurns.at(-1)?.id

    const commentary = new Set(
      detail && detail.commentary.placement !== "separate"
        ? orderedTurns.flatMap((turn) =>
            turnCommentary(turn.entries, turn.id !== activeMessageID || status.type === "idle", (content) =>
              isRenderable(content, showReasoning, detail),
            ),
          )
        : [],
    )

    const visible = (content: Content, showReasoning: boolean, detail?: TimelineDetail) =>
      !(detail?.commentary.placement === "hidden" && commentary.has(content)) &&
      isRenderable(content, showReasoning, detail)

    const visibleNotice = (message: Notice) =>
      !isNoopModelSwitch(message) && (!detail || timelineNoticePlacement(message, detail) !== "hidden")

    const visibleTurns = detail
      ? orderedTurns.filter((turn) => {
          if (turn.user || turn.peer) return true

          if (turn.shell && (detail.shell.placement !== "hidden" || shellFailed(turn.shell))) return true

          return turn.entries.some((entry) =>
            entry.type === "notice"
              ? visibleNotice(entry.message)
              : entry.type === "subagent" ||
                entry.type === "idle" ||
                entry.type === "diff" ||
                !!entry.message.error ||
                !!entry.message.retry ||
                entry.message.content.some((content) => visible(content, showReasoning, detail)),
          )
        })
      : orderedTurns

    const rows: TimelineRow.TimelineRow[] = [
      ...leading.flatMap((message) =>
        visibleNotice(message)
          ? [new TimelineRow.Notice({ userMessageID: orderedTurns[0]?.id ?? message.id, messageID: message.id })]
          : [],
      ),
      ...visibleTurns.flatMap((turn, index) => {
        if (turn.shell)
          return [
            ...(index > 0 ? [new TimelineRow.TurnGap({ userMessageID: turn.id })] : []),
            ...(!detail || detail.shell.placement !== "hidden" || shellFailed(turn.shell)
              ? [new TimelineRow.Shell({ userMessageID: turn.id, messageID: turn.shell.id })]
              : []),
            ...turn.entries.flatMap((entry) =>
              entry.type === "notice" && visibleNotice(entry.message)
                ? [new TimelineRow.Notice({ userMessageID: turn.id, messageID: entry.message.id })]
                : [],
            ),
          ]

        return constructMessageRows(
          turn.user ?? turn.peer,
          turn.id,
          turn.entries,
          index,
          showReasoning,
          status,
          turn.id === activeMessageID,
          shellToolDefaultOpen,
          editToolDefaultOpen,
          visible,
          detail,
          commentary,
        )
      }),
    ]

    // Like the TUI, a queued compaction waits after the active turn and ahead of every undelivered input:
    // steers and peer turns, which own turns, and synthetic notices, which ride at the end of the active one.
    const pendingAt = rows.findIndex(
      (row) =>
        pendingInputIDs?.has(row.userMessageID) ||
        ((Predicate.isTagged(row, "Notice") || Predicate.isTagged(row, "PeerMessage")) &&
          pendingInputIDs?.has(row.messageID)),
    )

    const compactionRows: TimelineRow.TimelineRow[] = liveCompaction
      ? [
          new TimelineRow.CompactionQueued({
            userMessageID: activeMessageID ?? liveCompaction.inboxID ?? "compaction",
            phase: liveCompaction.phase as "suggested" | "queued" | "running",
            ...(liveCompaction.inboxID !== undefined ? { inboxID: liveCompaction.inboxID } : {}),
            ...(liveCompaction.trigger !== undefined ? { trigger: liveCompaction.trigger } : {}),
            ...(liveCompaction.estimateTokens !== undefined ? { estimateTokens: liveCompaction.estimateTokens } : {}),
            ...(liveCompaction.triggerTokens !== undefined ? { triggerTokens: liveCompaction.triggerTokens } : {}),
            ...(liveCompaction.ceilingTokens !== undefined ? { ceilingTokens: liveCompaction.ceilingTokens } : {}),
          }),
        ]
      : []

    rows.splice(
      pendingAt < 0 ? rows.length : pendingAt,
      0,
      // Live status ends the work the model has seen, so it stays above everything still waiting for delivery.
      ...(status.type !== "idle" &&
      activeMessageID &&
      liveCompaction?.phase !== "running" &&
      (pendingAt >= 0 || compactionRows.length > 0)
        ? [new TimelineRow.Activity({ userMessageID: activeMessageID })]
        : []),
      ...compactionRows,
    )

    return {
      activeMessageID,
      rows: detail
        ? groupMessages(
            rows,
            detail,
            new Set(
              source.flatMap((message) =>
                message.type === "compaction" ||
                message.type === "model-switched" ||
                message.type === "location-switched" ||
                (message.type === "synthetic" && timelineNoticePlacement(message, detail) === "separate")
                  ? [message.id]
                  : [],
              ),
            ),
          )
        : rows,
    }
  }

  export function constructMessageRows(
    userMessage: SessionMessageUser | Peer | undefined,
    turnID: string,
    entries: Entry[],
    index: number,
    showReasoning: boolean,
    status: SessionStatus,
    isActive: boolean,
    shellToolDefaultOpen = false,
    editToolDefaultOpen = false,
    isRenderable = renderable,
    detail?: TimelineDetail,
    commentary: ReadonlySet<Content> = new Set(),
  ) {
    const rows: TimelineRow.TimelineRow[] = []
    const assistantMessages = entries.flatMap((entry) => (entry.type === "assistant" ? [entry.message] : []))
    const lastAssistant = assistantMessages.at(-1)
    const lastStep = entries.findLast((entry) => entry.type === "assistant" || entry.type === "idle")
    const previousUserMessage = index > 0
    const compaction = entries.some((entry) => entry.type === "notice" && entry.message.type === "compaction")
    const lastContent = lastAssistant?.content.at(-1)

    const working =
      isActive &&
      status.type === "busy" &&
      lastStep?.type === "assistant" &&
      lastAssistant?.time.completed === undefined &&
      !lastAssistant?.error &&
      !lastAssistant?.retry

    const thinking =
      working &&
      (detail ? detail.thinking.placement === "separate" : showReasoning) &&
      lastContent?.type === "reasoning" &&
      lastContent.time?.completed === undefined

    if (previousUserMessage) rows.push(new TimelineRow.TurnGap({ userMessageID: turnID }))

    if (userMessage?.type === "user") rows.push(new TimelineRow.UserMessage({ userMessageID: turnID }))
    if (userMessage?.type === "synthetic")
      rows.push(
        new TimelineRow.PeerMessage({
          userMessageID: turnID,
          messageID: userMessage.id,
          ...(userMessage.metadata?.kind === "answer" ? { answer: true } : {}),
          ...(peerReplyTo(userMessage) ? { replyTo: peerReplyTo(userMessage)! } : {}),
          ...(userMessage.metadata?.cancelled === true ? { cancelled: true } : {}),
        }),
      )

    let assistantGroupIndex = 0
    let previousAssistantTool = false

    // An assistant message can produce several rows because its content parts are
    // rendered separately. Notices end a segment so none of those rows cross it.
    const appendAssistantSegment = (messages: SessionMessageAssistant[]) => {
      const refs = messages.flatMap((message, messageIndex) =>
        contentEntries(message)
          .filter(
            (entry) =>
              isRenderable(entry.content, showReasoning, detail) && !(thinking && entry.content === lastContent),
          )
          .map((entry) => ({ messageID: message.id, messageIndex, partID: entry.id, content: entry.content })),
      )

      const interruptedAt = messages.findIndex((message) => isInterrupted(message.error))
      const before = interruptedAt < 0 ? refs : refs.filter((ref) => ref.messageIndex <= interruptedAt)
      const after = interruptedAt < 0 ? [] : refs.filter((ref) => ref.messageIndex > interruptedAt)

      const appendGroups = (items: typeof refs) => {
        let offset = 0
        groupContent(items, shellToolDefaultOpen, editToolDefaultOpen, commentary, detail).forEach((group) => {
          const tool = group.type !== "part" || items[offset]?.content.type !== "text"
          offset += group.type === "part" ? 1 : group.refs.length
          rows.push(
            new TimelineRow.AssistantPart({
              userMessageID: turnID,
              group,
              previousAssistantPart: assistantGroupIndex > 0,
              spacing: assistantGroupIndex > 0 ? (previousAssistantTool && tool ? "tool" : "content") : undefined,
            }),
          )
          assistantGroupIndex += 1
          previousAssistantTool = tool
        })
      }

      appendGroups(before)

      if (interruptedAt >= 0) {
        if (!compaction && detail?.notices.placement !== "hidden")
          rows.push(new TimelineRow.TurnDivider({ userMessageID: turnID }))
        appendGroups(after)
      }

      if (messages.at(-1) !== lastAssistant) return

      // The live reasoning row closes its own step, so notices that arrive meanwhile follow it.
      if (thinking && lastAssistant)
        rows.push(
          new TimelineRow.Thinking({
            userMessageID: turnID,
            ref: { messageID: lastAssistant.id, partID: contentEntries(lastAssistant).at(-1)!.id },
          }),
        )

      if (lastStep?.type !== "assistant") return

      if (isActive && (lastAssistant?.retry || status.type === "retry"))
        rows.push(new TimelineRow.Retry({ userMessageID: turnID }))
      else if (lastAssistant?.error && !isInterrupted(lastAssistant.error))
        rows.push(
          new TimelineRow.Error({
            userMessageID: turnID,
            text: unwrapErrorMessage(lastAssistant.error.message),
            ...freeLimit(lastAssistant),
            ...budgetLimit(lastAssistant),
          }),
        )
    }

    let assistantSegment: SessionMessageAssistant[] = []
    entries.forEach((entry) => {
      switch (entry.type) {
        case "assistant":
          assistantSegment.push(entry.message)

          return
        case "subagent":
          appendAssistantSegment(assistantSegment)
          assistantSegment = []
          rows.push(
            new TimelineRow.SubagentSession({
              userMessageID: turnID,
              sessionID: entry.session.id,
              previousAssistantPart: assistantGroupIndex > 0,
              spacing: assistantGroupIndex > 0 ? (previousAssistantTool ? "tool" : "content") : undefined,
            }),
          )
          assistantGroupIndex += 1
          previousAssistantTool = true

          return
        case "idle":
          appendAssistantSegment(assistantSegment)
          assistantSegment = []

          if (entry === lastStep)
            rows.push(
              new TimelineRow.Error({
                userMessageID: turnID,
                text: unwrapErrorMessage(entry.message.error.message),
                ...freeLimit(entry.message),
                ...budgetLimit(entry.message),
              }),
            )

          return
        case "diff":
          appendAssistantSegment(assistantSegment)
          assistantSegment = []
          rows.push(
            new TimelineRow.TurnDiff({
              userMessageID: turnID,
              messageID: entry.message.id,
              from: entry.from,
              files: entry.files,
            }),
          )

          return
        case "notice":
          if (isNoopModelSwitch(entry.message)) return
          if (detail && timelineNoticePlacement(entry.message, detail) === "hidden") return
          appendAssistantSegment(assistantSegment)
          assistantSegment = []
          rows.push(new TimelineRow.Notice({ userMessageID: turnID, messageID: entry.message.id }))
      }
    })
    appendAssistantSegment(assistantSegment)

    return rows
  }

  export function resolveContent(message: SessionMessageInfo | undefined, partID: string): Content | undefined {
    if (message?.type !== "assistant") return undefined
    const ordinals = { text: 0, reasoning: 0 }

    for (const content of message.content) {
      const id = content.type === "tool" ? content.id : `${message.id}:${content.type}:${ordinals[content.type]++}`

      if (id === partID) return content
    }
  }

  export function contentEntries(message: SessionMessageAssistant) {
    const ordinals = { text: 0, reasoning: 0 }

    return message.content.map((content) => ({
      id: content.type === "tool" ? content.id : `${message.id}:${content.type}:${ordinals[content.type]++}`,
      content,
    }))
  }
}

const MAX_RETRY_AFTER_MS = 7 * 86_400_000

function freeLimit(
  message: Pick<SessionMessageAssistant, "error"> & { time: { created: number; completed?: number } },
) {
  if (message.error?.type !== "provider.free-limit") return {}
  const delay = message.error.retryAfterMs
  const base = message.time.completed ?? message.time.created

  if (
    delay === undefined ||
    !Number.isFinite(delay) ||
    delay < 0 ||
    delay > MAX_RETRY_AFTER_MS ||
    !Number.isFinite(base) ||
    Number.isNaN(new Date(base + delay).getTime())
  )
    return { kind: "free-limit" as const }

  return {
    kind: "free-limit" as const,
    resetAt: base + delay,
  }
}

// OpenCode Console says when the budget resets in its refusal's metadata, which every protocol's envelope names `resetsAt`.
function budgetLimit(message: Pick<SessionMessageAssistant, "error">) {
  const type = message.error?.type
  if (type !== "provider.budget-limit" && type !== "provider.model-budget-limit") return {}
  const at = Date.parse(/"resetsAt"\s*:\s*"([^"]+)"/.exec(message.error?.response?.body ?? "")?.[1] ?? "")
  return {
    kind: type === "provider.budget-limit" ? ("budget-limit" as const) : ("model-budget-limit" as const),
    ...(Number.isNaN(at) ? {} : { resetAt: at }),
  }
}

function isInterrupted(error: SessionMessageAssistant["error"]) {
  return error?.type.toLowerCase().includes("abort") || error?.type.toLowerCase().includes("interrupt")
}

function isFailedIdle(message: SessionMessageInfo): message is FailedIdle {
  return message.type === "idle" && message.outcome === "failed" && !!message.error
}

function shellFailed(message: SessionMessageShell) {
  return (
    message.status === "timeout" || (message.status === "exited" && message.exit !== undefined && message.exit !== 0)
  )
}

// Text that a tool call follows in the same turn is commentary; text after the last tool call is the answer.
// OpenAI Responses models label each message with a phase, which wins over position. A settled turn
// without an answer keeps its last text, so an interrupted turn still ends with something to read.
function turnCommentary(entries: Entry[], settled: boolean, visible: (content: Content) => boolean) {
  const contents = entries.flatMap((entry) => (entry.type === "assistant" ? entry.message.content : []))
  const lastTool = contents.findLastIndex((content) => content.type === "tool")

  const commentary = contents.filter(
    (content, index) =>
      content.type === "text" &&
      (content.native?.phase === "commentary" || (content.native?.phase !== "final_answer" && index < lastTool)),
  )

  const texts = contents.filter((content) => content.type === "text" && visible(content))

  if (!settled || texts.some((content) => !commentary.includes(content))) return commentary

  return commentary.filter((content) => content !== texts.at(-1))
}

function groupMessages(rows: TimelineRow.TimelineRow[], detail: TimelineDetail, separate: ReadonlySet<string>) {
  return rows.reduce<TimelineRow.TimelineRow[]>((result, row) => {
    const previous = result.at(-1)
    // Live status renders nothing while other feedback shows, so a group below it spaces from the content above it.
    const above = Predicate.isTagged(previous, "Activity") ? result.at(-2) : previous

    const current =
      ((Predicate.isTagged(row, "Notice") && detail.notices.placement === "grouped") ||
        (Predicate.isTagged(row, "Shell") && detail.shell.placement === "grouped")) &&
      !separate.has(row.messageID)
        ? new TimelineRow.AssistantPart({
            userMessageID: row.userMessageID,
            previousAssistantPart: Predicate.isTagged(above, "AssistantPart"),
            spacing:
              Predicate.isTagged(above, "AssistantPart") || Predicate.isTagged(above, "Error") ? "tool" : undefined,
            group: {
              type: "context",
              key: `message:${row.messageID}`,
              refs: [{ messageID: row.messageID, partID: row.messageID }],
            },
          })
        : row

    if (
      Predicate.isTagged(previous, "AssistantPart") &&
      previous.group.type === "context" &&
      Predicate.isTagged(current, "AssistantPart") &&
      current.group.type === "context" &&
      previous.userMessageID === current.userMessageID
    ) {
      result[result.length - 1] = new TimelineRow.AssistantPart({
        ...previous,
        group: { ...previous.group, refs: [...previous.group.refs, ...current.group.refs] },
      })

      return result
    }

    result.push(current)

    return result
  }, [])
}

export function reuseTimelineRows(previous: TimelineRow.TimelineRow[] | undefined, rows: TimelineRow.TimelineRow[]) {
  if (!previous?.length) return rows
  const byKey = new Map(previous.map((row) => [TimelineRow.key(row), row] as const))
  const groupByPart = new Map<string, PriorGroup>()
  previous.forEach((row, index) => {
    if (!Predicate.isTagged(row, "AssistantPart") || row.group.type === "part") return
    row.group.refs.forEach((ref) => groupByPart.set(groupPartKey(ref), { index, row }))
  })
  const reserved = new Map<string, number>()
  rows.forEach((row, index) => {
    if (!Predicate.isTagged(row, "AssistantPart") || row.group.type === "part") return
    const key = TimelineRow.key(row)

    if (byKey.has(key) && !reserved.has(key)) reserved.set(key, index)
  })
  const claimed = new Set<string>()

  const next = rows.map((input, index) => {
    const row = stabilizeGroupKey(groupByPart, reserved, input, index, claimed)
    const existing = byKey.get(TimelineRow.key(row))

    if (!existing) return row

    return TimelineRow.equals(existing, row) ? existing : row
  })

  if (previous.length === next.length && previous.every((row, index) => row === next[index])) return previous

  return next
}

/** `""`, `"default"` (any case) and an absent variant are the same selection: the Default variant. */
function effectiveVariant(variant: string | undefined) {
  const value = variant?.trim().toLowerCase()

  return value && value !== "default" ? value : undefined
}

/**
 * A `model-switched` notice that leaves the effective model and variant unchanged. Older servers wrote one for
 * every prompt that re-sent the Default variant, which rendered as an endless "Switched variant to Default".
 */
function isNoopModelSwitch(message: SessionMessageInfo) {
  return (
    message.type === "model-switched" &&
    !!message.previous &&
    message.previous.providerID === message.model.providerID &&
    message.previous.id === message.model.id &&
    effectiveVariant(message.previous.variant) === effectiveVariant(message.model.variant)
  )
}

function indexUserContext(messages: SessionMessageInfo[]) {
  const result = new Map<string, { agent: string; model: ModelRef }>()
  let agent = ""
  let model: ModelRef = { id: "", providerID: "" }
  let userID: string | undefined

  messages.forEach((message) => {
    if (message.type === "agent-switched") agent = message.agent

    if (message.type === "model-switched") model = message.model

    if (message.type === "user") {
      if (message.metadata?.cancelled === true) return
      userID = message.id
      const localModel = Option.getOrUndefined(decodeLocalModel(message.metadata))?.model
      const localModelID = localModel?.id ?? localModel?.modelID

      result.set(message.id, {
        agent: Option.match(decodeLocalAgent(message.metadata), {
          onNone: () => agent,
          onSome: (local) => local.agent,
        }),
        model:
          localModel && localModelID
            ? { id: localModelID, providerID: localModel.providerID, variant: localModel.variant }
            : model,
      })
    }

    if (message.type === "synthetic" && isPeerNotice(message)) {
      if (message.metadata?.cancelled === true) return
      userID = message.id
      const peerAgent = Predicate.isString(message.metadata?.agent) && message.metadata.agent ? message.metadata.agent : ""

      result.set(message.id, { agent: peerAgent || agent, model })
    }

    if (message.type === "shell") userID = undefined

    if (message.type !== "assistant") return
    agent = message.agent
    model = message.model

    if (userID) result.set(userID, { agent, model })
  })

  return result
}

function indexAssistantMessages(messages: SessionMessageInfo[]) {
  const result = new Map<string, SessionMessageAssistant[]>()
  let userID: string | undefined

  messages.forEach((message) => {
    if (
      (message.type === "user" || (message.type === "synthetic" && isPeerNotice(message))) &&
      message.metadata?.cancelled !== true
    )
      userID = message.id

    if (message.type === "shell") userID = undefined

    if (message.type !== "assistant") return

    if (!userID) userID = message.id
    const existing = result.get(userID)

    if (existing) {
      existing.push(message)

      return
    }

    result.set(userID, [message])
  })

  return result
}

function stabilizeGroupKey(
  groupByPart: Map<string, PriorGroup>,
  reserved: Map<string, number>,
  row: TimelineRow.TimelineRow,
  rowIndex: number,
  claimed: Set<string>,
) {
  if (!Predicate.isTagged(row, "AssistantPart") || row.group.type === "part") return row

  const existing = row.group.refs.reduce<PriorGroup | undefined>((result, ref) => {
    const candidate = groupByPart.get(groupPartKey(ref))

    if (!candidate) return result
    const key = TimelineRow.key(candidate.row)

    if (claimed.has(key)) return result
    const owner = reserved.get(key)

    if (owner !== undefined && owner !== rowIndex) return result

    return !result || candidate.index < result.index ? candidate : result
  }, undefined)

  if (!existing) return row
  const key = TimelineRow.key(existing.row)
  claimed.add(key)

  if (row.group.key === existing.row.group.key) return row

  return new TimelineRow.AssistantPart({
    userMessageID: row.userMessageID,
    previousAssistantPart: row.previousAssistantPart,
    spacing: row.spacing,
    group: { ...row.group, key: existing.row.group.key },
  })
}

// Part refs are globally unique; keying by the turn would break reuse when a
// page-boundary turn regroups under its real user message after a history prepend.
function groupPartKey(ref: PartRef) {
  return `${ref.messageID}:${ref.partID}`
}

function renderable(content: Content, showReasoning: boolean, detail?: TimelineDetail) {
  if (content.type === "text") return !!content.text.trim()

  if (content.type === "reasoning")
    return (detail ? detail.thinking.placement !== "hidden" : showReasoning) && !!content.text.trim()

  if (detail && currentToolFailed(content)) return true

  const kind = classifyCanonicalTool(content.name)

  if (kind === "todowrite") return false

  if (kind === "question") return content.state.status !== "streaming" && content.state.status !== "running"

  if (detail && detail[timelineCategory(content)!].placement === "hidden") return false

  return true
}

function groupContent(
  items: { messageID: string; partID: string; content: Content }[],
  shellToolDefaultOpen: boolean,
  editToolDefaultOpen: boolean,
  commentary: ReadonlySet<Content>,
  detail?: TimelineDetail,
): PartGroup[] {
  const groups: PartGroup[] = []
  let adjacent: { type: "context" | "file" | "read"; refs: PartRef[]; tools: boolean } | undefined

  const flush = () => {
    const current = adjacent
    const first = current?.refs[0]

    if (!first) return

    if (!current.tools && !detail) {
      groups.push(
        ...current.refs.map((ref) => ({ type: "part" as const, key: `part:${ref.messageID}:${ref.partID}`, ref })),
      )
      adjacent = undefined

      return
    }

    groups.push({
      type: current.type,
      key:
        current.type !== "context"
          ? `part:${first.messageID}:${first.partID}`
          : `context:${first.messageID}:${first.partID}`,
      refs: current.refs,
    })
    adjacent = undefined
  }

  items.forEach((item) => {
    const type = contentGroupType(
      item.content,
      shellToolDefaultOpen,
      editToolDefaultOpen,
      adjacent?.type === "context" && adjacent.tools,
      commentary,
      detail,
    )

    if (type) {
      if (adjacent?.type !== type) flush()
      adjacent ??= { type, refs: [], tools: false }
      adjacent.tools ||= item.content.type === "tool"
      adjacent.refs.push({ messageID: item.messageID, partID: item.partID })

      return
    }

    flush()
    groups.push({
      type: "part",
      key: `part:${item.messageID}:${item.partID}`,
      ref: { messageID: item.messageID, partID: item.partID },
    })
  })
  flush()

  return groups
}

function contentGroupType(
  content: Content,
  shellExpanded: boolean,
  editExpanded: boolean,
  hasContextGroup: boolean,
  commentary: ReadonlySet<Content>,
  detail?: TimelineDetail,
) {
  if (content.type === "tool") return toolGroupType(content, shellExpanded, editExpanded, hasContextGroup, detail)

  if (content.type === "text") return commentary.has(content) ? "context" : undefined

  return detail && detail.thinking.placement !== "grouped" ? undefined : "context"
}

function toolGroupType(
  content: Extract<Content, { type: "tool" }>,
  shellExpanded: boolean,
  editExpanded: boolean,
  hasContextGroup: boolean,
  detail?: TimelineDetail,
) {
  const kind = classifyCanonicalTool(content.name)

  if (detail) {
    if (kind === "question" && !currentToolFailed(content)) return undefined
    const category = timelineCategory(content)!

    if (detail[category].placement === "grouped") return "context"

    if (currentToolGroupedRead(content)) return "read"

    if (currentToolFailed(content)) return undefined

    if (isFileChangeCanonicalTool(content.name)) return "file"

    return undefined
  }

  if (kind === "question" || currentToolHasLoadedFiles(content)) return undefined

  if (content.state.status === "error") {
    if (isExecCanonicalTool(content.name) && shellExpanded) return undefined

    if (isFileChangeCanonicalTool(content.name) && editExpanded) return undefined

    return "context"
  }

  if (
    !hasContextGroup &&
    (content.state.status !== "completed" ||
      ("metadata" in content.state && content.state.metadata?.status === "running")) &&
    (isExecCanonicalTool(content.name) || kind === "subagent")
  )
    return undefined

  if (currentContentDefaultOpen(content, shellExpanded, editExpanded) !== true) return "context"

  if (isFileChangeCanonicalTool(content.name)) return "file"

  return undefined
}

export function reasoningHeading(text: string): string | undefined {
  const markdown = text.replace(/\r\n?/g, "\n")
  const html = lastHeading(markdown, /<h[1-6][^>]*>([\s\S]*?)<\/h[1-6]>/gi, (value) => value.replace(/<[^>]+>/g, " "))
  const atx = lastHeading(markdown, /^\s{0,3}#{1,6}[ \t]+(.+?)(?:[ \t]+#+[ \t]*)?$/gm)
  const setext = lastHeading(markdown, /^([^\n]+)\n(?:=+|-+)\s*$/gm)
  const strong = lastHeading(markdown, /^\s*(?:\*\*((?:(?!\*\*).)+)\*\*|__((?:(?!__).)+)__)\s*$/gm)

  const latest = [html, atx, strong].reduce<HeadingMatch | undefined>(
    (best, current) => (!best || (current && current.index >= best.index) ? current : best),
    undefined,
  )

  return (latest ?? setext)?.value
}

type HeadingMatch = { index: number; value: string }

function lastHeading(
  markdown: string,
  pattern: RegExp,
  transform?: (value: string) => string,
): HeadingMatch | undefined {
  return Array.from(markdown.matchAll(pattern)).reduce<HeadingMatch | undefined>((best, match) => {
    const raw = match[1] ?? match[2] ?? ""
    const value = cleanHeading(transform ? transform(raw) : raw)

    return value ? { index: match.index, value } : best
  }, undefined)
}

function cleanHeading(value: string) {
  return value
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/[*_~]+/g, "")
    .trim()
}

export function unwrapErrorMessage(message: string) {
  const text = message.replace(/^Error:\s*/, "").trim()
  const parse = (value: string) => Option.getOrUndefined(decodeJson(value))

  // A JSON string that itself holds JSON is unwrapped once.
  const read = (value: string) => {
    const first = parse(value)

    return Option.match(decodeString(first), { onNone: () => first, onSome: (inner) => parse(inner.trim()) })
  }

  const whole = read(text)
  const start = text.indexOf("{")
  const end = text.lastIndexOf("}")
  const json = whole === undefined && start !== -1 && end > start ? read(text.slice(start, end + 1)) : whole
  const envelope = Option.getOrUndefined(decodeErrorEnvelope(json))

  if (!envelope) return message
  const error = Option.getOrUndefined(decodeErrorDetails(envelope.error))

  if (error?.type && error.message) return `${error.type}: ${error.message}`

  if (error?.message) return error.message

  if (error?.type) return error.type

  if (error?.code) return error.code

  if (envelope.message) return envelope.message

  return Option.getOrUndefined(decodeString(envelope.error)) || message
}

/** `metadata.replyTo`: the peer message a Q&A answer replies to. */
function peerReplyTo(message: SessionMessageInfo): string | undefined {
  if (message.type !== "synthetic") return undefined
  const value = message.metadata?.replyTo

  return typeof value === "string" && value ? value : undefined
}

function isNotice(message: SessionMessageInfo): message is Notice {
  if (message.type === "user" || message.type === "assistant" || message.type === "shell" || message.type === "idle")
    return false

  if (message.type !== "synthetic") return true

  if (isPeerNotice(message)) return false

  return !!message.description?.trim() || isStructuredSyntheticNotice(message) || timelineNoticeRequired(message)
}
