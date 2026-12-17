import { createMemo, createSignal, onCleanup, onMount, Show } from "solid-js"
import { useDialog } from "@opencode/ui/context/dialog"
import { Dialog, DialogBody, DialogFooter, DialogHeader, DialogTitleGroup } from "@opencode/ui/dialog"
import { useLanguage } from "@/runtime/i18n/language"
import { usePlatform } from "@/runtime/platform/platform"
import { useServerSDK } from "@/runtime/server/client"
import { formatEpochMs } from "./audit-format"
import { SessionAuditReportView } from "./audit-sections"
import { fetchSessionAudit, type AuditScope, type SessionAuditReport } from "./audit-wire"
import "./audit-dialog.css"

type AuditDialogState =
  | { kind: "loading" }
  | { kind: "report"; report: SessionAuditReport }
  | { kind: "unavailable"; reason: string }
  | { kind: "error"; message: string; status?: number }

const buttonClass =
  "h-7 shrink-0 rounded-[6px] border border-v2-border-border-base px-2.5 text-12-regular text-v2-text-text-base transition-colors hover:bg-v2-overlay-simple-overlay-hover disabled:pointer-events-none disabled:opacity-50"

/**
 * Session Audit diagnostics dialog (`docs/34-mission-runtime.md` §6.3,
 * `docs/13-ui.md`). It fetches `GET /api/session/{sid}/audit?scope=tree` when
 * opened and on an explicit Refresh click, and renders loading, unavailable,
 * error and report states deterministically. It keeps no global store.
 */
export function DialogSessionAudit(props: { sessionID: string; scope?: AuditScope }) {
  const language = useLanguage()
  const sdk = useServerSDK()
  const platform = usePlatform()
  const dialog = useDialog()
  const [state, setState] = createSignal<AuditDialogState>({ kind: "loading" })

  let sequence = 0
  let controller: AbortController | undefined

  const load = () => {
    controller?.abort()
    const abort = new AbortController()
    controller = abort
    const current = ++sequence
    setState({ kind: "loading" })
    void fetchSessionAudit({
      url: sdk.url,
      password: sdk.http.password,
      sessionID: props.sessionID,
      scope: props.scope ?? "tree",
      fetch: platform.fetch ?? globalThis.fetch,
      signal: abort.signal,
    }).then((result) => {
      if (abort.signal.aborted || current !== sequence) return
      if (result.kind === "ok") {
        setState({ kind: "report", report: result.report })
        return
      }
      if (result.kind === "unavailable") {
        setState({ kind: "unavailable", reason: result.reason })
        return
      }
      setState({
        kind: "error",
        message: result.message,
        ...(result.status !== undefined ? { status: result.status } : {}),
      })
    })
  }

  onMount(load)
  onCleanup(() => {
    sequence += 1
    controller?.abort()
  })

  const report = createMemo(() => {
    const current = state()
    return current.kind === "report" ? current.report : undefined
  })
  const unavailable = createMemo(() => {
    const current = state()
    return current.kind === "unavailable" ? current : undefined
  })
  const failure = createMemo(() => {
    const current = state()
    return current.kind === "error" ? current : undefined
  })
  const loading = createMemo(() => state().kind === "loading")

  const description = () => {
    const current = report()
    return current
      ? language.t("session.audit.meta", { scope: current.scope, time: formatEpochMs(current.generated) })
      : language.t("session.audit.description")
  }

  return (
    <Dialog containerClass="session-audit-dialog" class="session-audit-dialog-content">
      <DialogHeader>
        <DialogTitleGroup title={language.t("session.audit.title")} description={description()} />
      </DialogHeader>
      <DialogBody class="session-audit-body">
        <div aria-busy={loading()} class="flex min-h-0 flex-col gap-3">
          <Show when={loading()}>
            <div
              data-testid="session-audit-loading"
              role="status"
              class="flex min-h-[120px] items-center justify-center gap-2 text-12-regular text-v2-text-text-muted"
            >
              <span class="session-audit-spinner" aria-hidden="true" />
              {language.t("session.audit.loading")}
            </div>
          </Show>
          <Show when={unavailable()}>
            {(current) => (
              <div
                data-testid="session-audit-unavailable"
                role="alert"
                class="flex flex-col gap-1 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3"
              >
                <div class="text-12-medium text-v2-text-text-base">
                  {language.t("session.audit.unavailable.title")}
                </div>
                <Show when={current().reason}>
                  {(reason) => (
                    <div class="break-words text-12-regular text-v2-text-text-muted" dir="auto">
                      {reason()}
                    </div>
                  )}
                </Show>
                <div class="text-11-regular text-v2-text-text-faint">
                  {language.t("session.audit.unavailable.description")}
                </div>
              </div>
            )}
          </Show>
          <Show when={failure()}>
            {(current) => (
              <div
                data-testid="session-audit-error"
                role="alert"
                class="flex flex-col gap-1 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3"
              >
                <div class="text-12-medium text-v2-state-fg-danger">
                  {language.t("session.audit.error.title")}
                </div>
                <div class="break-words text-12-regular text-v2-text-text-muted" dir="auto">
                  {current().message}
                </div>
                <Show when={current().status !== undefined}>
                  <div data-testid="session-audit-error-status" class="text-11-regular text-v2-text-text-faint">
                    {language.t("session.audit.error.status", { status: String(current().status) })}
                  </div>
                </Show>
                <div class="pt-1">
                  <button type="button" data-testid="session-audit-retry" class={buttonClass} onClick={load}>
                    {language.t("session.audit.retry")}
                  </button>
                </div>
              </div>
            )}
          </Show>
          <Show when={report()}>
            {(current) => <SessionAuditReportView report={current()} />}
          </Show>
        </div>
      </DialogBody>
      <DialogFooter>
        <div class="flex w-full items-center justify-between gap-2">
          <span class="min-w-0 truncate font-mono text-[11px] text-v2-text-text-faint" dir="auto">
            {props.sessionID}
          </span>
          <div class="flex shrink-0 items-center gap-2">
            <button
              type="button"
              data-testid="session-audit-refresh"
              class={buttonClass}
              disabled={loading()}
              onClick={load}
            >
              {loading() ? language.t("session.audit.refreshing") : language.t("session.audit.refresh")}
            </button>
            <button
              type="button"
              data-testid="session-audit-close"
              class={buttonClass}
              onClick={() => dialog.close()}
            >
              {language.t("session.audit.close")}
            </button>
          </div>
        </div>
      </DialogFooter>
    </Dialog>
  )
}

