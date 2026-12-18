import { createEffect, createSignal, onCleanup, type Accessor } from "solid-js"

const MINUTE = 60_000

const HOUR = 60 * MINUTE

const DAY = 24 * HOUR

export function relativeTime(created: number, now: number) {
  const elapsed = Math.max(0, now - created)

  if (elapsed < MINUTE) return { unit: "now" } as const

  if (elapsed < HOUR) return { unit: "minute", count: Math.floor(elapsed / MINUTE) } as const

  if (elapsed < DAY) return { unit: "hour", count: Math.floor(elapsed / HOUR) } as const

  if (elapsed < 7 * DAY) return { unit: "day", count: Math.floor(elapsed / DAY) } as const

  return { unit: "date" } as const
}

function createSharedClock(intervalMs: number) {
  const [now, setNow] = createSignal(Date.now())
  let subscribers = 0
  let timer: ReturnType<typeof setInterval> | undefined

  const sync = () => {
    if (typeof document !== "undefined" && document.hidden) return
    setNow(Date.now())
  }

  const onVisibility = () => {
    if (!document.hidden && subscribers > 0) setNow(Date.now())
  }

  const attach = () => {
    subscribers++
    if (subscribers === 1) {
      setNow(Date.now())
      timer = setInterval(sync, intervalMs)
      if (typeof document !== "undefined") {
        document.addEventListener("visibilitychange", onVisibility)
      }
    }
    return () => {
      subscribers--
      if (subscribers === 0) {
        if (timer) clearInterval(timer)
        timer = undefined
        if (typeof document !== "undefined") {
          document.removeEventListener("visibilitychange", onVisibility)
        }
      }
    }
  }

  return (enabled?: Accessor<boolean>) => {
    if (!enabled) {
      onCleanup(attach())
      return now
    }
    createEffect(() => {
      if (!enabled()) return
      onCleanup(attach())
    })
    return now
  }
}

const subscribeMinuteClock = createSharedClock(30_000)
const subscribeSecondClock = createSharedClock(1_000)

// One shared clock for every relative timestamp on screen; it only ticks while visible and mounted.
export function useNow() {
  return subscribeMinuteClock()
}

// One shared 1-second clock for running indicators/elapsed timers; pauses automatically when tab is hidden or idle.
export function useSecondNow(enabled?: Accessor<boolean>) {
  return subscribeSecondClock(enabled)
}
