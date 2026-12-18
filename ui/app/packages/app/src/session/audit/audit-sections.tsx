import { For, Show, type JSX } from "solid-js"
import { useLanguage } from "@/runtime/i18n/language"
import { countEntries, formatBytes, formatDurationMs, formatEpochMs, sortedKeys } from "./audit-format"
import type {
  AuditWarning,
  BackgroundAudit,
  JobAudit,
  ObserverAudit,
  PolicyAudit,
  ResourceAudit,
  SessionAuditReport,
  UnverifiedAudit,
  UsageAudit,
  VerificationRecentAudit,
  VerifyAudit,
} from "./audit-wire"

/** Deterministic rendering of a `SessionAuditReport`; every section always renders. */
export function SessionAuditReportView(props: { report: SessionAuditReport }) {
  const language = useLanguage()
  return (
    <div data-testid="session-audit-report" class="flex flex-col gap-3">
      <div data-testid="session-audit-meta" class="text-11-regular text-v2-text-text-faint">
        {language.t("session.audit.meta", {
          scope: props.report.scope,
          time: formatEpochMs(props.report.generated),
        })}{" "}
        · {language.t("session.audit.sessionID", { sessionID: props.report.sessionID })}
      </div>
      <Show when={props.report.warnings.length > 0}>
        <AuditWarnings warnings={props.report.warnings} />
      </Show>
      <PolicySection policy={props.report.policy} />
      <VerifySection verify={props.report.verify} />
      <BackgroundSection background={props.report.background} />
      <ObserverSection observer={props.report.observer} />
      <JobsSection jobs={props.report.jobs} />
      <UsageSection usage={props.report.usage} />
      <ResourcesSection resources={props.report.resources} />
    </div>
  )
}

function AuditWarnings(props: { warnings: AuditWarning[] }) {
  const language = useLanguage()
  return (
    <section
      data-testid="session-audit-warnings"
      role="alert"
      aria-label={language.t("session.audit.warnings.title")}
      class="flex flex-col gap-1.5 rounded-md border border-v2-border-border-base bg-v2-background-bg-layer-01 p-2.5"
    >
      <h2 class="text-12-medium text-v2-text-text-base">{language.t("session.audit.warnings.title")}</h2>
      <ul class="flex flex-col gap-1">
        <For each={props.warnings}>
          {(warning) => (
            <li
              data-testid="session-audit-warning"
              data-code={warning.code}
              data-severity={warning.severity}
              class="session-audit-warning flex items-start gap-2 rounded border px-2 py-1.5 text-12-regular"
              classList={{
                "text-v2-state-fg-danger": warning.severity === "critical",
                "text-v2-state-fg-warning": warning.severity !== "critical",
              }}
            >
              <span class="shrink-0 rounded bg-v2-surface-surface-muted px-1.5 py-0.5 font-mono text-[11px] font-medium">
                {language.t(
                  warning.severity === "critical"
                    ? "session.audit.severity.critical"
                    : "session.audit.severity.warn",
                )}
              </span>
              <span class="shrink-0 font-mono text-[11px] font-medium">{warning.code}</span>
              <span class="min-w-0 flex-1 break-words text-v2-text-text-base" dir="auto">
                {warning.message}
              </span>
              <Show when={warning.count !== undefined}>
                <span data-testid="session-audit-warning-count" class="shrink-0 font-mono text-[11px] tabular-nums">
                  ×{warning.count ?? 0}
                </span>
              </Show>
            </li>
          )}
        </For>
      </ul>
    </section>
  )
}

function AuditSection(props: { testID: string; title: string; subtitle?: string; children: JSX.Element }) {
  return (
    <section
      data-testid={props.testID}
      class="flex flex-col gap-2 rounded-md border border-v2-border-border-base bg-v2-background-bg-base p-2.5"
    >
      <header class="flex items-baseline justify-between gap-2">
        <h2 class="text-12-medium text-v2-text-text-base">{props.title}</h2>
        <Show when={props.subtitle}>
          {(subtitle) => (
            <span class="shrink-0 font-mono text-[11px] tabular-nums text-v2-text-text-faint">{subtitle()}</span>
          )}
        </Show>
      </header>
      {props.children}
    </section>
  )
}

function Stats(props: { children: JSX.Element }) {
  return <div class="grid grid-cols-2 gap-x-4 gap-y-2 sm:grid-cols-4">{props.children}</div>
}

function Stat(props: { testID: string; label: string; value: string }) {
  return (
    <div class="flex min-w-0 flex-col gap-0.5">
      <span class="text-11-regular text-v2-text-text-faint">{props.label}</span>
      <span
        data-testid={props.testID}
        class="break-words font-mono text-[12px] tabular-nums text-v2-text-text-base"
      >
        {props.value}
      </span>
    </div>
  )
}

function Subheading(props: { children: JSX.Element }) {
  return (
    <h3 class="text-[11px] font-medium uppercase tracking-wide text-v2-text-text-faint">{props.children}</h3>
  )
}

function Empty() {
  const language = useLanguage()
  return <div class="text-11-regular text-v2-text-text-faint">{language.t("session.audit.none")}</div>
}

function PolicySection(props: { policy: PolicyAudit }) {
  const language = useLanguage()
  const reasons = () => countEntries(props.policy.byReason)
  return (
    <AuditSection
      testID="session-audit-policy"
      title={language.t("session.audit.policy.title")}
      subtitle={String(props.policy.denials)}
    >
      <Stats>
        <Stat
          testID="session-audit-policy-denials"
          label={language.t("session.audit.policy.denials")}
          value={String(props.policy.denials)}
        />
      </Stats>
      <Subheading>{language.t("session.audit.policy.byReason")}</Subheading>
      <Show when={reasons().length > 0} fallback={<Empty />}>
        <ul data-testid="session-audit-policy-by-reason" class="flex flex-col gap-1">
          <For each={reasons()}>
            {([code, value]) => (
              <li data-testid="session-audit-policy-reason" class="flex items-center justify-between gap-2 text-12-regular">
                <span class="min-w-0 break-all font-mono text-[11px] text-v2-text-text-base">{code}</span>
                <span class="shrink-0 font-mono text-[11px] tabular-nums text-v2-text-text-muted">{value}</span>
              </li>
            )}
          </For>
        </ul>
      </Show>
      <Subheading>{language.t("session.audit.policy.recent")}</Subheading>
      <Show when={props.policy.recent.length > 0} fallback={<Empty />}>
        <ul data-testid="session-audit-policy-recent" class="flex flex-col gap-2">
          <For each={props.policy.recent}>
            {(row) => (
              <li
                data-testid="session-audit-policy-row"
                class="flex flex-col gap-0.5 border-t border-v2-border-border-base pt-1.5 first:border-t-0 first:pt-0"
              >
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="font-mono text-[11px] font-medium text-v2-state-fg-warning">{row.reasonCode}</span>
                  <span class="font-mono text-[11px] text-v2-text-text-muted">{row.action}</span>
                  <Show when={row.tool}>
                    {(tool) => (
                      <span class="rounded bg-v2-surface-surface-muted px-1.5 py-0.5 font-mono text-[11px] text-v2-text-text-base">
                        {tool()}
                      </span>
                    )}
                  </Show>
                  <span class="ms-auto shrink-0 font-mono text-[11px] text-v2-text-text-faint">
                    {formatEpochMs(row.created)}
                  </span>
                </div>
                <div class="break-all text-12-regular text-v2-text-text-base" dir="auto">
                  {row.resource}
                </div>
                <Show when={row.alternative}>
                  {(alternative) => (
                    <div
                      data-testid="session-audit-alternative"
                      class="flex flex-wrap gap-x-2 gap-y-0.5 text-11-regular text-v2-text-text-muted"
                    >
                      <span class="font-medium text-v2-text-text-base">
                        {language.t("session.audit.policy.alternative")}:
                      </span>
                      <Show when={alternative().kind}>
                        {(kind) => (
                          <span>
                            {language.t("session.audit.policy.alternative.kind")}: {kind()}
                          </span>
                        )}
                      </Show>
                      <Show when={alternative().description}>
                        {(description) => <span dir="auto">{description()}</span>}
                      </Show>
                      <Show when={alternative().tool}>
                        {(tool) => (
                          <span>
                            {language.t("session.audit.policy.alternative.tool")}: {tool()}
                          </span>
                        )}
                      </Show>
                      <Show when={alternative().agent}>
                        {(agent) => (
                          <span>
                            {language.t("session.audit.policy.alternative.agent")}: {agent()}
                          </span>
                        )}
                      </Show>
                    </div>
                  )}
                </Show>
              </li>
            )}
          </For>
        </ul>
      </Show>
    </AuditSection>
  )
}

function VerificationRow(props: { record: VerificationRecentAudit; testID?: string }) {
  const language = useLanguage()
  return (
    <div
      data-testid={props.testID ?? "session-audit-verify-row"}
      class="flex flex-col gap-0.5 rounded bg-v2-background-bg-layer-01 px-2 py-1 text-11-regular"
    >
      <div class="flex flex-wrap items-center gap-1.5">
        <span class="font-mono text-[11px] font-medium text-v2-text-text-base">{props.record.status}</span>
        <Show when={props.record.recipeID}>
          {(recipe) => (
            <span class="font-mono text-[11px] text-v2-text-text-muted">
              {language.t("session.audit.verify.recipe")}: {recipe()}
            </span>
          )}
        </Show>
        <Show when={props.record.exitCode !== undefined}>
          <span class="font-mono text-[11px] text-v2-text-text-muted">
            {language.t("session.audit.verify.exitCode")}: {props.record.exitCode ?? 0}
          </span>
        </Show>
        <Show when={props.record.durationMs !== undefined}>
          <span class="font-mono text-[11px] text-v2-text-text-muted">
            {language.t("session.audit.verify.duration")}: {formatDurationMs(props.record.durationMs)}
          </span>
        </Show>
        <span class="ms-auto shrink-0 font-mono text-[11px] text-v2-text-text-faint">
          {formatEpochMs(props.record.created)}
        </span>
      </div>
      <div class="break-all font-mono text-[11px] text-v2-text-text-base" dir="auto">
        {props.record.command}
      </div>
      <div class="flex flex-wrap gap-x-2 text-v2-text-text-faint">
        <Show when={props.record.id}>
          {(id) => <span class="break-all font-mono text-[11px]">{id()}</span>}
        </Show>
        <Show when={props.record.repoRoot}>
          {(root) => <span class="break-all font-mono text-[11px]">{root()}</span>}
        </Show>
        <Show when={props.record.snapshotHash}>
          {(snapshot) => <span class="break-all font-mono text-[11px]">{snapshot()}</span>}
        </Show>
      </div>
    </div>
  )
}

function UnverifiedRow(props: { repo: UnverifiedAudit }) {
  const language = useLanguage()
  return (
    <li
      data-testid="session-audit-unverified-repo"
      class="flex flex-col gap-1 border-t border-v2-border-border-base pt-1.5 first:border-t-0 first:pt-0"
    >
      <div class="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-11-regular">
        <span class="break-all font-mono text-[11px] text-v2-text-text-base">
          {language.t("session.audit.verify.repoRoot")}: {props.repo.repoRoot}
        </span>
        <span class="break-all font-mono text-[11px] text-v2-text-text-faint">
          {language.t("session.audit.verify.snapshot")}: {props.repo.snapshotHash}
        </span>
      </div>
      <div class="text-11-regular text-v2-text-text-muted">
        <span>
          {language.t("session.audit.verify.files")}: {props.repo.files.length}
        </span>
        <Show when={props.repo.files.length > 0}>
          <span
            data-testid="session-audit-unverified-files"
            class="ms-2 break-all font-mono text-[11px] text-v2-text-text-base"
          >
            {props.repo.files.join(", ")}
          </span>
        </Show>
      </div>
      <Show when={props.repo.failedVerifications}>
        {(failed) => (
          <div data-testid="session-audit-unverified-failed" class="flex flex-col gap-1">
            <span class="text-11-regular text-v2-state-fg-danger">
              {language.t("session.audit.verify.failed")}: {failed().length}
            </span>
            <For each={failed()}>
              {(record) => <VerificationRow record={record} testID="session-audit-unverified-failed-row" />}
            </For>
          </div>
        )}
      </Show>
    </li>
  )
}

function VerifySection(props: { verify: VerifyAudit }) {
  const language = useLanguage()
  return (
    <AuditSection
      testID="session-audit-verify"
      title={language.t("session.audit.verify.title")}
      subtitle={String(props.verify.unverified.length)}
    >
      <Stats>
        <Stat
          testID="session-audit-verify-nudges"
          label={language.t("session.audit.verify.nudges")}
          value={String(props.verify.nudges)}
        />
        <Stat
          testID="session-audit-verify-loops"
          label={language.t("session.audit.verify.loops")}
          value={String(props.verify.loops)}
        />
      </Stats>
      <Subheading>{language.t("session.audit.verify.unverified")}</Subheading>
      <Show when={props.verify.unverified.length > 0} fallback={<Empty />}>
        <ul data-testid="session-audit-unverified" class="flex flex-col gap-2">
          <For each={props.verify.unverified}>{(repo) => <UnverifiedRow repo={repo} />}</For>
        </ul>
      </Show>
      <Subheading>{language.t("session.audit.verify.recent")}</Subheading>
      <Show when={props.verify.recent.length > 0} fallback={<Empty />}>
        <ul data-testid="session-audit-verify-recent" class="flex flex-col gap-1">
          <For each={props.verify.recent}>{(record) => <VerificationRow record={record} />}</For>
        </ul>
      </Show>
    </AuditSection>
  )
}

function BackgroundSection(props: { background: BackgroundAudit }) {
  const language = useLanguage()
  return (
    <AuditSection testID="session-audit-background" title={language.t("session.audit.background.title")}>
      <Stats>
        <Stat
          testID="session-audit-background-requests"
          label={language.t("session.audit.background.requests")}
          value={String(props.background.requests)}
        />
        <Stat
          testID="session-audit-background-noop"
          label={language.t("session.audit.background.noop")}
          value={String(props.background.noopRequests)}
        />
        <Stat
          testID="session-audit-background-detached"
          label={language.t("session.audit.background.detached")}
          value={String(props.background.detachedWaits)}
        />
        <Stat
          testID="session-audit-background-foreground"
          label={language.t("session.audit.background.foreground")}
          value={String(props.background.foregroundWaits)}
        />
      </Stats>
    </AuditSection>
  )
}

function ObserverSection(props: { observer: ObserverAudit }) {
  const language = useLanguage()
  const repairs = () => [
    {
      key: "notify",
      label: language.t("session.audit.observer.repair.notify"),
      value: props.observer.repairs.notify,
    },
    {
      key: "steer",
      label: language.t("session.audit.observer.repair.steer"),
      value: props.observer.repairs.steer,
    },
    {
      key: "requeue",
      label: language.t("session.audit.observer.repair.requeue"),
      value: props.observer.repairs.requeue,
    },
    {
      key: "checkpoint",
      label: language.t("session.audit.observer.repair.checkpoint"),
      value: props.observer.repairs.checkpoint,
    },
    {
      key: "cancelTool",
      label: language.t("session.audit.observer.repair.cancelTool"),
      value: props.observer.repairs.cancelTool,
    },
    {
      key: "restartSubagent",
      label: language.t("session.audit.observer.repair.restartSubagent"),
      value: props.observer.repairs.restartSubagent,
    },
    {
      key: "interrupt",
      label: language.t("session.audit.observer.repair.interrupt"),
      value: props.observer.repairs.interrupt,
    },
  ]
  return (
    <AuditSection testID="session-audit-observer" title={language.t("session.audit.observer.title")}>
      <Stats>
        <Stat
          testID="session-audit-observer-cancellations"
          label={language.t("session.audit.observer.cancellations")}
          value={String(props.observer.cancellations)}
        />
        <Stat
          testID="session-audit-observer-checkpoints"
          label={language.t("session.audit.observer.checkpoints")}
          value={String(props.observer.checkpoints)}
        />
      </Stats>
      <Subheading>{language.t("session.audit.observer.repairs")}</Subheading>
      <div class="grid grid-cols-2 gap-x-4 gap-y-2 sm:grid-cols-4">
        <For each={repairs()}>
          {(repair) => <Stat testID={`session-audit-repair-${repair.key}`} label={repair.label} value={String(repair.value)} />}
        </For>
      </div>
    </AuditSection>
  )
}

function JobsSection(props: { jobs: JobAudit }) {
  const language = useLanguage()
  return (
    <AuditSection testID="session-audit-jobs" title={language.t("session.audit.jobs.title")}>
      <Stats>
        <Stat
          testID="session-audit-jobs-queued"
          label={language.t("session.audit.jobs.queued")}
          value={String(props.jobs.queued)}
        />
        <Stat
          testID="session-audit-jobs-running"
          label={language.t("session.audit.jobs.running")}
          value={String(props.jobs.running)}
        />
        <Stat
          testID="session-audit-jobs-failed"
          label={language.t("session.audit.jobs.failed")}
          value={String(props.jobs.failed)}
        />
        <Stat
          testID="session-audit-jobs-succeeded"
          label={language.t("session.audit.jobs.succeeded")}
          value={String(props.jobs.succeeded)}
        />
      </Stats>
      <Subheading>{language.t("session.audit.jobs.lockWait")}</Subheading>
      <Stats>
        <Stat
          testID="session-audit-jobs-lock-total"
          label={language.t("session.audit.jobs.total")}
          value={formatDurationMs(props.jobs.lockWaitMs.total)}
        />
        <Stat
          testID="session-audit-jobs-lock-max"
          label={language.t("session.audit.jobs.max")}
          value={formatDurationMs(props.jobs.lockWaitMs.max)}
        />
        <Stat
          testID="session-audit-jobs-lock-p95"
          label={language.t("session.audit.jobs.p95")}
          value={formatDurationMs(props.jobs.lockWaitMs.p95)}
        />
      </Stats>
      <Subheading>{language.t("session.audit.jobs.longestWait")}</Subheading>
      <Show when={props.jobs.longestWait} fallback={<div data-testid="session-audit-jobs-longest"><Empty /></div>}>
        {(longest) => (
          <div data-testid="session-audit-jobs-longest" class="flex flex-wrap items-center gap-x-3 gap-y-1 text-11-regular">
            <span class="break-all font-mono text-[11px] text-v2-text-text-base">
              {language.t("session.audit.jobs.jobID")}: {longest().jobID}
            </span>
            <span class="font-mono text-[11px] text-v2-text-text-muted">
              {language.t("session.audit.jobs.lane")}: {longest().lane}
            </span>
            <span class="font-mono text-[11px] text-v2-text-text-muted">
              {language.t("session.audit.jobs.waited")}: {formatDurationMs(longest().waitedMs)}
            </span>
          </div>
        )}
      </Show>
    </AuditSection>
  )
}

function UsageSection(props: { usage: UsageAudit }) {
  const language = useLanguage()
  const sessions = () => sortedKeys(props.usage.steps.perSession)
  const tokenSessions = () => sortedKeys(props.usage.tokens.bySession)
  return (
    <AuditSection testID="session-audit-usage" title={language.t("session.audit.usage.title")}>
      <Subheading>{language.t("session.audit.usage.steps")}</Subheading>
      <Stats>
        <Stat
          testID="session-audit-usage-steps-total"
          label={language.t("session.audit.usage.total")}
          value={String(props.usage.steps.total)}
        />
        <Stat
          testID="session-audit-usage-extensions"
          label={language.t("session.audit.usage.extensions")}
          value={String(props.usage.steps.extensions)}
        />
        <Stat
          testID="session-audit-usage-limit-hits"
          label={language.t("session.audit.usage.limitHits")}
          value={String(props.usage.steps.limitHits)}
        />
      </Stats>
      <Subheading>{language.t("session.audit.usage.perSession")}</Subheading>
      <Show when={sessions().length > 0} fallback={<Empty />}>
        <ul data-testid="session-audit-usage-per-session" class="flex flex-col gap-1">
          <For each={sessions()}>
            {(sessionID) => (
              <li data-testid="session-audit-usage-session" class="flex items-center justify-between gap-2 text-11-regular">
                <span class="min-w-0 break-all font-mono text-[11px] text-v2-text-text-base">{sessionID}</span>
                <span class="shrink-0 font-mono text-[11px] tabular-nums text-v2-text-text-muted">
                  {props.usage.steps.perSession[sessionID] ?? 0}
                </span>
              </li>
            )}
          </For>
        </ul>
      </Show>
      <Subheading>{language.t("session.audit.usage.tokens")}</Subheading>
      <Stats>
        <Stat
          testID="session-audit-usage-tokens-input"
          label={language.t("session.audit.usage.input")}
          value={String(props.usage.tokens.input)}
        />
        <Stat
          testID="session-audit-usage-tokens-output"
          label={language.t("session.audit.usage.output")}
          value={String(props.usage.tokens.output)}
        />
      </Stats>
      <Subheading>{language.t("session.audit.usage.bySession")}</Subheading>
      <Show when={tokenSessions().length > 0} fallback={<Empty />}>
        <ul data-testid="session-audit-usage-tokens-by-session" class="flex flex-col gap-1">
          <For each={tokenSessions()}>
            {(sessionID) => {
              const tokens = () => props.usage.tokens.bySession[sessionID]
              return (
                <li data-testid="session-audit-token-session" class="flex items-center justify-between gap-2 text-11-regular">
                  <span class="min-w-0 break-all font-mono text-[11px] text-v2-text-text-base">{sessionID}</span>
                  <span class="shrink-0 font-mono text-[11px] tabular-nums text-v2-text-text-muted">
                    {language.t("session.audit.usage.input")}: {tokens()?.input ?? 0} ·{" "}
                    {language.t("session.audit.usage.output")}: {tokens()?.output ?? 0}
                  </span>
                </li>
              )
            }}
          </For>
        </ul>
      </Show>
      <Subheading>{language.t("session.audit.usage.context")}</Subheading>
      <Stats>
        <Stat
          testID="session-audit-usage-compactions"
          label={language.t("session.audit.usage.compactions")}
          value={String(props.usage.context.compactions)}
        />
        <Stat
          testID="session-audit-usage-peak-tokens"
          label={language.t("session.audit.usage.peakTokens")}
          value={String(props.usage.context.peakTokens)}
        />
      </Stats>
    </AuditSection>
  )
}

function ResourcesSection(props: { resources: ResourceAudit }) {
  const language = useLanguage()
  const disk = () =>
    props.resources.diskFreeBytes === undefined
      ? language.t("session.audit.unknown")
      : formatBytes(props.resources.diskFreeBytes)
  const ram = () =>
    props.resources.ramAvailableBytes === undefined
      ? language.t("session.audit.unknown")
      : formatBytes(props.resources.ramAvailableBytes)
  const dirs = () => [...(props.resources.activeTargetDirs ?? [])].sort()
  return (
    <AuditSection testID="session-audit-resources" title={language.t("session.audit.resources.title")}>
      <Stats>
        <Stat testID="session-audit-resources-disk" label={language.t("session.audit.resources.diskFree")} value={disk()} />
        <Stat
          testID="session-audit-resources-ram"
          label={language.t("session.audit.resources.ramAvailable")}
          value={ram()}
        />
      </Stats>
      <Subheading>{language.t("session.audit.resources.activeTargetDirs")}</Subheading>
      <Show when={dirs().length > 0} fallback={<Empty />}>
        <ul data-testid="session-audit-resources-target-dirs" class="flex flex-col gap-1">
          <For each={dirs()}>
            {(dir) => (
              <li class="break-all font-mono text-[11px] text-v2-text-text-base" dir="auto">
                {dir}
              </li>
            )}
          </For>
        </ul>
      </Show>
    </AuditSection>
  )
}
