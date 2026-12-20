import { authTokenFromCredentials } from "@/runtime/server/api"
import type { ServerConnection } from "@/runtime/server/registry"
import { isConfigObject, serverMessage } from "@/settings/agentic/config"

export type AutomationTrigger =
  | { type: "at"; at: string; tz?: string }
  | { type: "every"; every: string; tz?: string }
  | { type: "cron"; cron: string; tz?: string }
  | { type: "event"; server: string; event: string; args?: Record<string, unknown> }

export type AutomationPromptTarget = { session: string; subagent?: never; model?: never } | { session?: never; subagent: string; model?: string }

export type AutomationAction =
  | { type: "prompt"; prompt: string; to: AutomationPromptTarget }
  | { type: "code"; code: string; args?: unknown }
  | { type: "shell"; command: string }

export type AutomationStatus = "active" | "paused" | "done"

export type AutomationOutcome = "fired" | "late" | "skipped" | "disabled" | "failed" | "expired"

export type AutomationInfo = {
  id: string
  name: string
  projectID: string
  sessionID?: string
  directory: string
  trigger: AutomationTrigger
  tz: string
  action: AutomationAction
  expires?: number
  status: AutomationStatus
  nextDueAt?: number
  runCount: number
  failures?: number
  lastRunAt?: number
  lastOutcome?: AutomationOutcome
  lastOutput?: string
  running?: boolean
  state?: unknown
  time: {
    created: number
    updated: number
  }
}

export type AutomationRunCause = "scheduled" | "manual" | "event" | "resume"

export type AutomationRunRecord = {
  id: string
  automationID: string
  cause: AutomationRunCause
  startedAt: number
  finishedAt?: number
  durationMs?: number
  outcome: AutomationOutcome
  output?: string
  sessionID?: string
  messageID?: string
  jobID?: string
}

export type CreateAutomationInput = {
  sessionID?: string
  directory?: string
  name: string
  trigger: AutomationTrigger
  action: AutomationAction
  expires?: number
}

export type UpdateAutomationInput = {
  name?: string
  trigger?: AutomationTrigger
  action?: AutomationAction
  expires?: number
  clearExpires?: boolean
}

export class AutomationRequestError extends Error {
  readonly status: number
  constructor(status: number, message: string) {
    super(message)
    this.name = "AutomationRequestError"
    this.status = status
  }
}

export async function serverRequest(
  http: ServerConnection.HttpBase,
  path: string,
  init?: RequestInit,
): Promise<Response> {
  const base = http.url.endsWith("/") ? http.url : `${http.url}/`
  const headers = new Headers(init?.headers)

  if (http.password) {
    headers.set("Authorization", `Basic ${authTokenFromCredentials({ password: http.password })}`)
  }

  if (init?.body !== undefined && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json")
  }

  return fetch(new URL(path.replace(/^\//, ""), base), { ...init, headers })
}

async function readEnvelope<T>(http: ServerConnection.HttpBase, path: string, init?: RequestInit): Promise<T> {
  const response = await serverRequest(http, path, init)

  if (!response.ok) {
    throw new AutomationRequestError(response.status, await serverMessage(response))
  }

  const body: unknown = await response.json()

  if (!isConfigObject(body) || !("data" in body)) {
    throw new Error(`Malformed response from ${path}`)
  }

  return body.data as T
}

export function listAutomations(
  http: ServerConnection.HttpBase,
  input?: { sessionID?: string; directory?: string },
  options?: { signal?: AbortSignal },
) {
  const params = new URLSearchParams()

  if (input?.sessionID) params.set("sessionID", input.sessionID)

  if (input?.directory) params.set("directory", input.directory)
  const query = params.toString()

  return readEnvelope<AutomationInfo[]>(
    http,
    `/api/experimental/automation${query ? `?${query}` : ""}`,
    { signal: options?.signal },
  )
}

export function getAutomation(
  http: ServerConnection.HttpBase,
  id: string,
  options?: { signal?: AbortSignal },
) {
  return readEnvelope<AutomationInfo>(http, `/api/experimental/automation/${encodeURIComponent(id)}`, {
    signal: options?.signal,
  })
}

export function createAutomation(http: ServerConnection.HttpBase, input: CreateAutomationInput) {
  return readEnvelope<AutomationInfo>(http, "/api/experimental/automation", {
    method: "POST",
    body: JSON.stringify(input),
  })
}

export function updateAutomation(http: ServerConnection.HttpBase, id: string, input: UpdateAutomationInput) {
  return readEnvelope<AutomationInfo>(http, `/api/experimental/automation/${encodeURIComponent(id)}`, {
    method: "PATCH",
    body: JSON.stringify(input),
  })
}

export function runAutomationAction(
  http: ServerConnection.HttpBase,
  id: string,
  operation: "pause" | "resume" | "run",
) {
  return readEnvelope<AutomationInfo>(http, `/api/experimental/automation/${encodeURIComponent(id)}/${operation}`, {
    method: "POST",
  })
}

export async function deleteAutomation(http: ServerConnection.HttpBase, id: string): Promise<void> {
  const response = await serverRequest(http, `/api/experimental/automation/${encodeURIComponent(id)}`, {
    method: "DELETE",
  })

  if (!response.ok) {
    throw new AutomationRequestError(response.status, await serverMessage(response))
  }
}

export function listAutomationRuns(
  http: ServerConnection.HttpBase,
  id: string,
  input?: { limit?: number },
  options?: { signal?: AbortSignal },
) {
  const limit = input?.limit ?? 50

  return readEnvelope<AutomationRunRecord[]>(
    http,
    `/api/experimental/automation/${encodeURIComponent(id)}/runs?limit=${encodeURIComponent(String(limit))}`,
    { signal: options?.signal },
  )
}
