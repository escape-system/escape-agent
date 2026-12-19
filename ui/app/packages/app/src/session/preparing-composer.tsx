import { createEffect, on, onCleanup } from "solid-js"
import { useLocation } from "@solidjs/router"
import { ComposerEditor } from "@/composer/editor/editor"
import { setCursorPosition } from "@/composer/editor/dom"
import { createComposerEditor } from "@/composer/editor/interaction"
import type { PendingSession } from "@/shell/tabs/tabs"

export function PreparingComposer(props: { pending: PendingSession }) {
  const location = useLocation()
  let element: HTMLElement | undefined

  const editor = createComposerEditor({
    store: () => props.pending.composer.store,
    commands: () => [],
    context: () => [],
    searchContextFiles: () => [],
    onEditor: (value) => {
      element = value
    },
    view: {
      draftOnly: true,
      submit: { stopping: () => false, onSubmit() {}, onStop() {} },
    },
  })

  createEffect(
    on(
      () => props.pending,
      (pending) => {
        const pathname = location.pathname
        editor.restoreFocus(pending.composer.cursor())
        onCleanup(() => {
          const wasFocused = document.activeElement === element
          const cursor = pending.composer.cursor()
          if (!wasFocused) return
          const transfer = () => {
            const editors = document.querySelectorAll<HTMLDivElement>('[data-component="composer-editor"]')
            const next = Array.from(editors).find((node) => node !== element && node.isConnected)
            if (!next) return false
            next.focus({ preventScroll: true })
            setCursorPosition(next, cursor ?? 0)
            return true
          }
          // Try synchronously first so iOS/Android preserve the open soft keyboard
          // across the `/new` -> `/session/:id` preparing handoff.
          if (transfer()) return
          queueMicrotask(() => {
            if (transfer()) return
            requestAnimationFrame(() => void transfer())
          })
        })
      },
    ),
  )

  return (
    <div data-component="session-composer-dock" class="w-full shrink-0 bg-v2-background-bg-base pb-3">
      <div class="mx-auto w-full px-3 md:max-w-session">
        <ComposerEditor controller={editor} modelControlsVisible={false} />
      </div>
    </div>
  )
}
