import { Badge } from "@opencode/ui/badge"
import { Button } from "@opencode/ui/button"
import { TextInput } from "@opencode/ui/text-input"
import { For, Show, createSignal } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import type {
  AcpSessionSummary,
  PendingPermissionSnapshot,
  PendingQuestionSnapshot,
} from "./acp-api"

export function AntigravityAcpPendingPanel(props: {
  sessions: AcpSessionSummary[]
  permissions: PendingPermissionSnapshot[]
  questions: PendingQuestionSnapshot[]
  busy: boolean
  onReplyPermission: (requestId: string, optionId?: string) => void
  onReplyQuestion: (requestId: string, answers?: Record<string, string[]>) => void
  onCloseSession: (sessionId: string) => void
}) {
  const language = useLanguage()
  const [drafts, setDrafts] = createSignal<Record<string, Record<string, string>>>({})

  const updateAnswer = (requestId: string, qid: string, val: string) => {
    setDrafts((prev) => ({
      ...prev,
      [requestId]: { ...(prev[requestId] ?? {}), [qid]: val },
    }))
  }

  return (
    <Show when={props.permissions.length > 0 || props.questions.length > 0 || props.sessions.length > 0}>
      <div class="flex flex-col gap-2 border-t border-v2-border-border-base pt-3">
        <For each={props.permissions}>
          {(perm) => (
            <div class="flex flex-col gap-2 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <span class="text-12-medium text-v2-text-text-base">{perm.title ?? perm.toolCallId}</span>
                <Show when={perm.kind}>
                  {(k) => <Badge variant="subtle">{k()}</Badge>}
                </Show>
              </div>
              <Show when={perm.command}>
                {(cmd) => (
                  <pre class="overflow-x-auto whitespace-pre-wrap break-all rounded bg-v2-background-bg-base p-2 font-mono text-11-regular text-v2-text-text-base">
                    {cmd()}
                  </pre>
                )}
              </Show>
              <For each={perm.options.filter((o) => o.securityWarning)}>
                {(opt) => (
                  <div class="text-11-regular text-v2-state-fg-danger">{opt.securityWarning}</div>
                )}
              </For>
              <div class="flex flex-wrap gap-2">
                <For each={perm.options}>
                  {(opt) => (
                    <Button
                      size="small"
                      variant={opt.kind.startsWith("allow") ? "submit" : "outline"}
                      disabled={props.busy}
                      onClick={() => props.onReplyPermission(perm.requestId, opt.optionId)}
                    >
                      {opt.name}
                    </Button>
                  )}
                </For>
                <Button
                  size="small"
                  variant="ghost-muted"
                  disabled={props.busy}
                  onClick={() => props.onReplyPermission(perm.requestId, undefined)}
                >
                  {language.t("ui.common.dismiss")}
                </Button>
              </div>
            </div>
          )}
        </For>

        <For each={props.questions}>
          {(qReq) => (
            <div class="flex flex-col gap-2 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 p-3">
              <Show when={qReq.message}>
                {(msg) => <div class="text-12-medium text-v2-text-text-base">{msg()}</div>}
              </Show>
              <For each={qReq.questions}>
                {(q) => (
                  <div class="flex flex-col gap-1">
                    <span class="text-12-regular text-v2-text-text-base">
                      {q.header}: {q.question}
                    </span>
                    <div class="flex flex-wrap gap-1.5">
                      <For each={q.options}>
                        {(opt) => (
                          <Button
                            size="small"
                            variant={drafts()[qReq.requestId]?.[q.id] === opt.value ? "submit" : "outline"}
                            onClick={() => updateAnswer(qReq.requestId, q.id, opt.value)}
                          >
                            {opt.label}
                          </Button>
                        )}
                      </For>
                    </div>
                    <Show when={q.allow_custom_answer || q.options.length === 0}>
                      <TextInput
                        value={drafts()[qReq.requestId]?.[q.id] ?? ""}
                        placeholder={q.question}
                        onInput={(e) => updateAnswer(qReq.requestId, q.id, e.currentTarget.value)}
                      />
                    </Show>
                  </div>
                )}
              </For>
              <div class="flex flex-wrap gap-2">
                <Button
                  size="small"
                  variant="submit"
                  disabled={props.busy}
                  onClick={() => {
                    const entry = drafts()[qReq.requestId] ?? {}
                    const mapped: Record<string, string[]> = {}
                    for (const [k, v] of Object.entries(entry)) {
                      if (v.trim()) mapped[k] = [v.trim()]
                    }
                    props.onReplyQuestion(qReq.requestId, mapped)
                  }}
                >
                  {language.t("ui.common.submit")}
                </Button>
                <Button
                  size="small"
                  variant="ghost-muted"
                  disabled={props.busy}
                  onClick={() => props.onReplyQuestion(qReq.requestId, undefined)}
                >
                  {language.t("ui.common.dismiss")}
                </Button>
              </div>
            </div>
          )}
        </For>

        <Show when={props.sessions.length > 0}>
          <div class="flex flex-wrap items-center gap-2 text-11-regular text-v2-text-text-muted">
            <span>
              {language.t("settings.providers.acp.sessions", { count: props.sessions.length })}
            </span>
            <For each={props.sessions}>
              {(ses) => (
                <Button
                  size="small"
                  variant="ghost-muted"
                  disabled={props.busy}
                  onClick={() => props.onCloseSession(ses.sessionId)}
                >
                  {ses.broken ? `${ses.sessionId} (broken)` : ses.sessionId} ×
                </Button>
              )}
            </For>
          </div>
        </Show>
      </div>
    </Show>
  )
}
