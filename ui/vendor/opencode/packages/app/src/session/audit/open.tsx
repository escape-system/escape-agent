import type { JSX } from "solid-js"

/** Minimal dialog surface needed to show a lazily loaded dialog. */
export type SessionAuditDialogHandle = {
  show: (element: () => JSX.Element) => void
}

/**
 * Opens the Session Audit dialog from the session menu/tab. The dialog module
 * is imported on demand so the session screen pays nothing until diagnostics
 * are requested (same lazy pattern as the fork dialog).
 */
export async function openSessionAuditDialog(
  dialog: SessionAuditDialogHandle,
  sessionID: string,
): Promise<void> {
  if (!sessionID) return
  const { DialogSessionAudit } = await import("@/session/audit/audit-dialog")
  dialog.show(() => <DialogSessionAudit sessionID={sessionID} />)
}
