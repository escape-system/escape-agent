const encoder = new TextEncoder()

/** Maximum buffered bytes before dropping oldest pending writes during extreme stalls. */
export const DEFAULT_MAX_QUEUED_BYTES = 4 * 1024 * 1024

export type TerminalChunk = string | Uint8Array

/**
 * Coalescing byte writer for the terminal emulator.
 *
 * Keeps binary chunks as raw `Uint8Array` (avoiding UTF-8 -> UTF-16 -> UTF-8
 * round-trips and cross-chunk replacement characters), bounds memory usage
 * under sustained high-throughput output (e.g. `btop` in a background tab),
 * and supports synchronous draining on teardown or reconnect reset.
 */
export function terminalWriter(
  write: (data: Uint8Array, done?: VoidFunction) => void,
  schedule: (flush: VoidFunction) => void = (cb) => requestAnimationFrame(cb),
  maxQueuedBytes: number = DEFAULT_MAX_QUEUED_BYTES,
) {
  let chunks: Uint8Array[] = []
  let queuedBytes = 0
  let waits: VoidFunction[] | undefined
  let scheduled = false
  let writing = false

  const settle = () => {
    if (scheduled || writing || chunks.length > 0) return
    const list = waits
    if (!list?.length) return
    waits = undefined
    for (const fn of list) fn()
  }

  const drainChunks = (): Uint8Array => {
    if (chunks.length === 1) {
      const only = chunks[0]!
      chunks = []
      queuedBytes = 0
      return only
    }
    const merged = new Uint8Array(queuedBytes)
    let offset = 0
    for (const chunk of chunks) {
      merged.set(chunk, offset)
      offset += chunk.byteLength
    }
    chunks = []
    queuedBytes = 0
    return merged
  }

  const run = () => {
    if (writing) return
    scheduled = false
    if (chunks.length === 0) {
      settle()
      return
    }
    const merged = drainChunks()
    writing = true
    write(merged, () => {
      writing = false
      if (chunks.length > 0) {
        if (!scheduled) {
          scheduled = true
          schedule(run)
        }
        return
      }
      settle()
    })
  }

  const push = (data: TerminalChunk) => {
    const bytes = typeof data === "string" ? encoder.encode(data) : data
    if (bytes.byteLength === 0) return

    chunks.push(bytes)
    queuedBytes += bytes.byteLength

    // Bound memory if the renderer is stalled/backgrounded for a long time.
    while (queuedBytes > maxQueuedBytes && chunks.length > 1) {
      const dropped = chunks.shift()!
      queuedBytes -= dropped.byteLength
    }

    if (scheduled || writing) return
    scheduled = true
    schedule(run)
  }

  const flush = (done?: VoidFunction) => {
    if (!scheduled && !writing && chunks.length === 0) {
      done?.()
      return
    }
    if (done) {
      if (waits) waits.push(done)
      else waits = [done]
    }
    run()
  }

  const reset = () => {
    chunks = []
    queuedBytes = 0
    scheduled = false
    writing = false
    waits = undefined
  }

  return { push, flush, reset }
}
