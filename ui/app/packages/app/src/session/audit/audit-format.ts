/**
 * Deterministic formatting helpers for the Session Audit dialog.
 *
 * They avoid locale-dependent APIs (`toLocaleString`, `Intl`) so the rendered
 * report is byte-for-byte identical across machines and test runs.
 */

const BYTE_UNITS = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"] as const

/** Formats a byte count with binary units (`1024` base), or `—` when unavailable. */
export function formatBytes(bytes: number | undefined): string {
  if (bytes === undefined || !Number.isFinite(bytes) || bytes < 0) return "—"
  if (bytes < 1024) return `${Math.trunc(bytes)} B`

  let scaled = bytes
  let unit = 0
  while (scaled >= 1024 && unit < BYTE_UNITS.length - 1) {
    scaled /= 1024
    unit += 1
  }

  let rounded = Math.round(scaled * 10) / 10
  if (rounded >= 1024 && unit < BYTE_UNITS.length - 1) {
    scaled /= 1024
    unit += 1
    rounded = Math.round(scaled * 10) / 10
  }
  return `${rounded % 1 === 0 ? rounded.toFixed(0) : rounded.toFixed(1)} ${BYTE_UNITS[unit]}`
}

function trimDecimal(value: number, digits: number): string {
  const text = value.toFixed(digits)
  return text.includes(".") ? text.replace(/0+$/, "").replace(/\.$/, "") : text
}

/** Formats a millisecond duration compactly (`250ms`, `1.5s`, `1m 30s`, `2h 5m`). */
export function formatDurationMs(ms: number | undefined): string {
  if (ms === undefined || !Number.isFinite(ms) || ms < 0) return "—"
  if (ms < 1000) return `${Math.round(ms)}ms`

  const seconds = ms / 1000
  if (seconds < 60) return `${trimDecimal(seconds, 2)}s`

  if (seconds < 3600) {
    const minutes = Math.floor(seconds / 60)
    const remainder = Math.round(seconds - minutes * 60)
    if (remainder === 0) return `${minutes}m`
    if (remainder === 60) return `${minutes + 1}m`
    return `${minutes}m ${remainder}s`
  }

  const hours = Math.floor(seconds / 3600)
  const remainder = Math.round((seconds - hours * 3600) / 60)
  if (remainder === 0) return `${hours}h`
  if (remainder === 60) return `${hours + 1}h`
  return `${hours}h ${remainder}m`
}

/** Formats epoch milliseconds as a UTC ISO-8601 timestamp (`2026-01-01T00:00:00Z`). */
export function formatEpochMs(ms: number | undefined): string {
  if (ms === undefined || !Number.isFinite(ms)) return "—"
  const date = new Date(ms)
  if (Number.isNaN(date.getTime())) return "—"
  const iso = date.toISOString()
  return iso.endsWith(".000Z") ? `${iso.slice(0, -5)}Z` : iso
}

/** Sorts `{ code: count }` entries for deterministic rendering: count desc, then key asc. */
export function countEntries(record: Record<string, number>): Array<[string, number]> {
  return Object.entries(record).sort((a, b) => b[1] - a[1] || compareText(a[0], b[0]))
}

/** Sorts map keys ascending by UTF-16 code units, independent of locale. */
export function sortedKeys(record: Record<string, unknown>): string[] {
  return Object.keys(record).sort(compareText)
}

function compareText(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0
}
