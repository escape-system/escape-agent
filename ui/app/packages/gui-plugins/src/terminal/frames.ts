const encoder = new TextEncoder()

/** One frame from the PTY socket, already classified. */
export type PtyFrame =
  /** Raw UTF-8/binary shell output bytes. `bytes` is its byte length in the stream (the cursor advances by it). */
  | { readonly type: "output"; readonly data: Uint8Array; readonly bytes: number }
  /** Legacy text output frame (kept for test/compat callers). */
  | { readonly type: "output-text"; readonly text: string; readonly bytes: number }
  /** A control frame carrying the server's byte cursor and optional truncation marker. */
  | { readonly type: "cursor"; readonly cursor: number | undefined; readonly truncated?: boolean }
  /** Nothing to do: an empty frame, or a control frame we cannot read. */
  | { readonly type: "ignore" }

function parseControlJson(payload: string): PtyFrame {
  try {
    const parsed = JSON.parse(payload) as unknown
    if (!parsed || typeof parsed !== "object") return { type: "ignore" }
    const record = parsed as Record<string, unknown>
    const rawCursor = record.cursor
    const cursor =
      typeof rawCursor === "number" && Number.isSafeInteger(rawCursor) && rawCursor >= 0 ? rawCursor : undefined
    const truncated = record.truncated === true ? true : undefined
    return truncated ? { type: "cursor", cursor, truncated } : { type: "cursor", cursor }
  } catch {
    return { type: "ignore" }
  }
}

/**
 * Classifies one socket frame.
 *
 * In **protocol v2** (`protocolV2: true`), control frames are Text JSON and ALL
 * Binary frames are raw PTY output bytes (even if the first byte is `0x00`),
 * completely eliminating NUL-prefix collisions and UTF-8 split corruption.
 *
 * In legacy mode (`protocolV2: false`), NUL-prefixed binary/text frames carry
 * JSON control payloads while other frames are output.
 */
export function classifyPtyFrame(
  data: unknown,
  decode: (bytes: Uint8Array) => string,
  options?: { readonly protocolV2?: boolean },
): PtyFrame {
  const protocolV2 = options?.protocolV2 === true

  if (data instanceof ArrayBuffer) {
    const bytes = new Uint8Array(data)
    if (bytes.length === 0) return { type: "ignore" }
    if (!protocolV2 && bytes[0] === 0) return parseControlJson(decode(bytes.subarray(1)))
    return { type: "output", data: bytes, bytes: bytes.length }
  }

  if (ArrayBuffer.isView(data)) {
    const bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
    if (bytes.length === 0) return { type: "ignore" }
    if (!protocolV2 && bytes[0] === 0) return parseControlJson(decode(bytes.subarray(1)))
    return { type: "output", data: bytes, bytes: bytes.length }
  }

  const text = typeof data === "string" ? data : ""
  if (!text) return { type: "ignore" }

  if (protocolV2) {
    return parseControlJson(text)
  }

  const marker = text.indexOf("\u0000")
  if (marker !== -1) return parseControlJson(text.slice(marker + 1))

  return { type: "output-text", text, bytes: encoder.encode(text).byteLength }
}
