import { SessionMessage } from "@escape/schema/session-message"
import { ClientError, type SessionMessageUser } from "@escape/client/promise"
import { createEffect, createRoot, createSignal, getOwner, onCleanup, runWithOwner, type Accessor } from "solid-js"
import type { PromptComment } from "./comment-note"
import type { PromptHistoryComment } from "./history/entry"
import { isCommentItem, type ContextItem, type ImageAttachmentPart, type Prompt } from "./state"
import { clonePrompt, promptLength, serializePrompt } from "./prompt-parts"
import type { ComposerAdapter, ComposerDelivery, ComposerSelection, ComposerSession } from "./adapter"
import { createComposerSubmission } from "./submission-state"
import { buildPromptRequest, noteComment, quoteComment } from "./request"
import { setCursorPosition } from "./editor/dom"
import { blobDataUrl, resolveBlobUrl } from "@/runtime/persistence/drafts"
import { isAttachment } from "./prompt-parts"
import type { ModelSelection } from "@/providers/models/selection"
import { parseSlashCommand } from "./client-slash-command"
// Reuse the send-failure formatter so a rejected stop reports the same server/network detail a failed send does.
import { formatServerError } from "@/runtime/server/errors"

const submitting = new WeakSet<object>()

// The model each session was last switched to from this client, by session ID.
const switched = new Map<string, string>()

// Per-session stop bookkeeping. `generation` changes on every accepted stop, so an admission retry that straddles a
// stop cannot start a turn the user cancelled; `inFlight` makes a repeated Stop click while the first request is
// pending a no-op.
type StopState = { generation: number; inFlight: boolean }

const stops = new Map<string, StopState>()

function stopState(id: string) {
  const existing = stops.get(id)

  if (existing) return existing
  const created: StopState = { generation: 0, inFlight: false }

  stops.set(id, created)

  return created
}

function stopGeneration(id: string) {
  return stops.get(id)?.generation ?? 0
}

type ComposerSubmission = {
  id: SessionMessage.ID
  mode: "normal" | "shell"
  prompt: Prompt
  context: ReturnType<ComposerAdapter["state"]["context"]["items"]>
  text: string
  images: ImageAttachmentPart[]
  selection: ComposerSelection
  delivery: ComposerDelivery
}

type ComposerSubmitInput = {
  adapter: ComposerAdapter
  mode: Accessor<"normal" | "shell">
  commands: Accessor<readonly { name: string }[] | undefined>
  editor: () => HTMLDivElement | undefined
  queueScroll: () => void
  addToHistory: (prompt: Prompt, mode: "normal" | "shell") => void
  removeFromHistory: (prompt: Prompt, mode: "normal" | "shell", comments: PromptHistoryComment[]) => void
  resetHistory: () => void
  setMode: (mode: "normal" | "shell") => void
  closePopover: () => void
  delivery?: (alternate: boolean) => ComposerDelivery
  clientCommand?: (text: string) => (() => void | Promise<void>) | undefined
  notify: {
    missingSelection: () => void
    unqueueable: () => void
    // oxlint-disable-next-line anti-slop/no-unknown-parameters -- a rejected send is opaque; the notifier formats it
    failed: (kind: "shell" | "command" | "prompt", error: unknown) => void
  }
  comments: {
    capture: () => PromptHistoryComment[]
    clear: () => void
    restore: (comments: PromptHistoryComment[]) => void
  }
}

export function createComposerSubmit(input: ComposerSubmitInput) {
  const owner = getOwner()
  const [held, setHeld] = createSignal(false)

  const submit = async (event: globalThis.Event, options?: { alternate?: boolean }): Promise<void> => {
    event.preventDefault()

    if (held()) return

    const prompt = clonePrompt(input.adapter.state.current())
    const text = submissionText(prompt)
    const clientCommand = input.mode() === "normal" ? input.clientCommand?.(text) : undefined

    if (clientCommand) {
      if (submitting.has(input.adapter.state)) return
      submitting.add(input.adapter.state)

      try {
        // Client commands such as /btw answer with the session's model, so apply the composer's selection first,
        // following the same steer rule as server commands.
        const selection = currentSelection(input)

        if (input.adapter.kind === "active-session" && selection && (input.delivery?.(false) ?? "steer") === "steer")
          await applySelection(
            input.adapter.session(),
            selection,
            input.adapter.controls().model.selection.trackSessionCommit,
          )
        clearClientCommand(input, prompt)
        await clientCommand()
      } catch (error) {
        input.notify.failed("command", error)
      } finally {
        submitting.delete(input.adapter.state)
      }

      return
    }

    const submission = createComposerSubmission({
      target: input.adapter.state,
      prompt,
      context: input.adapter.state.context.items().map((item) => {
        if (item.type === "note") return { ...item, live: item.live ? { ...item.live } : undefined }

        if (item.type === "quote") return { ...item, source: item.source ? { ...item.source } : undefined }

        return { ...item, selection: item.selection ? { ...item.selection } : undefined }
      }),
    })

    const read = readSubmission(input, submission.prompt, submission.context, text, options?.alternate ?? false)

    // A cold Location lists its agents and models only after its plugins activate, so hold the send until then.
    if (read === "loading") {
      setHeld(true)
      const loaded = await whenLoaded(input, owner, held)
      setHeld(false)

      if (loaded) await submit(event, options)

      return
    }

    if (!read) {
      if (input.adapter.working() && input.adapter.kind === "active-session") void input.adapter.interrupt()

      return
    }

    // Like the TUI, a shell command runs now or not at all; it cannot wait in the queue.
    if (read.mode === "shell" && read.delivery === "queue") {
      input.notify.unqueueable()

      return
    }

    if (submitting.has(input.adapter.state)) return

    // Images restored from a draft or history carry ids only; the optimistic message shows their URLs.
    const value = {
      ...read,
      images: await Promise.all(
        read.images.map(async (image) => ({
          ...image,
          blob: { ...image.blob, url: (await resolveBlobUrl(image.blob)) ?? image.blob.url },
        })),
      ),
    }

    submitting.add(input.adapter.state)
    const comments = input.comments.capture()
    // Capture command intent before starting a session in a worktree whose catalog has not loaded.
    const command = value.mode === "normal" ? findCommand(input.commands(), value.text) : undefined

    try {
      const started =
        input.adapter.kind === "active-session"
          ? { session: input.adapter.session(), cleanupReady: Promise.resolve() }
          : await input.adapter.start(value.selection, submission, handoffMessage(value))

      if (!started) return
      const session = started.session

      input.addToHistory(value.prompt, value.mode)
      input.resetHistory()
      const restore = () => restoreSubmission(input, submission, value, comments)

      if (value.mode === "normal" && !command) {
        // The timeline shows a steer, and any switches it makes, as the composer clears; a queued prompt shows in
        // the queue once admitted.
        if (value.delivery === "steer")
          session.handoff.set({
            message: handoffMessage(value),
            selection: {
              agent: value.selection.agent,
              model: {
                id: value.selection.model.modelID,
                providerID: value.selection.model.providerID,
                variant: value.selection.variant,
                ...(value.selection.model.credentialID ? { credentialID: value.selection.model.credentialID } : {}),
              },
            },
          })
        const optimisticBusy = !input.adapter.working()

        // Like iOS, a steer moves the run's blocking shells and subagents to the background. The move follows
        // admission: the steer already waits in the inbox when the moved work ends the step, so that step reads it.
        const background = value.delivery === "steer" && !optimisticBusy ? session.background?.() : undefined

        if (optimisticBusy) session.data.session.setStatus(session.id, "running")

        const sending = sendPrompt(session, value, input.adapter.controls().model.selection.trackSessionCommit).then(
          () => {
            void background?.move()

            return { ok: true as const }
          },
          (error) => ({ ok: false as const, error }),
        )

        await started.cleanupReady
        await started.complete?.()
        input.adapter.submitted()
        // Like the TUI, sent context goes with the prompt rather than riding along on the next one.
        submission.context.forEach((item) => submission.target().context.remove(item.key))
        input.comments.clear()
        clearSubmission(input, submission)
        void sending.then((result) => {
          if (!result.ok)
            failSubmission(input, session, "prompt", result.error, restore, value.id, () => {
              if (optimisticBusy) session.data.session.setStatus(session.id, "idle")
            })
        })

        return
      }

      await started.cleanupReady
      await started.complete?.()
      input.adapter.submitted()

      if (value.mode === "shell") {
        clearSubmission(input, submission)
        void sendShell(session, value).catch((error) => failSubmission(input, session, "shell", error, restore))

        return
      }

      if (command) {
        clearSubmission(input, submission)
        void sendCommand(session, value, command, input.adapter.controls().model.selection.trackSessionCommit).catch(
          (error) => failSubmission(input, session, "command", error, restore, value.id),
        )

        return
      }
    } finally {
      submitting.delete(input.adapter.state)
    }
  }

  return {
    submit,
    held,
    stop: () => {
      // Stopping a held send cancels it and leaves the prompt in the composer.
      if (held()) return Promise.resolve(void setHeld(false))

      if (input.adapter.kind !== "active-session") return Promise.resolve()
      const adapter = input.adapter
      const session = adapter.session()
      const state = stopState(session.id)

      // A second click while the first request is pending must not send another interrupt.
      if (state.inFlight) return Promise.resolve()
      state.inFlight = true
      // Any admission retry that straddles this stop belongs to a turn the user cancelled.
      state.generation += 1

      // Clear the run now so the stop reads as immediate, following the send path's optimistic status write. The store
      // keeps the request durable: every status read reports idle until an execution boundary settles it, so a lagging
      // running event cannot make the session look busy again. A rejected request releases it and puts the state back.
      const wasRunning = adapter.working()

      if (wasRunning) session.data.session.requestStop([session.id])

      return Promise.resolve()
        .then(() => adapter.interrupt())
        .then(
          // A fulfilled request means the run is stopped, including when the server had nothing live to interrupt.
          () => undefined,
          (error) => {
            if (wasRunning) {
              // The run is still live: drop the durable stop mark and put the projected state back.
              session.data.session.releaseStop(session.id)
              session.data.session.setStatus(session.id, "running")
            }
            input.notify.failed("prompt", stopFailure(error))
          },
        )
        .finally(() => {
          state.inFlight = false
        })
    },
  }
}

// A stop failure is not a send failure; keep the server/network detail but say what failed. A fulfilled request is
// success even when the server reports `{"interrupted": false}` (nothing live was left to interrupt).
function stopFailure(
  // oxlint-disable-next-line anti-slop/no-unknown-parameters -- a rejected interrupt is opaque; formatServerError reads it
  error: unknown,
) {
  const message = "Failed to stop the run"
  const detail = formatServerError(error, undefined, message)

  return new Error(detail === message ? message : `${message}: ${detail}`)
}

function clearClientCommand(input: ComposerSubmitInput, prompt: Prompt) {
  input.adapter.state.set([{ type: "text", content: "", start: 0, end: 0 }, ...prompt.filter(isAttachment)], 0)
  input.adapter.state.mode.set("normal")
  input.setMode("normal")
  input.closePopover()
}

function selectionModel(selection: ComposerSelection) {
  const model: ComposerSelection["model"] & { variant?: string } = { ...selection.model }

  if (selection.variant) model.variant = selection.variant

  return model
}

function submissionText(prompt: Prompt) {
  return prompt.map((part) => ("content" in part ? part.content : "")).join("")
}

function handoffMessage(value: ComposerSubmission): SessionMessageUser {
  const text = submissionText(serializePrompt(value.prompt))

  return {
    id: value.id,
    type: "user",
    text,
    files: value.images.map((image) => ({
      data: "",
      mime: image.mime,
      source: { type: "uri", uri: image.blob.url },
      name: image.sourcePath ?? image.filename,
    })),
    metadata: {
      displayText: text,
      attachments: value.prompt.flatMap((part) =>
        part.type === "path" ? [{ name: part.filename, mime: part.mime, path: part.path }] : [],
      ),
      comments: value.context.flatMap((item): PromptComment[] => {
        if (item.type === "quote") return [quoteComment(item)]

        if (item.type === "note") return [noteComment(item, item.comment.trim())]
        const comment = item.comment?.trim()

        if (!comment) return []

        return [
          {
            path: item.path,
            comment,
            selection: item.selection && { ...item.selection },
            preview: item.preview,
            origin: item.commentOrigin,
          },
        ]
      }),
      agent: value.selection.agent,
      model: selectionModel(value.selection),
    },
    time: { created: Date.now() },
  }
}

function readSubmission(
  input: ComposerSubmitInput,
  prompt: Prompt,
  context: ComposerSubmission["context"],
  text: string,
  alternate: boolean,
): ComposerSubmission | "loading" | undefined {
  const mode = input.mode()

  if (mode === "shell" && !text.trim()) return
  const images = prompt.filter((part): part is ImageAttachmentPart => part.type === "image")
  // Like the TUI's blank Enter, file chips alone send nothing; they wait for text.
  const comments = context.filter(isCommentItem).length

  if (!text.trim() && !prompt.some(isAttachment) && comments === 0) return

  const selection = currentSelection(input)

  if (!selection) {
    if (input.adapter.controls().model.loading) return "loading"
    input.notify.missingSelection()

    return
  }

  const retry = input.adapter.state.retry.current()

  const retryID =
    retry &&
    retry.agent === selection.agent &&
    retry.providerID === selection.model.providerID &&
    retry.modelID === selection.model.modelID &&
    (retry.variant ?? "default") === (selection.variant ?? "default")
      ? retry.id
      : undefined

  return {
    id: retryID ?? SessionMessage.ID.create(),
    mode,
    prompt,
    context,
    text,
    images,
    selection,
    delivery: input.delivery?.(alternate) ?? "steer",
  }
}

// Resolves false if the hold is stopped, the draft changes or the composer unmounts first, so the prompt stays in the
// composer instead of sending.
function whenLoaded(input: ComposerSubmitInput, owner: ReturnType<typeof getOwner>, held: Accessor<boolean>) {
  const draft = JSON.stringify(input.adapter.state.current())

  return new Promise<boolean>((resolve) =>
    createRoot((dispose) => {
      const settle = (loaded: boolean) => {
        dispose()
        resolve(loaded)
      }

      runWithOwner(owner, () => onCleanup(() => settle(false)))
      createEffect(() => {
        if (!held() || JSON.stringify(input.adapter.state.current()) !== draft) return settle(false)

        if (!input.adapter.controls().model.loading) settle(true)
      })
    }),
  )
}

function currentSelection(input: ComposerSubmitInput): ComposerSelection | undefined {
  const controls = input.adapter.controls()
  const model = controls.model.selection.current()
  const agent = controls.agents.current

  if (!model || !agent) return
  const credentialID = controls.model.selection.credential?.current()

  return {
    agent,
    model: {
      modelID: model.id,
      providerID: model.provider.id,
      ...(credentialID ? { credentialID } : {}),
    },
    variant: controls.model.selection.variant.current(),
  }
}

function clearSubmission(input: ComposerSubmitInput, submission: ReturnType<typeof createComposerSubmission>) {
  submission.clear()
  submission.target().mode.set("normal")
  input.setMode("normal")
  input.closePopover()

  if (window.matchMedia("(max-width: 767px)").matches) input.editor()?.blur()
}

function restoreSubmission(
  input: ComposerSubmitInput,
  submission: ReturnType<typeof createComposerSubmission>,
  value: ComposerSubmission,
  comments: PromptHistoryComment[],
) {
  const restored = submission.restore()

  if (!restored) return false
  // The prompt is back in the composer; its history entry would only keep attachments referenced.
  input.removeFromHistory(value.prompt, value.mode, comments)
  restored.target.set(restored.prompt, promptLength(restored.prompt))
  restored.target.mode.set(value.mode)
  restored.target.context.replaceComments(
    restored.context.filter(isCommentItem).map((item): ContextItem => {
      if (item.type === "quote")
        return {
          type: "quote",
          text: item.text,
          comment: item.comment,
          source: item.source ? { ...item.source } : undefined,
          commentID: item.commentID,
        }

      if (item.type === "note")
        return {
          type: "note",
          origin: item.origin,
          label: item.label,
          title: item.title,
          subtitle: item.subtitle,
          icon: item.icon,
          subject: item.subject,
          href: item.href,
          live: item.live,
          comment: item.comment,
          commentID: item.commentID,
        }

      return {
        type: "file",
        path: item.path,
        selection: item.selection,
        comment: item.comment,
        commentID: item.commentID,
        commentOrigin: item.commentOrigin,
        preview: item.preview,
      }
    }),
  )
  submission.sources.forEach((item) => restored.target.quoteSource.add(item.key, item.source))
  restored.context.forEach((item) => {
    if (item.type === "file" && !item.comment?.trim())
      restored.target.context.add({
        type: "file",
        path: item.path,
        selection: item.selection,
        name: item.name,
        description: item.description,
      })
  })

  // A recovered follow-up changes the payload, so it must use a new admission ID.
  if (value.mode === "normal" && restored.prompt === submission.prompt) {
    restored.target.retry.set({
      id: value.id,
      agent: value.selection.agent,
      providerID: value.selection.model.providerID,
      modelID: value.selection.model.modelID,
      variant: value.selection.variant,
    })
  }

  if (!submission.current(input.adapter.state)) return true

  input.comments.restore(comments)
  input.setMode(value.mode)
  input.closePopover()
  requestAnimationFrame(() => {
    const editor = input.editor()

    if (!editor) return
    editor.focus()
    setCursorPosition(editor, promptLength(value.prompt))
    input.queueScroll()
  })

  return true
}

async function sendShell(session: ComposerSession, value: ComposerSubmission) {
  await session.api.shell({ sessionID: session.id, id: value.id, command: value.text })
}

function findCommand(commands: ReturnType<ComposerSubmitInput["commands"]>, text: string) {
  const parsed = parseSlashCommand(text)

  if (!parsed || !commands?.some((item) => item.name === parsed.name)) return

  return { command: parsed.name, arguments: parsed.input }
}

async function sendCommand(
  session: ComposerSession,
  value: ComposerSubmission,
  command: { command: string; arguments: string },
  track?: ModelSelection["trackSessionCommit"],
) {
  const request = await buildSubmissionRequest(session, value)

  // Like queued prompts, queued commands must not apply the composer's selection to active work.
  if (value.delivery === "steer") await applySelection(session, value.selection, track)
  await session.api.command({
    sessionID: session.id,
    name: command.command,
    text: command.arguments,
    files: request.files.map((file) => ({
      uri: file.uri,
      name: file.name,
      description: file.description,
      mention: file.mention,
    })),
    agents: request.agents,
    skills: request.skills,
    delivery: value.delivery,
  })
}

async function applySelection(
  session: ComposerSession,
  selection: ComposerSelection,
  track?: ModelSelection["trackSessionCommit"],
  beforeModel?: () => Promise<void>,
) {
  const cancel = track?.(session.id, selection)

  try {
    const current = session.current()

    if (current?.agent !== selection.agent) {
      await session.api.switchAgent({ sessionID: session.id, agent: selection.agent })
    }

    await beforeModel?.()

    // Skip an unchanged model so a send never waits on that request. An agent switch or a revert can move the
    // model, and cached SSE state may lag this client's earlier switch, which must also match.
    const model = `${selection.model.providerID}/${selection.model.modelID}/${selection.variant ?? ""}/${selection.model.credentialID ?? ""}`
    const saved =
      current?.model &&
      `${current.model.providerID}/${current.model.id}/${current.model.variant ?? ""}/${current.model.credentialID ?? ""}`

    if (
      current?.agent === selection.agent &&
      !current.revert &&
      saved === model &&
      (switched.get(session.id) ?? model) === model
    )
      return
    await session.api.switchModel({
      sessionID: session.id,
      model: {
        id: selection.model.modelID,
        providerID: selection.model.providerID,
        variant: selection.variant,
        ...(selection.model.credentialID ? { credentialID: selection.model.credentialID } : {}),
      },
    })
    switched.set(session.id, model)
  } catch (error) {
    cancel?.()
    throw error
  }
}

const nonRetryablePromptErrorTags = new Set([
  "InvalidRequestError",
  "UnauthorizedError",
  "ForbiddenError",
  "SessionNotFoundError",
  "LocationNotFoundError",
  "ProjectNotFoundError",
  "MessageNotFoundError",
  "AgentNotFoundError",
  "ProviderNotFoundError",
  "ConflictError",
  "SessionBusyError",
  "PayloadTooLargeError",
  "UnprocessableEntityError",
])

function isRetryableStatus(status: number) {
  return status === 429 || (status >= 500 && status <= 599)
}

// oxlint-disable-next-line anti-slop/no-unknown-parameters -- rejected prompt errors are opaque across fetch/client boundaries
function readHttpStatus(error: unknown): number | undefined {
  // oxlint-disable-next-line anti-slop/no-runtime-typeof -- probing opaque rejection object
  if (!error || typeof error !== "object") return undefined
  const record = error as {
    status?: unknown
    statusCode?: unknown
    cause?: unknown
    response?: unknown
  }

  for (const candidate of [record.status, record.statusCode]) {
    // oxlint-disable-next-line anti-slop/no-runtime-typeof -- validating numeric HTTP status
    if (typeof candidate === "number" && Number.isInteger(candidate)) return candidate
  }

  // oxlint-disable-next-line anti-slop/no-runtime-typeof -- probing nested response object
  if (record.response && typeof record.response === "object") {
    const status = (record.response as { status?: unknown }).status

    // oxlint-disable-next-line anti-slop/no-runtime-typeof -- validating numeric HTTP status
    if (typeof status === "number" && Number.isInteger(status)) return status
  }

  // oxlint-disable-next-line anti-slop/no-runtime-typeof -- probing Error.cause object
  if (record.cause && typeof record.cause === "object") {
    const cause = record.cause as { status?: unknown; statusCode?: unknown }

    for (const candidate of [cause.status, cause.statusCode]) {
      // oxlint-disable-next-line anti-slop/no-runtime-typeof -- validating numeric HTTP status
      if (typeof candidate === "number" && Number.isInteger(candidate)) return candidate
    }
  }

  return undefined
}

/** True only for transient transport/5xx/429 failures that are safe to retry once on /prompt. */
// oxlint-disable-next-line anti-slop/no-unknown-parameters -- rejected prompt errors are opaque across fetch/client boundaries
export function isRetryablePromptError(error: unknown): boolean {
  if (error instanceof ClientError) {
    if (error.reason === "Transport") return true

    if (error.reason === "UnexpectedStatus") {
      const match = /^UnexpectedStatus:\s*(\d{3})$/.exec(error.message)
      const messageStatus = match ? Number(match[1]) : undefined
      const status = readHttpStatus(error) ?? messageStatus

      return status !== undefined ? isRetryableStatus(status) : false
    }

    return false
  }

  const status = readHttpStatus(error)

  if (status !== undefined) return isRetryableStatus(status)

  // oxlint-disable-next-line anti-slop/no-runtime-typeof -- probing tagged declared error bodies
  if (error && typeof error === "object") {
    const tag =
      // oxlint-disable-next-line anti-slop/no-runtime-typeof -- validating string tag
      "_tag" in error && typeof error._tag === "string"
        ? error._tag
        : // oxlint-disable-next-line anti-slop/no-runtime-typeof -- validating string error name
          "name" in error && typeof error.name === "string"
          ? error.name
          : undefined

    if (tag === "ServiceUnavailableError") return true

    if (tag && nonRetryablePromptErrorTags.has(tag)) return false
  }

  if (!(error instanceof Error)) return false

  if (error.name === "AbortError" || error.name === "TimeoutError") return false

  if (error instanceof TypeError) return true

  return /network|fetch|econnreset|econnrefused|enotfound|timedout|timeout|response lost|socket|load failed/i.test(
    error.message,
  )
}

async function sendPrompt(
  session: ComposerSession,
  value: ComposerSubmission,
  track: ModelSelection["trackSessionCommit"] | undefined,
) {
  const request = await buildSubmissionRequest(session, value)

  // Switching agent or model reconfigures the session immediately, and with it
  // the remainder of a running turn. A steer targets that turn, so its
  // selection applies now; a queued follow-up must not reconfigure the turn it
  // waits behind, so it runs with the session selection at delivery time (the
  // intended selection stays recorded in its metadata).
  // Like the TUI, a staged revert settles after the agent switch and before the model switch and admission. The
  // server would otherwise commit it on admission and delete every row from its boundary on, the model switch too.
  const settle = async () => {
    if (session.current()?.revert) await session.api.revert.commit({ sessionID: session.id })
  }

  const commit = () => (value.delivery === "steer" ? applySelection(session, value.selection, track, settle) : settle())
  // The data layer admits the prompt locally before it commits the selection, so a steer shows as pending while the
  // selection commits. A staged revert settles before admission instead: its committed echo removes every local row
  // from its boundary on. Only an idle session stages one, and a prompt into it starts work rather than showing as
  // pending.
  const staged = !!session.current()?.revert

  if (staged) await commit()
  // A retried admission reuses the first commit rather than switching again.
  let committed: Promise<void> | undefined

  const admission = {
    id: value.id,
    sessionID: session.id,
    delivery: value.delivery,
    text: request.text,
    files: request.files.map((file) => ({
      uri: file.uri,
      name: file.name,
      description: file.description,
      mention: file.mention,
    })),
    agents: request.agents,
    skills: request.skills,
    metadata: {
      displayText: request.displayText,
      comments: request.comments,
      attachments: request.attachments,
      agent: value.selection.agent,
      model: selectionModel(value.selection),
    },
    prepare: staged ? undefined : () => (committed ??= commit()),
  }

  // One duplicate attempt covers a transient transport/5xx/429 failure or lost response.
  // Deterministic 4xx/413 rejections are never retried, and a stop between the two attempts is terminal.
  const generation = stopGeneration(session.id)

  await session.data.session.prompt(admission).catch((error) => {
    if (stopGeneration(session.id) !== generation) return

    if (!isRetryablePromptError(error)) throw error

    return session.data.session.prompt(admission)
  })
}

async function buildSubmissionRequest(session: ComposerSession, value: ComposerSubmission) {
  const images = await Promise.all(
    value.images.map(async (attachment) => ({
      ...attachment,
      dataUrl: await blobDataUrl(attachment.blob, attachment.mime),
    })),
  )

  return buildPromptRequest({
    prompt: value.prompt,
    context: value.context,
    images,
    text: value.text,
    sessionDirectory: session.directory,
  })
}

function failSubmission(
  input: ComposerSubmitInput,
  session: ComposerSession,
  kind: "shell" | "command" | "prompt",
  // oxlint-disable-next-line anti-slop/no-unknown-parameters -- a rejected send is opaque; the notifier formats it
  error: unknown,
  restore: () => boolean,
  messageID?: string,
  rollback?: () => void,
) {
  if (messageID && session.admitted(messageID)) return

  if (messageID) session.handoff.clear(messageID)
  rollback?.()
  restore()
  input.notify.failed(kind, error)
}
