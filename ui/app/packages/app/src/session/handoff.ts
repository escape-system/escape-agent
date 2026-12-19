import type { ModelRef, SessionMessageUser } from "@escape/client/promise"
import { getOwner, onCleanup } from "solid-js"
import { createStore } from "solid-js/store"
import type { ServerSDK } from "@/runtime/server/client"

// A submitted prompt the timeline shows before the server admits it, with the agent and model it was sent with.
export type SessionMessageHandoff = {
  message: SessionMessageUser
  selection: { agent: string; model: ModelRef }
}

const MAX = 40

const [handoffs, setHandoffs] = createStore<Record<string, SessionMessageHandoff | undefined>>({})

const handoffOrder = new Map<string, VoidFunction | undefined>()

export const setSessionMessageHandoff = (key: string, handoff: SessionMessageHandoff, cleanup?: VoidFunction) => {
  const previous = handoffOrder.get(key)
  if (previous && previous !== cleanup) previous()
  handoffOrder.delete(key)
  handoffOrder.set(key, cleanup)
  setHandoffs(key, handoff)

  while (handoffOrder.size > MAX) {
    const first = handoffOrder.keys().next().value
    if (first === undefined) return
    const evictCleanup = handoffOrder.get(first)
    handoffOrder.delete(first)
    evictCleanup?.()
    setHandoffs(first, undefined)
  }
}

export const getSessionMessageHandoff = (key: string) => handoffs[key]

export const clearSessionMessageHandoff = (key: string, messageID: string) => {
  if (handoffs[key]?.message.id !== messageID) return
  const cleanup = handoffOrder.get(key)
  handoffOrder.delete(key)
  cleanup?.()
  setHandoffs(key, undefined)
}

// Holds a session's handoff until the server's admission echo, which follows the echoes of the switches it projects.
export function createSessionMessageHandoff(key: string, sessionID: string, event: ServerSDK["event"]) {
  let unsubscribeEnqueued: VoidFunction | undefined
  let unsubscribeDelivered: VoidFunction | undefined

  const stopListeners = () => {
    unsubscribeEnqueued?.()
    unsubscribeEnqueued = undefined
    unsubscribeDelivered?.()
    unsubscribeDelivered = undefined
  }

  if (getOwner()) {
    onCleanup(stopListeners)
  }

  return {
    set(handoff: SessionMessageHandoff) {
      stopListeners()
      const clearNow = () => {
        stopListeners()
        clearSessionMessageHandoff(key, handoff.message.id)
      }
      setSessionMessageHandoff(key, handoff, stopListeners)
      unsubscribeEnqueued = event.on("session.inbox.enqueued", (item) => {
        if (item.data.sessionID !== sessionID || item.data.inboxID !== handoff.message.id) return
        clearNow()
      })
      unsubscribeDelivered = event.on("session.inbox.delivered", (item) => {
        if (item.data.sessionID !== sessionID || item.data.inboxID !== handoff.message.id) return
        clearNow()
      })
    },
    clear(messageID: string) {
      stopListeners()
      clearSessionMessageHandoff(key, messageID)
    },
    dispose() {
      stopListeners()
    },
  }
}
