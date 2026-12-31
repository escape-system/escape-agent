/**
 * Centralized browser persistence keys for Escape Agent.
 * Reads transparently fall back to legacy `opencode.*` / `oc.*` keys so users
 * upgrading from earlier builds keep their saved preferences.
 */
export const PERSISTENCE_KEYS = {
  language: "escape.global.dat:language",
  boxesDetailLevel: "escape.settings.boxes.detailLevel",
  boxesProjectID: "escape.settings.boxes.projectID",
  subagentTreeCollapsed: "escape.session.subagent-tree.v4.collapsed",
  closedTabsModifier: "escape.dev.closedTabsModifier",
  closedTabsSwap: "escape.dev.closedTabsSwap",
} as const

export const LEGACY_PERSISTENCE_KEYS = {
  language: "opencode.global.dat:language",
  boxesDetailLevel: "oc.settings.boxes.detailLevel",
  boxesProjectID: "oc.settings.boxes.projectID",
  subagentTreeCollapsed: "opencode.session.subagent-tree.v4.collapsed",
  subagentTreeCollapsedV3: "opencode.session.subagent-tree.v3.collapsed",
  closedTabsModifier: "opencode.dev.closedTabsModifier",
  closedTabsSwap: "opencode.dev.closedTabsSwap",
} as const

export const STORAGE_NAMES = {
  global: "opencode.global.dat",
  window: "opencode.window",
  prefix: "opencode.",
  broadcastPrefix: "opencode.persist:",
} as const

/** Reads a value from `key`, falling back to `legacyKey` without throwing when storage is unavailable. */
export function readWithLegacyFallback(
  storage: Pick<Storage, "getItem"> | undefined,
  key: string,
  legacyKey?: string,
): string | null {
  if (!storage) return null
  try {
    const current = storage.getItem(key)
    if (current !== null) return current
    if (legacyKey) return storage.getItem(legacyKey)
    return null
  } catch {
    return null
  }
}

/** Writes a string key safely, ignoring storage quota or sandbox errors. */
export function writePersistedKey(
  storage: Pick<Storage, "setItem"> | undefined,
  key: string,
  value: string,
): void {
  if (!storage) return
  try {
    storage.setItem(key, value)
  } catch {
    // Ignore storage unavailability.
  }
}

/** Removes a key (and optional legacy alias) safely. */
export function removePersistedKey(
  storage: Pick<Storage, "removeItem"> | undefined,
  key: string,
  legacyKey?: string,
): void {
  if (!storage) return
  try {
    storage.removeItem(key)
    if (legacyKey) storage.removeItem(legacyKey)
  } catch {
    // Ignore storage unavailability.
  }
}
