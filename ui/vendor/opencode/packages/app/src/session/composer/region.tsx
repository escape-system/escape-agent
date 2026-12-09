import type { SessionUserActions } from "@opencode/session-ui/message"
import { getFilename } from "@opencode/util/path"
import { useDialog } from "@opencode/ui/context/dialog"
import { isScrollKeyTarget, scrollKey, scrollKeyOwner } from "@opencode/ui/scroll-view"
import { makeEventListener } from "@solid-primitives/event-listener"
import { useNavigate } from "@solidjs/router"
import { createEffect, createMemo, on, onCleanup, onMount, type Accessor } from "solid-js"
import { useComposerState } from "@/composer/persistence"
import { createComposerControls } from "@/composer/selection"
import { setCursorPosition } from "@/composer/editor/dom"
import { promptLength } from "@/composer/prompt-parts"
import { useCommand } from "@/shell/commands/command"
import { useLanguage } from "@/runtime/i18n/language"
import { useData } from "@/runtime/server/current"
import { useServerSDK } from "@/runtime/server/client"
import { showToast } from "@/shell/notifications/toast"
import { useLocal } from "@/providers/models/selection"
import { usePlatform } from "@/runtime/platform/platform"
import { uuid } from "@/runtime/persistence/uuid"
import { contextItemKey } from "@/composer/schema"
import type { QuoteSource } from "@/composer/quote-source"
import type { ComposerQuoteAnchor } from "@opencode/plugin/gui"
import { useWorkspaceLocation } from "@/workspaces/location"
import { requireServerKey, sessionHref } from "@/shell/routes/session"
import { useComposerCommands } from "@/composer/commands"
import { useSessionCommands } from "../commands/use-session-commands"
import type { SessionModel } from "../model"
import type { SessionScreenLayout } from "../screen-layout"
import { syncPromptModel } from "../session-model-helpers"
import type { SessionTimelineInteraction } from "../timeline/interaction"
import { createSessionRevert } from "../revert"
import { useSessionFork } from "../fork"
import { createSessionComposerController } from "./controller"
import { resolveSessionComposerSelection } from "./selection"
import { createSessionRequestModel } from "../requests/model"
import type { Region } from "@/runtime/plugin/panels"

export { ActiveSessionComposerRegion } from "./active-region"

export function createActiveSessionRegion(input: {
  session: SessionModel
  screen: SessionScreenLayout
  timeline: SessionTimelineInteraction
  region: Region
  visible: Accessor<boolean>
}) {
  const command = useCommand()
  const data = useData()
  const server = useServerSDK()
  const dialog = useDialog()
  const language = useLanguage()
  const local = useLocal()
  const location = useWorkspaceLocation()
  const navigate = useNavigate()
  const platform = usePlatform()
  const prompt = useComposerState()
  const state = createSessionRequestModel()
  const controls = createComposerControls()
  let promptRef: HTMLDivElement | undefined

  createEffect(
    on(
      () => [input.timeline.lastUserMessage(), input.session.data.info()] as const,
      () => {
        const message = input.timeline.lastUserMessage()
        const info = input.session.data.info()
        const selection = resolveSessionComposerSelection(info, message?.metadata)

        if (info && selection.agent && selection.model) {
          local.session.restore({ sessionID: info.id, agent: selection.agent, model: selection.model })
        }
      },
    ),
  )
  createEffect(() => {
    const id = input.session.identity.params.id

    if (!id || !prompt.ready() || !local.session.ready()) return
    // Prompt model is a submission mirror. Local drafts and durable session state own selection.
    syncPromptModel(local, prompt)
  })
  createEffect(
    on(
      () => ({ directory: location().directory, id: input.session.identity.params.id }),
      (next, previous) => {
        if (!previous || (next.directory === previous.directory && next.id === previous.id)) return

        if (previous.id && !next.id) local.session.reset()
      },
      { defer: true },
    ),
  )

  const openAttachment: NonNullable<SessionUserActions["openAttachment"]> = (file) => {
    const source = file.source
    const fileData = "data" in file ? file.data : undefined
    const fileUri = "uri" in file ? file.uri : undefined

    const inlineUrl =
      source?.type === "uri" ? source.uri : fileData !== undefined ? `data:${file.mime};base64,${fileData}` : undefined

    const download = () => {
      void (
        inlineUrl
          ? Promise.resolve(inlineUrl)
          : fileUri
            ? server.media.load(fileUri, file.mime)
            : Promise.resolve(undefined)
      ).then((url) => {
        if (!url) return
        const anchor = document.createElement("a")
        anchor.href = url
        anchor.download = getFilename(file.name) || "attachment"
        anchor.click()
      })
    }

    const path = file.name ?? ""
    const absolute = path.startsWith("/") || path.startsWith("\\\\") || /^[a-zA-Z]:[\\/]/.test(path)

    if (!platform.revealPath || !absolute) return download()
    void platform.revealPath(path).then((revealed) => {
      if (!revealed) download()
    }, download)
  }

  const focus = () => {
    if (!input.session.data.isChild()) promptRef?.focus()
  }

  const openParent = () => {
    const id = input.session.data.parentID()

    if (id) navigate(sessionHref(requireServerKey(input.session.identity.params.serverKey), id))
  }

  const editable = (target: EventTarget | null | undefined) => {
    if (!(target instanceof HTMLElement)) return false

    return /^(INPUT|TEXTAREA|SELECT|BUTTON)$/.test(target.tagName) || target.isContentEditable
  }

  const activeElement = () => {
    let current: Element | null = document.activeElement

    while (current instanceof HTMLElement && current.shadowRoot?.activeElement) {
      current = current.shadowRoot.activeElement
    }

    return current instanceof HTMLElement ? current : undefined
  }

  const handleKeyDown = (event: KeyboardEvent) => {
    if (event.defaultPrevented) return
    const path = event.composedPath()
    const target = path.find((item): item is HTMLElement => item instanceof HTMLElement)
    const active = activeElement()

    if (
      path.some((item) => item instanceof HTMLElement && item.closest("[data-prevent-autofocus]") !== null) ||
      editable(target) ||
      (active && (active.closest("[data-prevent-autofocus]") || editable(active))) ||
      dialog.active
    ) {
      return
    }

    if (event.key === "Escape" && input.session.data.isChild()) {
      event.preventDefault()
      openParent()

      return
    }

    if (active === promptRef) {
      if (event.key === "Escape") promptRef?.blur()

      return
    }

    const key = scrollKey(event)

    if (key) {
      const scroller = input.timeline.scroller()

      if (!scroller || !isScrollKeyTarget(target ?? null, key)) return

      if (scrollKeyOwner(scroller, target ?? null, key) !== scroller) return
      input.timeline.view.markUserScroll(scroller)

      return
    }

    // Focusing on the ⌘V keydown makes the browser's paste land in the composer through its normal paste path.
    const paste = (event.metaKey || event.ctrlKey) && !event.altKey && event.key.toLowerCase() === "v"

    if (event.key.length !== 1 || event.key === "Unidentified" || ((event.ctrlKey || event.metaKey) && !paste)) return

    if (state.blocked() || input.session.data.isChild() || !promptRef) return
    promptRef.focus()
    setCursorPosition(promptRef, prompt.cursor() ?? promptLength(prompt.current()))
  }

  onMount(() => makeEventListener(document, "keydown", handleKeyDown))

  const revert = createSessionRevert({
    session: input.session,
    setActiveMessage: input.timeline.actions.setActiveMessage,
    focus,
  })

  const revertMessage: NonNullable<SessionUserActions["revert"]> = ({ messageID }) => revert.to(messageID)
  const fork = useSessionFork()
  const forkMessage: NonNullable<SessionUserActions["fork"]> = (target) => fork(target).then(() => undefined)

  const recalled = new Set<string>()

  // The free allowance stops a prompt after it was sent. Hand its text back so switching models and resending is one
  // step, unless the user has already started typing something else.
  onCleanup(
    location().event.on("session.step.failed", (event) => {
      const sessionID = input.session.identity.params.id

      if (!sessionID || event.data.sessionID !== sessionID || event.data.error.type !== "provider.free-limit") return

      if (recalled.has(event.data.assistantMessageID)) return
      recalled.add(event.data.assistantMessageID)

      if (
        !prompt.ready() ||
        !prompt.current().every((part) => part.type === "text" && part.content.length === 0) ||
        prompt.context.items().length > 0
      )
        return

      const messages = input.session.history.messages()
      const end = messages.findIndex((item) => item.id === event.data.assistantMessageID)

      for (let i = end - 1; i >= 0; i--) {
        const item = messages[i]

        if (!item || item.type === "shell" || item.type === "idle") return

        if (item.type === "user" && !data.session.input.has(sessionID, item.id)) {
          revert.recall(item)

          return
        }
      }
    }),
  )

  const notifyFailed = () => {
    showToast({ title: language.t("common.requestFailed") })
  }

  const pendingSteer: NonNullable<SessionUserActions["pending"]> = {
    status: (messageID) => {
      const sessionID = input.session.identity.params.id

      return sessionID ? data.session.pending.status(sessionID, messageID) : undefined
    },
    queue: ({ sessionID, messageID }) =>
      server.api.session.inbox
        .update({ sessionID, inboxID: messageID, delivery: "queue" })
        .then(() => undefined, notifyFailed),
    steer: ({ sessionID, messageID }) =>
      server.api.session.inbox
        .update({ sessionID, inboxID: messageID, delivery: "steer" })
        .then(() => undefined, notifyFailed),
    remove: ({ sessionID, messageID }) =>
      server.api.session.inbox.cancel({ sessionID, inboxID: messageID }).then(() => undefined, notifyFailed),
  }

  useComposerCommands()
  useSessionCommands({
    session: input.session,
    region: input.region,
    background: {
      blocking: () => state.background.blocking().length > 0,
      move: state.background.move,
    },
    navigateMessageByOffset: input.timeline.actions.navigateMessage,
    revert,
    focusInput: focus,
    model: () => {
      const selection = controls().model.selection
      const model = selection.current()
      const credentialID = selection.credential?.current()

      return model
        ? {
            id: model.id,
            providerID: model.provider.id,
            variant: selection.variant.current(),
            ...(credentialID ? { credentialID } : {}),
          }
        : undefined
    },
  })
  command.register("palette", () => [
    {
      id: "command.palette",
      title: language.t("command.palette"),
      hidden: true,
      onSelect: () => command.trigger("file.open", "palette"),
    },
  ])

  const dock = {
    state,
    parentID: input.session.data.parentID,
    centered: input.screen.centered,
    onResponseSubmit: input.timeline.actions.resume,
    openParent,
    focusPrompt: () => focusPrompt(),
    setPromptRef: (element: HTMLDivElement) => {
      promptRef = element
    },
    setDockRef: input.timeline.view.setDockRef,
  }

  const active = createMemo(
    on(
      () => (input.visible() ? input.session.identity.sessionID() : undefined),
      (sessionID) =>
        sessionID
          ? createSessionComposerController({
              sessionID,
              sessionKey: input.session.identity.sessionKey,
              controls,
              dock,
            })
          : undefined,
    ),
  )

  const focusPrompt = () => {
    if (!promptRef) return
    promptRef.focus()
    setCursorPosition(promptRef, prompt.cursor() ?? promptLength(prompt.current()))
  }

  return {
    active,
    focused: () => !!promptRef?.contains(document.activeElement),
    drop: {
      active: () => active()?.drop.active() ?? false,
      input: () => active()?.drop.input(),
    },
    quote: {
      source: () => prompt.capture().quoteSource,
      // A child session has no composer to quote into, and a shell command takes no quotes.
      available: () => !input.session.data.isChild() && prompt.capture().mode.current() !== "shell",
      add: (text: string, source: QuoteSource, anchor?: ComposerQuoteAnchor) => {
        const item = { type: "quote" as const, text, commentID: uuid() }
        prompt.context.add(item)

        if (source.length) prompt.capture().quoteSource.add(contextItemKey(item), source)

        if (anchor) {
          prompt.capture().quoteSource.pend(contextItemKey(item))

          return prompt.capture().quoteComment.set(contextItemKey(item), anchor)
        }

        focusPrompt()
      },
      focus: focusPrompt,
    },
    actions: {
      timeline: {
        get revert() {
          if (input.session.data.isChild()) return

          return revertMessage
        },
        get fork() {
          if (input.session.data.isChild()) return

          return forkMessage
        },
        get pending() {
          return pendingSteer
        },
        // The advisory compaction row posts the same route as /compact; no separate endpoint.
        get compact() {
          const sessionID = input.session.identity.params.id
          if (!sessionID) return

          return () => data.session.compact({ sessionID }).then(() => undefined, notifyFailed)
        },
        get chooseModel() {
          if (input.session.data.isChild()) return

          return () => command.trigger("model.choose")
        },
        openAttachment,
      } satisfies SessionUserActions,
    },
    requests: state,
  }
}

export type ActiveSessionRegionModel = ReturnType<typeof createActiveSessionRegion>

