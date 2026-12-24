import { describe, expect, test } from "bun:test"
import type {
  ModelRef,
  SessionMessageAssistant,
  SessionMessageAssistantTool,
  SessionMessageInfo,
} from "@escape/client/promise"
import { createRoot } from "solid-js"
import { createStore } from "solid-js/store"
import {
  createReactiveTimelineProjection,
  createTimelineProjection,
  reasoningHeading,
  reuseTimelineRows,
  Timeline,
  TimelineRow,
  type PartGroup,
} from "./projection"
import { isLegacyStructuredUserMessage, parseStructuredEventPayload, timelinePresets } from "./detail"
import { compactionFrom } from "./compaction-state"

const context = (key: string, partIDs: string[], identity: { userMessageID?: string; messageID?: string } = {}) =>
  new TimelineRow.AssistantPart({
    userMessageID: identity.userMessageID ?? "user-1",
    group: {
      key,
      type: "context",
      refs: partIDs.map((partID) => ({ messageID: identity.messageID ?? "assistant-1", partID })),
    } satisfies PartGroup,
    previousAssistantPart: false,
  })

const patch = (key: string, partIDs: string[], userMessageID = "user-1") =>
  new TimelineRow.AssistantPart({
    userMessageID,
    group: {
      key,
      type: "file",
      refs: partIDs.map((partID) => ({ messageID: "assistant-1", partID })),
    } satisfies PartGroup,
    previousAssistantPart: false,
  })

const part = (key: string, partID: string) =>
  new TimelineRow.AssistantPart({
    userMessageID: "user-1",
    group: {
      key,
      type: "part",
      ref: { messageID: "assistant-1", partID },
    } satisfies PartGroup,
    previousAssistantPart: false,
  })

const user = (userMessageID = "user-1") => new TimelineRow.UserMessage({ userMessageID })

const keys = (rows: TimelineRow.TimelineRow[]) => rows.map(TimelineRow.key)

describe("Timeline.resolveContent", () => {
  const assistant = (content: SessionMessageAssistant["content"]): SessionMessageAssistant => ({
    id: "assistant",
    type: "assistant",
    agent: "build",
    model: { id: "model", providerID: "provider" },
    content,
    time: { created: 0 },
  })

  const tool = (id: string): SessionMessageAssistantTool => ({
    id,
    type: "tool",
    name: "read",
    state: { status: "running", input: {}, metadata: {} },
    time: { created: 0 },
  })

  test("resolves interleaved ordinals and current store references", () => {
    const [store, setStore] = createStore({
      message: assistant([
        { type: "text", text: "" },
        { type: "reasoning", text: "", time: { created: 0 } },
        tool("read"),
        { type: "text", text: "answer" },
        { type: "reasoning", text: "thought", time: { created: 0 } },
      ]),
    })

    expect(Timeline.resolveContent(store.message, "assistant:text:0")).toBe(store.message.content[0])
    expect(Timeline.resolveContent(store.message, "assistant:reasoning:0")).toBe(store.message.content[1])
    expect(Timeline.resolveContent(store.message, "read")).toBe(store.message.content[2])
    expect(Timeline.resolveContent(store.message, "assistant:text:1")).toBe(store.message.content[3])
    expect(Timeline.resolveContent(store.message, "assistant:reasoning:1")).toBe(store.message.content[4])
    const original = store.message.content[3]
    setStore("message", "content", 3, { type: "text", text: "updated" })
    expect(Timeline.resolveContent(store.message, "assistant:text:1")).toBe(original)
    expect(Timeline.resolveContent(store.message, "assistant:text:1")).toMatchObject({ text: "updated" })

    setStore("message", "content", () => [{ type: "text" as const, text: "replacement" }, tool("replacement-tool")])
    expect(Timeline.resolveContent(store.message, "assistant:text:0")).toBe(store.message.content[0])
    expect(Timeline.resolveContent(store.message, "replacement-tool")).toBe(store.message.content[1])
    expect(Timeline.resolveContent(store.message, "read")).toBeUndefined()
    expect(Timeline.resolveContent(store.message, "assistant:text:1")).toBeUndefined()
  })

  test("stops reading as soon as the part is found", () => {
    const message = assistant([tool("first")])
    message.content.push({
      get type(): "text" {
        throw new Error("read past the matching part")
      },
      text: "later",
    })
    expect(Timeline.resolveContent(message, "first")).toBe(message.content[0])
  })
})

describe("reuseTimelineRows", () => {
  test.each([
    {
      name: "reuses an unchanged context group",
      previous: [context("context:a", ["a", "b"])],
      rows: [context("context:a", ["a", "b"])],
      expected: ["assistant-part:context:context:a"],
      reused: [[0, 0]],
    },
    {
      name: "preserves the group key when a member is appended",
      previous: [context("context:a", ["a"])],
      rows: [context("context:a", ["a", "b"])],
      expected: ["assistant-part:context:context:a"],
      reused: [],
    },
    {
      name: "preserves a patch group key when a member is appended",
      previous: [patch("patch:a", ["a"])],
      rows: [patch("patch:a", ["a", "b"])],
      expected: ["assistant-part:file:patch:a"],
      reused: [],
    },
    {
      name: "preserves the group key when the first member is removed",
      previous: [context("context:a", ["a", "b"])],
      rows: [context("context:b", ["b"])],
      expected: ["assistant-part:context:context:a"],
      reused: [],
    },
    {
      name: "lets only the natural owner retain an old key after a split",
      previous: [context("context:a", ["a", "b"])],
      rows: [context("context:a", ["a"]), context("context:b", ["b"])],
      expected: ["assistant-part:context:context:a", "assistant-part:context:context:b"],
      reused: [],
    },
    {
      name: "preserves the file group identity when its first member becomes standalone",
      previous: [patch("part:a", ["a", "b"])],
      rows: [part("part:a", "a"), patch("part:b", ["b"])],
      expected: ["assistant-part:part:part:a", "assistant-part:file:part:a"],
      reused: [],
    },
    {
      name: "preserves the file group identity before a later standalone member",
      previous: [patch("part:a", ["a", "b"])],
      rows: [patch("part:b", ["b"]), part("part:a", "a")],
      expected: ["assistant-part:file:part:a", "assistant-part:part:part:a"],
      reused: [],
    },
    {
      name: "chooses the earliest prior key when groups merge",
      previous: [context("context:a", ["a"]), context("context:b", ["b"])],
      rows: [context("context:b", ["b", "a"])],
      expected: ["assistant-part:context:context:a"],
      reused: [],
    },
    {
      name: "reserves an old key for its natural owner when two new groups compete",
      previous: [context("context:a", ["a", "b"])],
      rows: [context("context:b", ["b"]), context("context:a", ["a"])],
      expected: ["assistant-part:context:context:b", "assistant-part:context:context:a"],
      reused: [],
    },
    {
      // A history prepend can regroup a page-boundary turn under its real user
      // message; the same parts must keep their identity across that move.
      name: "reuses context identity when the same parts move to another user message",
      previous: [context("context:a", ["a", "b"], { userMessageID: "user-1" })],
      rows: [context("context:b", ["b"], { userMessageID: "user-2" })],
      expected: ["assistant-part:context:context:a"],
      reused: [],
    },
    {
      name: "does not reuse context identity across assistant messages",
      previous: [context("context:assistant-1:a", ["a"], { messageID: "assistant-1" })],
      rows: [context("context:assistant-2:a", ["a"], { messageID: "assistant-2" })],
      expected: ["assistant-part:context:context:assistant-2:a"],
      reused: [],
    },
    {
      name: "reuses an unaffected ordinary row",
      previous: [user()],
      rows: [user()],
      expected: ["user-message:user-1"],
      reused: [[0, 0]],
    },
    {
      name: "does not create accidental key collisions",
      previous: [context("context:a", ["a", "b", "c"])],
      rows: [context("context:b", ["b"]), context("context:a", ["a"]), context("context:c", ["c"])],
      expected: [
        "assistant-part:context:context:b",
        "assistant-part:context:context:a",
        "assistant-part:context:context:c",
      ],
      reused: [],
    },
  ])("$name", ({ previous, rows, expected, reused }) => {
    const result = reuseTimelineRows([...previous], [...rows])

    expect(keys(result)).toEqual([...expected])
    expect(new Set(keys(result)).size).toBe(result.length)
    reused.forEach(([resultIndex, previousIndex]) => expect(result[resultIndex]).toBe(previous[previousIndex]))
  })
})

describe("createTimelineProjection", () => {
  test("builds current message, parent, context, and row indexes", () => {
    const selectedModel = { id: "selected", providerID: "provider" } satisfies ModelRef
    const assistantModel = { id: "assistant", providerID: "provider", variant: "fast" } satisfies ModelRef

    const messages = [
      { id: "agent", type: "agent-switched", agent: "explore", time: { created: 1 } },
      { id: "model", type: "model-switched", model: selectedModel, time: { created: 2 } },
      { id: "user-1", type: "user", text: "first", time: { created: 3 } },
      {
        id: "assistant-1",
        type: "assistant",
        agent: "build",
        model: assistantModel,
        content: [{ type: "text", text: "answer" }],
        time: { created: 4, completed: 5 },
      },
      {
        id: "user-2",
        type: "user",
        text: "second",
        metadata: {
          agent: "review",
          model: { modelID: "override", providerID: "custom", variant: "precise" },
        },
        time: { created: 6 },
      },
    ] satisfies SessionMessageInfo[]

    const result = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "busy" },
      reasoningMode: "full",
    })

    expect(result.activeMessageID).toBe("user-2")
    expect(result.messageByID).toBe(result.sessionMessageByID)
    expect(result.sessionMessageByID.get("assistant-1")).toBe(messages[3])
    expect(result.assistantMessagesByParent.get("user-1")?.map((message) => message.id)).toEqual(["assistant-1"])
    expect(result.assistantMessagesByParent.has("user-2")).toBe(false)
    expect(result.userContextByID.get("user-1")).toEqual({ agent: "build", model: assistantModel })
    expect(result.userContextByID.get("user-2")).toEqual({
      agent: "review",
      model: { id: "override", providerID: "custom", variant: "precise" },
    })
    expect(result.messageRowIndex.get("user-1")).toBe(0)
    expect(result.messageLastRowIndex.get("user-1")).toBe(3)
    expect(result.lastAssistantGroupKey.get("user-1")).toBe("part:assistant-1:assistant-1:text:0")
    expect(result.rowByKey.get("user-message:user-1")).toBe(result.rows[2])
  })

  test("drops no-op default variant switches while keeping real switches to Default", () => {
    const baseModel = { id: "selected", providerID: "provider" } satisfies ModelRef
    const messages = [
      { id: "user-1", type: "user", text: "first", time: { created: 1 } },
      {
        id: "noop-default-1",
        type: "model-switched",
        previous: baseModel,
        model: { ...baseModel, variant: "default" },
        time: { created: 2 },
      },
      {
        id: "noop-default-2",
        type: "model-switched",
        previous: { ...baseModel, variant: "Default" },
        model: baseModel,
        time: { created: 3 },
      },
      {
        id: "real-to-default",
        type: "model-switched",
        previous: { ...baseModel, variant: "xhigh" },
        model: baseModel,
        time: { created: 4 },
      },
    ] satisfies SessionMessageInfo[]

    const result = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "idle" },
      reasoningMode: "full",
    })

    const noticeIDs = result.rows.flatMap((row) => (row._tag === "Notice" ? [row.messageID] : []))
    expect(noticeIDs).toEqual(["real-to-default"])
  })

  test("reuses a stable projected row array", () => {
    const messages = [
      { id: "user-1", type: "user", text: "first", time: { created: 1 } },
      {
        id: "assistant-1",
        type: "assistant",
        agent: "build",
        model: { id: "model", providerID: "provider" },
        content: [{ type: "text", text: "answer" }],
        time: { created: 2, completed: 3 },
      },
    ] satisfies SessionMessageInfo[]

    const first = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "idle" },
      reasoningMode: "full",
    })

    const second = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "idle" },
      reasoningMode: "full",
      previousRows: first.rows,
    })

    expect(second.rows).toBe(first.rows)
    expect(second.rows[0]).toBe(first.rows[0])
    expect(second.rows[1]).toBe(first.rows[1])
  })

  test("indexes a leading partial assistant turn under its projected turn ID", () => {
    const messages = [
      {
        id: "assistant-1",
        type: "assistant",
        agent: "build",
        model: { id: "model", providerID: "provider" },
        content: [{ type: "text", text: "partial answer" }],
        time: { created: 2, completed: 3 },
      },
      {
        id: "assistant-2",
        type: "assistant",
        agent: "build",
        model: { id: "model", providerID: "provider" },
        content: [{ type: "text", text: "final answer" }],
        time: { created: 4, completed: 5 },
      },
    ] satisfies SessionMessageInfo[]

    const result = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "idle" },
      reasoningMode: "full",
    })

    expect(result.assistantMessagesByParent.get("assistant-1")?.map((message) => message.id)).toEqual([
      "assistant-1",
      "assistant-2",
    ])
  })

  test("projects peer messages as Q&A turn openers without collapsing prior turn answers", () => {
    const messages = [
      { id: "user-1", type: "user", text: "initial task", time: { created: 1 } },
      {
        id: "assistant-1",
        type: "assistant",
        agent: "explore",
        model: { id: "model", providerID: "provider" },
        content: [{ type: "text", text: "initial answer" }],
        time: { created: 2, completed: 3 },
      },
      {
        id: "syn-peer-1",
        type: "synthetic",
        text: "peer follow-up question",
        metadata: { source: "peer", from: "user" },
        time: { created: 4 },
      },
      {
        id: "assistant-2",
        type: "assistant",
        agent: "explore",
        model: { id: "model", providerID: "provider" },
        content: [
          {
            type: "tool",
            id: "tool-1",
            name: "read",
            state: {
              status: "completed",
              input: { filePath: "a.ts" },
              content: [{ type: "text", text: "code" }],
              metadata: {},
            },
            time: { created: 5, completed: 6 },
          },
          { type: "text", text: "peer answer" },
        ],
        time: { created: 5, completed: 7 },
      },
      {
        id: "syn-peer-queued",
        type: "synthetic",
        text: "queued peer question",
        metadata: { source: "peer", from: "user" },
        time: { created: 8 },
      },
    ] satisfies SessionMessageInfo[]

    const result = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "busy" },
      reasoningMode: "compact",
      timelineDetail: timelinePresets[2].value,
      pendingInputIDs: new Set(["syn-peer-queued"]),
    })

    expect(result.activeMessageID).toBe("syn-peer-1")
    expect(result.assistantMessagesByParent.get("syn-peer-1")?.map((m) => m.id)).toEqual(["assistant-2"])
    expect(result.rows.map((row) => row._tag)).toEqual([
      "UserMessage",
      "AssistantPart",
      "TurnGap",
      "PeerMessage",
      "AssistantPart",
      "AssistantPart",
      "Activity",
      "TurnGap",
      "PeerMessage",
    ])
  })

  test("renders exactly one compaction row when a pending row and a running message both exist", () => {
    const messages = [
      { id: "user-1", type: "user", text: "first", time: { created: 1 } },
      {
        id: "assistant-1",
        type: "assistant",
        agent: "build",
        model: { id: "model", providerID: "provider" },
        content: [{ type: "text", text: "answer" }],
        time: { created: 2 },
      },
      { id: "msg_compaction", type: "compaction", status: "running", reason: "auto", summary: "", time: { created: 3 } },
    ] satisfies SessionMessageInfo[]

    const compaction = compactionFrom([
      { type: "queued", at: 3, inboxID: "inb_compaction", trigger: "guard", estimateTokens: 190_000, ceilingTokens: 200_000 },
      { type: "started", at: 4, inboxID: "inb_compaction", trigger: "guard", estimateTokens: 190_000, ceilingTokens: 200_000 },
    ])

    const result = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "busy" },
      reasoningMode: "compact",
      timelineDetail: timelinePresets[2].value,
      compaction,
    })

    const compactionRows = result.rows.filter((row) => row._tag === "CompactionQueued")
    expect(compactionRows).toHaveLength(1)
    expect(compactionRows[0]).toMatchObject({
      phase: "running",
      inboxID: "inb_compaction",
      trigger: "guard",
      estimateTokens: 190_000,
      ceilingTokens: 200_000,
    })
    // The running compaction message does not also render as a notice beside the row.
    expect(result.rows.filter((row) => row._tag === "Notice")).toHaveLength(0)
    // One row, keyed by phase, so a replayed event cannot mint a second identity.
    expect(TimelineRow.key(compactionRows[0]!)).toBe("compaction:running")
  })

  test("renders the suggested row with its trigger until queueing supersedes it", () => {
    const messages = [{ id: "user-1", type: "user", text: "first", time: { created: 1 } }] satisfies SessionMessageInfo[]
    const suggested = compactionFrom([
      {
        type: "suggested",
        at: 2,
        trigger: "observer",
        estimateTokens: 175_000,
        triggerTokens: 160_000,
        ceilingTokens: 200_000,
      },
    ])

    const result = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "busy" },
      reasoningMode: "compact",
      compaction: suggested,
    })

    expect(result.rows.filter((row) => row._tag === "CompactionQueued")).toHaveLength(1)
    expect(result.rows.find((row) => row._tag === "CompactionQueued")).toMatchObject({ phase: "suggested", trigger: "observer" })

    // A running record replaces the suggestion instead of adding a row beside it.
    const queued = compactionFrom([...[], { type: "queued", at: 3, inboxID: "inb_s", trigger: "observer" }], suggested)
    const queuedRows = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "busy" },
      reasoningMode: "compact",
      compaction: queued,
    }).rows.filter((row) => row._tag === "CompactionQueued")

    expect(queuedRows).toHaveLength(1)
    expect(queuedRows[0]).toMatchObject({ phase: "queued" })
  })

  test("a finished compaction leaves no live row behind", () => {
    const messages = [
      { id: "user-1", type: "user", text: "first", time: { created: 1 } },
      {
        id: "msg_compaction",
        type: "compaction",
        status: "completed",
        reason: "auto",
        summary: "summary",
        time: { created: 3 },
      },
    ] satisfies SessionMessageInfo[]

    const compaction = compactionFrom([
      { type: "started", at: 3, inboxID: "inb_done" },
      { type: "ended", at: 4, inboxID: "inb_done" },
    ])

    const result = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "idle" },
      reasoningMode: "compact",
      compaction,
    })

    expect(result.rows.filter((row) => row._tag === "CompactionQueued")).toHaveLength(0)
    // The durable completion notice is the only compaction row left.
    expect(result.rows.filter((row) => row._tag === "Notice")).toHaveLength(1)
  })

  test("pairs a peer answer to its question through replyTo", () => {
    const messages = [
      { id: "user-1", type: "user", text: "initial task", time: { created: 1 } },
      {
        id: "syn-question",
        type: "synthetic",
        text: "which file?",
        metadata: { source: "peer", from: "ses_parent", kind: "question" },
        time: { created: 2 },
      },
      {
        id: "syn-answer",
        type: "synthetic",
        text: "src/app.ts",
        metadata: { source: "peer", from: "ses_parent", kind: "answer", replyTo: "syn-question" },
        time: { created: 3 },
      },
    ] satisfies SessionMessageInfo[]

    const result = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "idle" },
      reasoningMode: "compact",
    })

    const peerRows = result.rows.filter((row) => row._tag === "PeerMessage")
    expect(peerRows).toHaveLength(2)
    expect(peerRows[0]).toMatchObject({ messageID: "syn-question" })
    expect(peerRows[0]).not.toMatchObject({ answer: true })
    expect(peerRows[1]).toMatchObject({ messageID: "syn-answer", answer: true, replyTo: "syn-question" })
    // The answer keeps its chronological place after the question it replies to.
    expect(result.rows.map((row) => [row._tag, row.userMessageID])).toEqual([
      ["UserMessage", "user-1"],
      ["TurnGap", "syn-question"],
      ["PeerMessage", "syn-question"],
      ["TurnGap", "syn-answer"],
      ["PeerMessage", "syn-answer"],
    ])
  })

  test("keeps a cancelled peer row visible with its chip flag and no queued state", () => {
    const messages = [
      { id: "user-1", type: "user", text: "task", time: { created: 1 } },
      {
        id: "syn-cancelled",
        type: "synthetic",
        text: "abandoned instruction",
        metadata: { source: "peer", from: "ses_parent", cancelled: true },
        time: { created: 2 },
      },
    ] satisfies SessionMessageInfo[]

    const result = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "idle" },
      reasoningMode: "compact",
    })

    expect(result.rows.find((value) => value._tag === "PeerMessage")).toMatchObject({
      messageID: "syn-cancelled",
      cancelled: true,
    })
    expect(result.activeMessageID).toBe("syn-cancelled")
  })

  test("surfaces coordinator-attached subagents chronologically as standalone timeline rows", () => {
    const messages = [
      { id: "user-1", type: "user", text: "audit crate", time: { created: 10 } },
      {
        id: "ast-1",
        type: "assistant",
        agent: "engineer",
        model: { id: "m", providerID: "p" },
        content: [
          {
            id: "call_org",
            type: "tool",
            name: "subagent",
            state: {
              status: "completed",
              input: { agent: "organizer", description: "Coordinate audit" },
              content: [{ type: "text", text: "ok" }],
              metadata: { sessionID: "ses_org", status: "running" },
            },
            time: { created: 12 },
          },
          { type: "text", text: "Delegated to Organizer." },
        ],
        time: { created: 12, completed: 15 },
      },
      { id: "idle-1", type: "idle", outcome: "succeeded", time: { created: 16 } },
      { id: "user-2", type: "user", text: "now fix issues", time: { created: 100 } },
      { id: "steer-pending", type: "user", text: "queued steer", time: { created: 150 } },
    ] satisfies SessionMessageInfo[]

    const result = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "idle" },
      reasoningMode: "compact",
      pendingInputIDs: new Set(["steer-pending"]),
      subagentSessions: [
        {
          id: "ses_w2",
          parentID: "ses_root",
          title: "W2 os/sync",
          agent: "general",
          metadata: { coordinatorID: "ses_org" },
          time: { created: 30, updated: 30 },
        },
        {
          id: "ses_w1",
          parentID: "ses_root",
          title: "W1 classical",
          agent: "general",
          metadata: { coordinatorID: "ses_org" },
          time: { created: 20, updated: 20 },
        },
        {
          id: "ses_w3_after_turn2",
          parentID: "ses_root",
          title: "W3 fix",
          agent: "general",
          metadata: { coordinatorID: "ses_org" },
          time: { created: 160, updated: 160 },
        },
      ],
    })

    expect(result.rows.map((row) => [row._tag, row.userMessageID, "sessionID" in row ? row.sessionID : undefined])).toEqual([
      ["UserMessage", "user-1", undefined],
      ["AssistantPart", "user-1", undefined],
      ["AssistantPart", "user-1", undefined],
      ["SubagentSession", "user-1", "ses_w1"],
      ["SubagentSession", "user-1", "ses_w2"],
      ["TurnGap", "user-2", undefined],
      ["UserMessage", "user-2", undefined],
      ["SubagentSession", "user-2", "ses_w3_after_turn2"],
      ["TurnGap", "steer-pending", undefined],
      ["UserMessage", "steer-pending", undefined],
    ])
  })

  test("hides completed coordinator-attached subagents under text-only preset while keeping failed ones", () => {
    const messages = [
      { id: "user-1", type: "user", text: "audit", time: { created: 10 } },
    ] satisfies SessionMessageInfo[]
    const textOnly = timelinePresets.find((preset) => preset.id === "text-only")!.value

    const result = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "idle" },
      reasoningMode: "hidden",
      timelineDetail: textOnly,
      subagentSessions: [
        {
          id: "ses_ok",
          parentID: "ses_root",
          title: "W1 ok",
          agent: "general",
          outcome: "succeeded",
          metadata: { coordinatorID: "ses_org" },
          time: { created: 20, updated: 25, idle: 25 },
        },
        {
          id: "ses_fail",
          parentID: "ses_root",
          title: "W2 fail",
          agent: "general",
          outcome: "failed",
          metadata: { coordinatorID: "ses_org" },
          time: { created: 30, updated: 35, idle: 35 },
        },
      ],
    })

    expect(result.rows.map((row) => [row._tag, "sessionID" in row ? row.sessionID : undefined])).toEqual([
      ["UserMessage", undefined],
      ["SubagentSession", "ses_fail"],
    ])
  })

  test("falls back to live text check when a content part misses textVisible map", () => {
    let reads = 0
    const user: SessionMessageInfo = { id: "user-1", type: "user", text: "hi", time: { created: 10 } }
    const assistantFirst: SessionMessageAssistant = {
      id: "assistant-1",
      type: "assistant",
      agent: "engineer",
      model: { id: "m", providerID: "p" },
      content: [{ type: "text", text: "first" }],
      time: { created: 20, completed: 30 },
    }
    const assistantSecond: SessionMessageAssistant = {
      ...assistantFirst,
      content: [{ type: "text", text: "second" }],
    }

    // Simulates a skewed read (e.g. transition/unstable part identity) where textParts()
    // and constructSessionMessageRows() see different content object references.
    createRoot((dispose) => {
      try {
        const result = createReactiveTimelineProjection({
          sessionMessages: () => {
            reads += 1
            return reads % 2 === 0 ? [user, assistantSecond] : [user, assistantFirst]
          },
          status: () => ({ type: "idle" }),
          reasoningMode: () => "compact",
          timelineDetail: () => timelinePresets[0]!.value,
        })

        expect(result.rows().map((row) => row._tag)).toEqual(["UserMessage", "AssistantPart"])
      } finally {
        dispose()
      }
    })
  })
})

describe("reasoningHeading", () => {
  test("returns the most recent thinking summary heading as sections stream in", () => {
    const sections = [
      "**Designing Interactive Experience**\nI'm focusing on crafting a fun, tactile, and interactive visual toy.",
      "**Analyzing Reading Recommendations**\nI'm currently dissecting whether Luke Parker should read the *Throne of Glass* series.",
      "**Constructing Reader Tools**\nI'm now building out interactive tools.",
    ]

    expect(reasoningHeading(sections[0])).toBe("Designing Interactive Experience")
    expect(reasoningHeading(sections.slice(0, 2).join("\n\n"))).toBe("Analyzing Reading Recommendations")
    expect(reasoningHeading(sections.join("\n\n"))).toBe("Constructing Reader Tools")
  })

  test("keeps the previous heading while the next bold heading is still streaming", () => {
    const text = [
      "**Designing Interactive Experience**\nI'm focusing on crafting a fun, tactile, and interactive visual toy.",
      "**Analyzing Reading",
    ].join("\n\n")

    expect(reasoningHeading(text)).toBe("Designing Interactive Experience")
  })

  test("returns the latest heading across markdown heading styles and ignores inline bold spans", () => {
    expect(reasoningHeading("## First step\n\nDetails.\n\n## Second step\n\nMore details.")).toBe("Second step")
    expect(reasoningHeading("<h2>First step</h2>\n<p>Body</p>\n<h3>Second step</h3>")).toBe("Second step")
    expect(reasoningHeading("First step\n===\n\nSecond step\n---")).toBe("Second step")
    expect(
      reasoningHeading("**Designing Interactive Experience**\n\n**Note** that this line ends with **bold**"),
    ).toBe("Designing Interactive Experience")
  })
})

describe("cancelled peer messages and structured synthetic notices", () => {
  test("a cancelled peer message does not become the turn opener for later assistant replies", () => {
    const messages: SessionMessageInfo[] = [
      { id: "msg_u1", type: "user", text: "first", time: { created: 1 } },
      {
        id: "msg_cancelled_peer",
        type: "synthetic",
        text: "cancelled steer",
        metadata: { source: "peer", from: "user", cancelled: true },
        time: { created: 2 },
      },
      {
        id: "msg_a1",
        type: "assistant",
        agent: "engineer",
        model: { id: "m", providerID: "p" },
        content: [{ type: "text", text: "reply to first" }],
        time: { created: 3, completed: 4 },
      },
    ]
    const projection = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "idle" },
      reasoningMode: "hidden",
    })
    expect(projection.assistantMessagesByParent.get("msg_u1")?.map((m) => m.id)).toEqual(["msg_a1"])
    expect(projection.assistantMessagesByParent.has("msg_cancelled_peer")).toBe(false)
    expect(projection.rows.find((row) => row._tag === "AssistantPart")?.userMessageID).toBe("msg_u1")
  })

  test("structured synthetic notices without description still project as notices", () => {
    const messages: SessionMessageInfo[] = [
      { id: "msg_u1", type: "user", text: "run job", time: { created: 1 } },
      {
        id: "msg_job",
        type: "synthetic",
        text: '<job-completed id="job_1" status="succeeded" duration_ms="1200">\ncommand: bun test\n</job-completed>',
        metadata: { source: "job", jobID: "job_1" },
        time: { created: 2 },
      },
      {
        id: "msg_retry",
        type: "synthetic",
        text: "Retrying after 429",
        metadata: { source: "runtime:auto_retry" },
        time: { created: 3 },
      },
    ]
    const projection = createTimelineProjection({
      sessionMessages: messages,
      status: { type: "idle" },
      reasoningMode: "hidden",
    })
    expect(projection.rows.filter((row) => row._tag === "Notice").map((row) => row.messageID)).toEqual([
      "msg_job",
      "msg_retry",
    ])
  })

  test("parseStructuredEventPayload parses legacy job XML with output path/tail and flags legacy user rows", () => {
    const legacyXml =
      '<job-completed id="job_2494" lane="cargo:/repo" status="failed" duration_ms="12500" exit=101 reason="build failed" output_path="/tmp/job_2494.log">\ncommand: cargo test --workspace\n\nCompiling yimalloc-preload\nerror[E0425]: boom\n</job-completed>'
    expect(parseStructuredEventPayload(legacyXml)).toEqual({
      kind: "job_completed",
      category: "job",
      data: {
        id: "job_2494",
        lane: "cargo:/repo",
        status: "failed",
        durationMs: 12500,
        exit: "101",
        reason: "build failed",
        outputPath: "/tmp/job_2494.log",
        command: "cargo test --workspace",
        tail: "Compiling yimalloc-preload\nerror[E0425]: boom",
      },
    })
    expect(isLegacyStructuredUserMessage({ id: "u1", type: "user", text: legacyXml, time: { created: 1 } })).toBe(true)
    expect(isLegacyStructuredUserMessage({ id: "u2", type: "user", text: "Fix the bug", time: { created: 2 } })).toBe(
      false,
    )
    expect(parseStructuredEventPayload("[Step Budget Continuation] finish edits")?.kind).toBe("runtime")
    expect(parseStructuredEventPayload("[observer stall] nudge")?.kind).toBe("observer")
    expect(parseStructuredEventPayload('<subagent id="ses_1" state="completed" agent="docs">ok</subagent>')?.kind).toBe(
      "subagent",
    )
  })
})
