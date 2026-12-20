import {
  OpenCode,
  type MessageListInput,
  type MessageListOutput,
  type OpenCodeClient,
  type SessionInboxListInput,
  type SessionMessageGetInput,
} from "@escape/client/promise"
import type { ServerConnection } from "@/runtime/server/registry"
import { decode64 } from "@/runtime/persistence/base64"

export function authTokenFromCredentials(input: { password: string }) {
  return btoa(`escape:${input.password}`)
}

export function authFromToken(token: string | null) {
  const decoded = decode64(token ?? undefined)

  if (!decoded) return
  const separator = decoded.indexOf(":")

  if (separator === -1) return

  return {
    password: decoded.slice(separator + 1),
  }
}

export const MEDIA_URI_CAPABILITY = "experimental-media-uri"

export const CAPABILITIES_HEADER = "X-Escape-Capabilities"

/** `mediaRefs: false` reads stored media as inline bytes, for callers such as export that need self-contained messages. */
export type ServerRequestOptions = OpenCode.RequestOptions & { readonly mediaRefs?: false }

export function createApiForServer(input: { server: ServerConnection.HttpBase; fetch?: typeof globalThis.fetch }) {
  return withMediaRefs(
    OpenCode.make({
      baseUrl: input.server.url,
      fetch: input.fetch,
      headers: input.server.password
        ? {
            Authorization: `Basic ${authTokenFromCredentials({
              password: input.server.password,
            })}`,
          }
        : undefined,
    }),
  )
}

/**
 * Only the message and inbox reads can return stored media as `media:<hash>` refs, so only they carry the capability.
 * A custom header makes a cross-origin request preflighted, which every other request must keep avoiding.
 */
function withMediaRefs(api: OpenCodeClient) {
  return {
    ...api,
    message: {
      ...api.message,
      list: (input: MessageListInput, options?: ServerRequestOptions) =>
        api.message.list(input, mediaRefOptions(options)),
    },
    session: {
      ...api.session,
      message: {
        ...api.session.message,
        get: (input: SessionMessageGetInput, options?: ServerRequestOptions) =>
          api.session.message.get(input, mediaRefOptions(options)),
      },
      inbox: {
        ...api.session.inbox,
        list: (input: SessionInboxListInput, options?: ServerRequestOptions) =>
          api.session.inbox.list(input, mediaRefOptions(options)),
      },
    },
  }
}

function mediaRefOptions(options: ServerRequestOptions | undefined): OpenCode.RequestOptions | undefined {
  if (options?.mediaRefs === false) return options
  const headers = new Headers(options?.headers)
  headers.set(CAPABILITIES_HEADER, MEDIA_URI_CAPABILITY)

  return { ...options, headers }
}

/**
 * The server's ranged read of one file, for media elements. They cannot send the Authorization header, and a credential
 * never goes in a DOM URL, so a server that needs a password has none: its media downloads through the API instead.
 */
export function fileStreamUrl(server: ServerConnection.HttpBase, input: { path: string; directory: string }) {
  if (server.password) return

  const url = new URL(
    `api/fs/read/${input.path.split("/").map(encodeURIComponent).join("/")}`,
    server.url.endsWith("/") ? server.url : `${server.url}/`,
  )

  url.searchParams.set("location[directory]", input.directory)

  return url.href
}

export function createCompactMessageLister(input: {
  server: ServerConnection.HttpBase
  fetch?: typeof globalThis.fetch
}) {
  const fetcher = input.fetch ?? globalThis.fetch
  const base = input.server.url.endsWith("/") ? input.server.url : `${input.server.url}/`
  return async (
    params: MessageListInput,
    options?: { readonly signal?: AbortSignal },
  ): Promise<MessageListOutput> => {
    const url = new URL(`api/session/${encodeURIComponent(params.sessionID)}/message`, base)
    url.searchParams.set("view", "compact")
    if (params.limit !== undefined) url.searchParams.set("limit", String(params.limit))
    if (params.order !== undefined) url.searchParams.set("order", params.order)
    if (params.cursor !== undefined) url.searchParams.set("cursor", params.cursor)
    if (params.type !== undefined) url.searchParams.set("type", params.type)
    const headers = new Headers()
    headers.set(CAPABILITIES_HEADER, MEDIA_URI_CAPABILITY)
    if (input.server.password) {
      headers.set("Authorization", `Basic ${authTokenFromCredentials({ password: input.server.password })}`)
    }
    const response = await fetcher(url.toString(), {
      method: "GET",
      headers,
      signal: options?.signal,
    })
    if (!response.ok) {
      const body = await response.text().catch(() => "")
      throw new Error(body || `HTTP ${response.status} loading compact messages`)
    }
    return (await response.json()) as MessageListOutput
  }
}

export type ServerApi = ReturnType<typeof createApiForServer>
