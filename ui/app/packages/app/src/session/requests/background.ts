import type {
  JsonValue,
  SessionInfo,
  SessionMessageAssistant,
  SessionMessageAssistantTool,
  SessionMessageInfo,
  ShellInfo,
} from "@escape/client/promise"
import { Option, Schema } from "effect"
import { createMemo } from "solid-js"
import { sessionParentID } from "@/shell/routes/session"
import type { WaitInfo, WaitKind } from "./waits"

// `started` is when the work began running: the latest call's run time, the child session's creation, or the shell's
// start. A subagent's `partID` names the call that still blocks the run.
type Subagent = {
  id: string
  type: "subagent"
  sessionID: string | undefined
  partID: string | undefined
  label: string | undefined
  agent?: string
  started: number
}

type Task =
  | (Omit<Subagent, "label"> & { label: string })
  | { id: string; type: "shell"; label: string; started: number }

export type SessionBlocking = {
  type: WaitKind
  partID: string
  id: string | undefined
  label: string | undefined
  agent: string | undefined
  started: number
  canBackground?: boolean
}

type LegacyBlocking = {
  type: "shell" | "subagent"
  partID: string
  id: string | undefined
  label: string | undefined
  agent: string | undefined
  started: number
}

type CallInfo = { label: string | undefined; agent: string | undefined; started: number }

type Scan = {
  calls: Map<string, CallInfo>
  parts: Map<string, SessionMessageAssistantTool>
  blocking: LegacyBlocking[]
}

type ServerDerived = {
  subagents: Subagent[]
  subagentTasks: (Omit<Subagent, "label"> & { label: string })[]
  shellTasks: { id: string; type: "shell"; label: string; started: number }[]
}

const decodeString = Schema.decodeUnknownOption(Schema.String)

// Tool input and metadata are open JSON, so a field of the wrong type reads as absent.
const text = (value: JsonValue | undefined) => Option.getOrUndefined(decodeString(value))

function partInput(part: SessionMessageAssistantTool | undefined): Record<string, JsonValue> | undefined {
  if (!part || part.state.status === "streaming") return undefined
  return part.state.input
}

function partMetadata(part: SessionMessageAssistantTool | undefined): Record<string, JsonValue> | undefined {
  if (!part || part.state.status === "streaming") return undefined
  return part.state.metadata
}

function waitLabel(wait: WaitInfo, part: SessionMessageAssistantTool | undefined): string | undefined {
  const input = partInput(part)
  if (wait.kind === "shell") return text(input?.command)
  if (wait.kind === "subagent") return text(input?.description)
  return text(input?.description) ?? text(input?.command) ?? part?.name
}

/**
 * Request that the server detach this session's backgroundable foreground waits. Works for root and child/worker
 * sessions alike; there is no optimistic state, and errors reach the caller through `onError` (toast).
 */
export async function requestSessionBackground(input: {
  sessionID: string | undefined
  request: (sessionID: string) => Promise<unknown>
  onError?: (error: unknown) => void
}): Promise<boolean> {
  if (!input.sessionID) return false
  try {
    await input.request(input.sessionID)
    return true
  } catch (error) {
    input.onError?.(error)
    return false
  }
}

export function createSessionBackground(input: {
  sessionID: () => string | undefined
  messages: (id: string) => SessionMessageInfo[]
  sessions: () => SessionInfo[]
  status: (id: string) => "idle" | "running"
  shells: () => ShellInfo[]
  waits?: () => readonly WaitInfo[] | undefined
}) {
  // `undefined` means the waits route is unavailable (older server): only then is the message-history scan the
  // blocking source. A server that speaks waits keeps the scan solely for labels and durable metadata fallback.
  const waits = createMemo(() => input.waits?.())

  const history = createMemo((): Scan => {
    // The latest call for each child names it; calls never decide whether it still runs.
    const calls = new Map<string, CallInfo>()
    const parts = new Map<string, SessionMessageAssistantTool>()
    const id = input.sessionID()

    const assistant = (id ? input.messages(id) : []).reduce<SessionMessageAssistant | undefined>((latest, message) => {
      if (message.type !== "assistant") return latest
      message.content.forEach((part) => {
        if (part.type !== "tool") return
        if (part.state.status !== "streaming") parts.set(part.id, part)
        if (part.name !== "subagent" || part.state.status === "streaming") return
        const sessionID = text(partMetadata(part)?.sessionID)

        if (!sessionID) return
        calls.set(sessionID, {
          label: text(partInput(part)?.description),
          agent: text(partInput(part)?.agent),
          started: part.time.ran ?? part.time.created,
        })
      })

      return message.time.completed === undefined ? message : latest
    }, undefined)

    return {
      calls,
      parts,
      blocking:
        assistant?.content.flatMap((part) => {
          if (part.type !== "tool" || part.state.status !== "running") return []

          if (part.name !== "shell" && part.name !== "subagent") return []
          const shell = part.name === "shell"
          // A running tool part may omit metadata (and, defensively, input): read both as absent
          // instead of throwing while the session loads.
          const metadata = part.state.metadata
          const input = part.state.input

          return [
            {
              type: shell ? ("shell" as const) : ("subagent" as const),
              partID: part.id,
              id: text(shell ? metadata?.shellID : metadata?.sessionID),
              label: text(shell ? input?.command : input?.description),
              agent: shell ? undefined : text(input?.agent),
              started: part.time.ran ?? part.time.created,
            },
          ]
        }) ?? [],
    }
  })

  // Server waits are the blocking truth: every foreground wait for this session blocks the run; foreground waits
  // for other sessions never leak into this screen.
  const blocking = createMemo((): SessionBlocking[] => {
    const current = waits()
    if (current === undefined) return history().blocking
    const id = input.sessionID()
    if (!id) return []
    const scan = history()

    return current
      .filter((wait) => wait.sessionID === id && wait.status === "foreground")
      .map((wait) => {
        const part = scan.parts.get(wait.toolCallID)
        return {
          type: wait.kind,
          partID: wait.toolCallID,
          id: wait.targetID,
          label: waitLabel(wait, part),
          agent: wait.kind === "subagent" ? text(partInput(part)?.agent) : undefined,
          started: wait.created,
          canBackground: wait.canBackground,
        }
      })
  })

  // The background button/command is enabled only when a foreground wait can actually detach.
  const canBackground = createMemo(() => {
    const current = waits()
    if (current === undefined) return blocking().length > 0
    const id = input.sessionID()
    if (!id) return false
    return current.some((wait) => wait.sessionID === id && wait.status === "foreground" && wait.canBackground)
  })

  const legacySubagents = (): Subagent[] => {
    const id = input.sessionID()

    if (!id) return []
    const current = history()
    const sessions = input.sessions()
    const parents = new Map(sessions.map((info) => [info.id, sessionParentID(info)]))

    const descends = (sessionID: string) => {
      const seen = new Set<string>()
      let parentID = parents.get(sessionID)

      while (parentID && !seen.has(parentID)) {
        if (parentID === id) return true
        seen.add(parentID)
        parentID = parents.get(parentID)
      }

      return false
    }

    // A call names its child once the child exists; until the call reports it, the child's title is its description.
    const calls = current.blocking.flatMap((item) => (item.type === "subagent" ? [item] : []))

    const child = (item: (typeof calls)[number], info: SessionInfo) =>
      item.id ? info.id === item.id : !!item.label && sessionParentID(info) === id && info.title === item.label

    const running = sessions.flatMap((info): Subagent[] => {
      if (input.status(info.id) !== "running" || !descends(info.id)) return []
      const latest = current.calls.get(info.id)

      return [
        {
          id: info.id,
          type: "subagent",
          sessionID: info.id,
          partID: calls.find((item) => child(item, info))?.partID,
          label: latest?.label ?? info.title ?? info.id,
          agent: latest?.agent,
          started: latest?.started ?? info.time.created,
        },
      ]
    })

    const pending = calls.flatMap((item): Subagent[] =>
      sessions.some((info) => child(item, info))
        ? []
        : [
            {
              id: item.id ?? item.partID,
              type: "subagent",
              sessionID: item.id,
              partID: item.partID,
              label: item.label,
              agent: item.agent,
              started: item.started,
            },
          ],
    )

    // Work that blocks the run comes before work already in the background.
    return [...pending, ...running.filter((task) => task.partID), ...running.filter((task) => !task.partID)]
  }

  const serverDerived = createMemo((): ServerDerived | undefined => {
    const current = waits()
    if (current === undefined) return undefined
    const id = input.sessionID()
    if (!id) return { subagents: [], subagentTasks: [], shellTasks: [] }
    const scan = history()
    const sessions = input.sessions()
    const sessionByID = new Map(sessions.map((info) => [info.id, info]))
    const parents = new Map(sessions.map((info) => [info.id, sessionParentID(info)]))

    const descends = (sessionID: string) => {
      const seen = new Set<string>()
      let parentID = parents.get(sessionID)

      while (parentID && !seen.has(parentID)) {
        if (parentID === id) return true
        seen.add(parentID)
        parentID = parents.get(parentID)
      }

      return false
    }

    const waitsForSession = current.filter((wait) => wait.sessionID === id)
    const knownToolCalls = new Set(waitsForSession.map((wait) => wait.toolCallID))
    const foregroundChildIDs = new Set<string>()
    const subagentKeys = new Set<string>()
    const foregroundSubagents: Subagent[] = []

    for (const wait of waitsForSession) {
      if (wait.kind !== "subagent" || wait.status !== "foreground") continue
      const childID = wait.targetID || undefined
      if (childID) foregroundChildIDs.add(childID)
      const key = childID ?? `part:${wait.toolCallID}`
      if (subagentKeys.has(key)) continue
      subagentKeys.add(key)
      const part = scan.parts.get(wait.toolCallID)
      const info = childID ? sessionByID.get(childID) : undefined
      const call = childID ? scan.calls.get(childID) : undefined
      foregroundSubagents.push({
        id: childID ?? wait.toolCallID,
        type: "subagent",
        sessionID: childID,
        partID: wait.toolCallID,
        label: waitLabel(wait, part) ?? call?.label ?? info?.title ?? childID,
        agent: text(partInput(part)?.agent) ?? call?.agent,
        started: wait.created,
      })
    }

    const backgroundSubagents: (Omit<Subagent, "label"> & { label: string })[] = []
    const backgroundKeys = new Set<string>()
    const addBackground = (item: Omit<Subagent, "label"> & { label: string }, key: string) => {
      if (subagentKeys.has(key) || backgroundKeys.has(key)) return
      backgroundKeys.add(key)
      backgroundSubagents.push(item)
    }

    for (const wait of waitsForSession) {
      if (wait.kind !== "subagent" || wait.status !== "detached") continue
      const childID = wait.targetID || undefined
      const part = scan.parts.get(wait.toolCallID)
      const info = childID ? sessionByID.get(childID) : undefined
      const call = childID ? scan.calls.get(childID) : undefined
      addBackground(
        {
          id: childID ?? wait.toolCallID,
          type: "subagent",
          sessionID: childID,
          partID: undefined,
          label: waitLabel(wait, part) ?? call?.label ?? info?.title ?? childID ?? wait.toolCallID,
          agent: text(partInput(part)?.agent) ?? call?.agent,
          started: wait.created,
        },
        childID ?? `part:${wait.toolCallID}`,
      )
    }

    // A running descendant with no foreground wait is work the session has already let run in the background.
    for (const info of sessions) {
      if (input.status(info.id) !== "running" || !descends(info.id) || foregroundChildIDs.has(info.id)) continue
      const call = scan.calls.get(info.id)
      addBackground(
        {
          id: info.id,
          type: "subagent",
          sessionID: info.id,
          partID: undefined,
          label: call?.label ?? info.title ?? info.id,
          agent: call?.agent,
          started: call?.started ?? info.time.created,
        },
        info.id,
      )
    }

    // Durable tool-part metadata fallback: only when the wait registry has no entry for that tool call (legacy
    // pre-upgrade rows, reconnects after a missed ephemeral wait event, or a restart with an empty registry).
    // Background `subagent` tool parts retain `metadata.status = "running"` permanently, so verify the child session
    // still exists and is actually running before resurfacing it.
    for (const part of scan.parts.values()) {
      if (part.name !== "subagent" || knownToolCalls.has(part.id)) continue
      const metadata = partMetadata(part)
      if (!metadata || text(metadata.status) !== "running") continue
      const childID = text(metadata.sessionID)
      if (!childID || foregroundChildIDs.has(childID)) continue
      const info = sessionByID.get(childID)
      if (!info || input.status(childID) !== "running") continue
      const call = scan.calls.get(childID)
      const inputValue = partInput(part)
      addBackground(
        {
          id: childID,
          type: "subagent",
          sessionID: childID,
          partID: undefined,
          label: text(inputValue?.description) ?? call?.label ?? info.title ?? childID,
          agent: text(inputValue?.agent) ?? call?.agent,
          started: part.time.ran ?? part.time.created,
        },
        childID,
      )
    }

    const shellTasks: { id: string; type: "shell"; label: string; started: number }[] = []
    const seenShells = new Set<string>()
    const shellByID = new Map(input.shells().map((shell) => [shell.id, shell]))

    for (const wait of waitsForSession) {
      if (wait.kind !== "shell" || wait.status !== "detached") continue
      const job = wait.targetID
      if (!job || seenShells.has(job)) continue
      seenShells.add(job)
      const part = scan.parts.get(wait.toolCallID)
      shellTasks.push({
        id: job,
        type: "shell",
        label: waitLabel(wait, part) ?? job,
        started: wait.created,
      })
    }

    for (const part of scan.parts.values()) {
      if (part.name !== "shell" || knownToolCalls.has(part.id)) continue
      const metadata = partMetadata(part)
      if (!metadata || text(metadata.status) !== "running") continue
      const job = text(metadata.job) ?? text(metadata.shellID)
      if (!job || seenShells.has(job)) continue
      const shell = shellByID.get(job)
      if (!shell || shell.status !== "running") continue
      seenShells.add(job)
      shellTasks.push({
        id: job,
        type: "shell",
        label: text(partInput(part)?.command) ?? job,
        started: part.time.ran ?? part.time.created,
      })
    }

    return {
      subagents: [...foregroundSubagents, ...backgroundSubagents],
      subagentTasks: backgroundSubagents,
      shellTasks,
    }
  })

  // Like the TUI, a subagent runs exactly while its session, or any session below it, is running. A blocking call
  // stands in only until its child session is known.
  const subagents = createMemo((): Subagent[] => {
    const derived = serverDerived()
    if (derived) return derived.subagents
    return legacySubagents()
  })

  const legacyTasks = (): Task[] => {
    const id = input.sessionID()

    if (!id) return []
    const current = history()

    const shells = input.shells().flatMap((shell) => {
      if (shell.status !== "running" || shell.metadata?.sessionID !== id) return []

      if (
        current.blocking.some(
          (item) => item.type === "shell" && (item.id === shell.id || (!!item.label && shell.command === item.label)),
        )
      )
        return []

      return [{ id: shell.id, type: "shell" as const, label: shell.command, started: shell.time.started }]
    })

    return [
      ...legacySubagents().flatMap((task) => (task.partID ? [] : [{ ...task, label: task.label ?? task.id }])),
      ...shells,
    ]
  }

  // Background work: detached waits, running subagents with no foreground wait, and the durable metadata fallback
  // for tool calls the wait registry has no entry for.
  const tasks = createMemo((): Task[] => {
    const derived = serverDerived()
    if (derived) return [...derived.subagentTasks, ...derived.shellTasks]
    return legacyTasks()
  })

  return { blocking, subagents, tasks, canBackground }
}
