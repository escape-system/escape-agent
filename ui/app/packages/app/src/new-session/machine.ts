import { Predicate } from "effect"

/** Per-phase timeouts for starting a new session from the draft composer. */
export const NEW_SESSION_TIMEOUTS = {
  sessionCreateMs: 30_000,
  mcpPrepareMs: 120_000,
  worktreeCreateMs: 660_000,
} as const

export type NewSessionPhase =
  | "idle"
  | "preparing"
  | "resolving_directory"
  | "preparing_mcp"
  | "creating_session"
  | "promoting"
  | "succeeded"
  | "failed"

export class NewSessionTimeoutError extends Error {
  readonly phase: NewSessionPhase
  readonly timeoutMs: number

  constructor(phase: NewSessionPhase, timeoutMs: number, message?: string) {
    super(message ?? `Timed out during ${phase.replaceAll("_", " ")} after ${Math.round(timeoutMs / 1000)}s`)
    this.name = "TimeoutError"
    this.phase = phase
    this.timeoutMs = timeoutMs
  }
}

/**
 * Races `task` against a bounded timeout, clearing the timer on settlement and
 * invoking `onTimeout` so callers can abort underlying work without leaking resources.
 */
export async function withPhaseTimeout<T>(
  task: Promise<T>,
  timeoutMs: number,
  phase: NewSessionPhase,
  onTimeout?: () => void,
): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined

  const timeout = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      onTimeout?.()
      reject(new NewSessionTimeoutError(phase, timeoutMs))
    }, timeoutMs)
  })

  try {
    return await Promise.race([task, timeout])
  } finally {
    if (timer !== undefined) clearTimeout(timer)
  }
}

/** Extracts a user-facing error message from an opaque rejection. */
export function newSessionErrorMessage(cause: unknown, fallback: string): string {
  if (Predicate.hasProperty(cause, "message") && Predicate.isString(cause.message) && cause.message) {
    return cause.message
  }

  if (
    Predicate.hasProperty(cause, "data") &&
    Predicate.hasProperty(cause.data, "message") &&
    Predicate.isString(cause.data.message) &&
    cause.data.message
  ) {
    return cause.data.message
  }

  return fallback
}

/** Formats plain text from a session handoff message for safe clipboard copy on rollback failure. */
export function copyablePromptText(promptText: string, errorText: string): string {
  if (!promptText.trim()) return errorText
  return `${promptText}\n\n---\n${errorText}`
}

export type NewSessionRollbackOutcome = {
  /** True when the draft already had new user input and rollback avoided overwriting it. */
  draftDirty: boolean
}
