import { authTokenFromCredentials } from "@/runtime/server/api"
import { useServerSDK } from "@/runtime/server/client"
import type { ServerConnection } from "@/runtime/server/registry"

export type ApiFetchFn = (path: string, init?: RequestInit) => Promise<Response>

/** Checks whether a parsed value is a plain JSON record object. */
export function isJsonRecord(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value)
}

/** Extracts the server's error message from `{ message }`, `{ data: { message } }`, or `{ issues }`. */
export async function extractServerError(response: Response): Promise<string> {
  try {
    const body: unknown = await response.json()

    if (isJsonRecord(body)) {
      if (Array.isArray(body.issues) && body.issues.length > 0) {
        const joined = body.issues
          .flatMap((item) => {
            if (!isJsonRecord(item)) return []
            const path = typeof item.path === "string" ? item.path : ""
            const message = typeof item.message === "string" ? item.message : ""
            if (!message) return []
            return [path ? `${path}: ${message}` : message]
          })
          .join("; ")
        if (joined) return joined
      }

      if (typeof body.message === "string" && body.message) return body.message

      if (isJsonRecord(body.data) && typeof body.data.message === "string" && body.data.message) {
        return body.data.message
      }
    }
  } catch {
    // Non-JSON error body; fall back to HTTP status line.
  }

  return `${response.status} ${response.statusText}`.trim()
}

/**
 * Authenticated HTTP helper targeting a server connection's base URL.
 * Prefers the server's queued `fetch` when provided so concurrency limits,
 * timeouts, and abort cleanup apply consistently to extension endpoints.
 */
export async function apiFetch(
  http: Pick<ServerConnection.HttpBase, "url" | "password">,
  path: string,
  init?: RequestInit,
  fetcher: typeof globalThis.fetch = globalThis.fetch,
): Promise<Response> {
  const base = http.url.endsWith("/") ? http.url : `${http.url}/`
  const headers = new Headers(init?.headers)

  if (http.password && !headers.has("Authorization")) {
    headers.set("Authorization", `Basic ${authTokenFromCredentials({ password: http.password })}`)
  }

  if (init?.body !== undefined && !(init.body instanceof FormData) && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json")
  }

  return fetcher(new URL(path.replace(/^\//, ""), base), { ...init, headers })
}

/** Returns an authenticated `/api/*` request function bound to the active server SDK. */
export function useApiFetch(): ApiFetchFn {
  const sdk = useServerSDK()

  return (path: string, init?: RequestInit) => apiFetch(sdk.http, path, init, sdk.fetch ?? globalThis.fetch)
}
