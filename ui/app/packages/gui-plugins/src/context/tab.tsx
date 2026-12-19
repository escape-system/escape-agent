import { createMemo, createSignal, on, onCleanup, onMount, For, Show } from "solid-js"
import type { JSX } from "solid-js"
import { checksum } from "@escape/util/encode"
import { Icon } from "@escape/ui/icon"
import { Button } from "@escape/ui/button"
import { Accordion } from "@escape/ui/accordion"
import { ProgressCircle } from "@escape/ui/progress-circle"
import { StickyAccordionHeader } from "@escape/ui/sticky-accordion-header"
import { Tooltip } from "@escape/ui/tooltip"
import { showToast } from "@escape/ui/toast"
import { useI18n } from "@escape/ui/context/i18n"
import { File } from "@escape/session-ui/file"
import { Markdown } from "@escape/session-ui/markdown"
import type { SessionMessageInfo } from "@escape/client/promise"
import { lastAssistantWithUsage } from "@escape/client/solid"
import { createKeyed, usePlugin, type MountedSession } from "@escape/plugin/gui"
import {
  buildContextBreakdown,
  formatCompactTokens,
  formatSharePercent,
  type ContextCategorySlice,
  type ContextTimelinePoint,
  type TreemapTile,
} from "./breakdown"
import { catalogModel, syncCatalog } from "./catalog"
import { fetchSessionExport, sessionExportFilename } from "./export"
import { createSessionContextFormatter } from "./format"
import "./tab.css"

type TimelineMode = "added" | "total" | "cache"

function Stat(props: { label: string; value: JSX.Element }) {
  return (
    <div class="flex flex-col gap-1">
      <div class="text-12-regular text-text-weak">{props.label}</div>
      <div class="text-12-medium text-text-strong">{props.value}</div>
    </div>
  )
}

function RawMessageContent(props: { message: SessionMessageInfo; onRendered: () => void }) {
  const file = createMemo(() => {
    const contents = JSON.stringify(props.message, null, 2)

    return {
      name: `${props.message.type}-${props.message.id}.json`,
      contents,
      cacheKey: checksum(contents),
    }
  })

  return (
    <File
      mode="text"
      file={file()}
      overflow="wrap"
      class="select-text"
      onRendered={() => requestAnimationFrame(props.onRendered)}
    />
  )
}

function RawMessage(props: {
  message: SessionMessageInfo
  onRendered: () => void
  time: (value: number | undefined) => string
}) {
  return (
    <Accordion.Item value={props.message.id}>
      <StickyAccordionHeader>
        <Accordion.Trigger>
          <div class="flex items-center justify-between gap-2 w-full">
            <div class="min-w-0 truncate">
              {props.message.type} <span class="text-text-base">• {props.message.id}</span>
            </div>
            <div class="flex items-center gap-3">
              <div class="shrink-0 text-12-regular text-text-weak">{props.time(props.message.time.created)}</div>
              <Icon name="chevron-grabber-vertical" size="small" class="shrink-0 text-text-weak" />
            </div>
          </div>
        </Accordion.Trigger>
      </StickyAccordionHeader>
      <Accordion.Content class="bg-background-base">
        <div class="p-3">
          <RawMessageContent message={props.message} onRendered={props.onRendered} />
        </div>
      </Accordion.Content>
    </Accordion.Item>
  )
}

function BreakdownRow(props: { item: ContextCategorySlice; maxTokens: number; label: string }) {
  const barPct = createMemo(() => {
    if (props.maxTokens <= 0 || props.item.tokens <= 0) return 0
    return Math.min(100, Math.max(2, (props.item.tokens / props.maxTokens) * 100))
  })

  return (
    <div class="flex items-center gap-2.5 py-1.5 px-1 rounded-md hover:bg-surface-base/60 transition-colors">
      <Icon name={props.item.icon} size="small" class="shrink-0 text-text-weak" />
      <span class="min-w-0 flex-1 truncate text-12-medium text-text-strong">{props.label}</span>
      <div class="w-16 shrink-0 @[26rem]:w-28">
        <div class="ctx-row-track">
          <div
            class="ctx-row-fill"
            style={{
              width: `${barPct()}%`,
              background: props.item.color,
            }}
          />
        </div>
      </div>
      <span class="w-12 shrink-0 text-right text-12-medium text-text-strong">
        {formatCompactTokens(props.item.tokens)}
      </span>
      <span class="w-11 shrink-0 text-right text-12-regular text-text-weak">
        {formatSharePercent(props.item.percent)}
      </span>
    </div>
  )
}

function TreemapBlock(props: { tile: TreemapTile; label: string }) {
  const isLarge = createMemo(() => props.tile.w >= 26 && props.tile.h >= 50)
  const isMedium = createMemo(() => !isLarge() && props.tile.w >= 16 && props.tile.h >= 34)
  const tooltip = createMemo(
    () => `${props.label} · ${formatCompactTokens(props.tile.tokens)} (${formatSharePercent(props.tile.percent)})`,
  )

  return (
    <div
      class="ctx-tile"
      style={{
        left: `${props.tile.x}%`,
        top: `${props.tile.y}%`,
        width: `${props.tile.w}%`,
        height: `${props.tile.h}%`,
      }}
    >
      <Tooltip placement="top" value={tooltip()}>
        <div
          class="ctx-tile-inner"
          classList={{ "ctx-tile-compact": !isLarge() && !isMedium() }}
          style={{
            background: props.tile.bg,
            "border-color": props.tile.border,
          }}
        >
          <Show
            when={isLarge() || isMedium()}
            fallback={<Icon name={props.tile.icon} size="small" style={{ color: props.tile.color }} />}
          >
            <div class="flex items-center gap-1.5 min-w-0">
              <Icon name={props.tile.icon} size="small" class="shrink-0" style={{ color: props.tile.color }} />
              <span class="truncate text-12-medium text-text-strong">{props.label}</span>
            </div>
            <Show
              when={isLarge()}
              fallback={
                <span class="text-12-regular text-text-base">{formatSharePercent(props.tile.percent)}</span>
              }
            >
              <div class="flex items-baseline gap-1.5 min-w-0">
                <span class="text-14-medium text-text-strong">{formatSharePercent(props.tile.percent)}</span>
                <span class="text-12-regular text-text-weak">{formatCompactTokens(props.tile.tokens)}</span>
              </div>
            </Show>
          </Show>
        </div>
      </Tooltip>
    </div>
  )
}

function TimelineChart(props: {
  points: readonly ContextTimelinePoint[]
  mode: TimelineMode
  peakAdded: number
  lastIndex: number
  lastTotal: number
  peakLabel: string
}) {
  const maxVal = createMemo(() => {
    let max = 0
    for (const p of props.points) {
      const val = props.mode === "added" ? p.added : props.mode === "total" ? p.total : p.cacheRead
      if (val > max) max = val
    }
    return max > 0 ? max : 1
  })

  const firstTotal = createMemo(() => props.points[0]?.total ?? 0)

  return (
    <div class="flex flex-col gap-1.5">
      <div class="ctx-chart-surface">
        <For each={props.points}>
          {(point) => {
            const val = () =>
              props.mode === "added" ? point.added : props.mode === "total" ? point.total : point.cacheRead
            const heightPct = () => Math.max(6, Math.min(100, (val() / maxVal()) * 100))
            const barColor = () => (props.mode === "cache" ? "#7986cb" : point.color)
            const tip = () => {
              const cache = point.cacheHitPct !== null ? ` · ${point.cacheHitPct.toFixed(1)}%` : ""
              return `#${point.index} · ${formatCompactTokens(val())}${cache}`
            }
            return (
              <Tooltip placement="top" value={tip()} class="flex-1 min-w-[2px] h-full flex items-end">
                <div
                  class="ctx-chart-bar w-full"
                  style={{
                    height: `${heightPct()}%`,
                    background: barColor(),
                    opacity: val() > 0 ? 0.92 : 0.25,
                  }}
                />
              </Tooltip>
            )
          }}
        </For>
      </div>
      <div class="flex items-center justify-between text-11-regular text-text-weak">
        <span>{`#1 · ${formatCompactTokens(firstTotal())}`}</span>
        <span>{props.peakLabel}</span>
        <span>{`#${props.lastIndex} · ${formatCompactTokens(props.lastTotal)}`}</span>
      </div>
    </div>
  )
}

const emptyMessages: SessionMessageInfo[] = []

export default function SessionContextTab(props: { session: MountedSession }) {
  const ctx = usePlugin()
  const layout = ctx.layout
  const system = ctx.system
  const i18n = useI18n()
  const data = () => props.session.server.data
  syncCatalog(() => props.session)

  const [showRaw, setShowRaw] = createSignal(false)
  const [timelineMode, setTimelineMode] = createSignal<TimelineMode>("added")

  const info = createMemo(() => (props.session.id ? data().session.get(props.session.id) : undefined))

  const messages = createMemo(
    () => {
      const id = props.session.id

      if (!id) return emptyMessages

      return data().session.message.list(id)
    },
    emptyMessages,
    { equals: same },
  )

  const usd = createMemo(
    () =>
      new Intl.NumberFormat(i18n.locale(), {
        style: "currency",
        currency: "USD",
      }),
  )

  // Same step as the header: prefer the live per-step usage from `session.usage.updated`; the
  // percentage is measured against the window minus the compaction buffer.
  const context = createMemo(() => {
    const step = props.session.id ? data().session.lastStep(props.session.id) : undefined
    const message = step ? undefined : lastAssistantWithUsage(messages(), info()?.revert?.messageID)

    if (!step && !message) return
    const ref = message?.model ?? info()?.model ?? messages().findLast((item) => item.type === "assistant")?.model
    const entry = ref ? catalogModel(props.session, ref) : undefined
    const tokens = step?.tokens ?? message!.tokens

    const total = tokens.input + tokens.output + tokens.reasoning + tokens.cache.read + tokens.cache.write
    const limit = entry?.model?.limit.context
    const ceiling = limit ? Math.max(1, limit - Math.max(limit * 0.15, 16000)) : undefined

    return {
      message,
      tokens,
      providerLabel: entry?.provider.name ?? ref?.providerID ?? "—",
      modelLabel: entry?.model?.name ?? ref?.id ?? "—",
      limit,
      input: tokens.input,
      total,
      usage: ceiling ? Math.min(100, Math.round((total / ceiling) * 100)) : null,
    }
  })

  const breakdown = createMemo(() =>
    buildContextBreakdown({
      messages: messages(),
      tokens: context()?.tokens,
      limit: context()?.limit,
    }),
  )

  const formatter = createMemo(() => createSessionContextFormatter(i18n.locale()))

  // A root session's cost includes its subagent sessions, as in the TUI.
  const cost = createMemo(() => usd().format(props.session.id ? data().session.cost(props.session.id) : 0))

  const counts = createMemo(() => {
    const all = messages()
    const user = all.reduce((count, message) => count + (message.type === "user" ? 1 : 0), 0)
    const assistant = all.reduce((count, message) => count + (message.type === "assistant" ? 1 : 0), 0)

    return {
      all: all.length,
      user,
      assistant,
    }
  })

  const systemPrompt = createMemo(() => {
    const system = messages().findLast((message) => message.type === "system")?.text

    if (!system) return
    const trimmed = system.trim()

    if (!trimmed) return

    return trimmed
  })

  const providerLabel = createMemo(() => context()?.providerLabel ?? "—")
  const modelLabel = createMemo(() => context()?.modelLabel ?? "—")

  const stats = [
    { label: "stats.session", value: () => info()?.title ?? (props.session.id || "—") },
    { label: "stats.messages", value: () => counts().all.toLocaleString(i18n.locale()) },
    { label: "stats.provider", value: providerLabel },
    { label: "stats.model", value: modelLabel },
    { label: "stats.limit", value: () => formatter().number(context()?.limit) },
    { label: "stats.totalTokens", value: () => formatter().number(context()?.total) },
    { label: "stats.usage", value: () => formatter().percent(context()?.usage) },
    { label: "stats.inputTokens", value: () => formatter().number(context()?.input) },
    { label: "stats.outputTokens", value: () => formatter().number(context()?.tokens.output) },
    { label: "stats.reasoningTokens", value: () => formatter().number(context()?.tokens.reasoning) },
    {
      label: "stats.cacheTokens",
      value: () =>
        `${formatter().number(context()?.tokens.cache.read)} / ${formatter().number(context()?.tokens.cache.write)}`,
    },
    { label: "stats.userMessages", value: () => counts().user.toLocaleString(i18n.locale()) },
    { label: "stats.assistantMessages", value: () => counts().assistant.toLocaleString(i18n.locale()) },
    { label: "stats.totalCost", value: cost },
    { label: "stats.sessionCreated", value: () => formatter().time(info()?.time.created) },
    { label: "stats.lastActivity", value: () => formatter().time(context()?.message?.time.created) },
  ] satisfies { label: string; value: () => JSX.Element }[]

  const exportSession = async () => {
    const sessionID = props.session.id

    if (!sessionID) return

    try {
      const exported = await fetchSessionExport({
        sessionID,
        api: props.session.server.client,
      })

      const filename = sessionExportFilename(exported.info)

      if (!(await system.save({ name: filename, content: JSON.stringify(exported, null, 2) }))) return
      showToast({
        variant: "success",
        // Solid resolves JSX accessors under the toast's render owner, not this imperative call site.
        icon: () => <Icon name="circle-check" />,
        title: ctx.t("export.success.title"),
        description: ctx.t("export.success.description", { filename }),
      })
    } catch (err) {
      showToast({
        variant: "error",
        title: ctx.t("export.failed.title"),
        description: err instanceof Error ? err.message : ctx.t("export.failed.description"),
      })
    }
  }

  let scroll: HTMLDivElement | undefined
  let frame: number | undefined
  let pending: { x: number; y: number } | undefined

  const restoreScroll = () => {
    const el = scroll

    if (!el) return

    const s = layout.scroll.get(props.session, "context")

    if (!s) return

    if (el.scrollTop !== s.y) el.scrollTop = s.y

    if (el.scrollLeft !== s.x) el.scrollLeft = s.x
  }

  const handleScroll = (event: Event & { currentTarget: HTMLDivElement }) => {
    pending = {
      x: event.currentTarget.scrollLeft,
      y: event.currentTarget.scrollTop,
    }

    if (frame !== undefined) return

    frame = requestAnimationFrame(() => {
      frame = undefined

      const next = pending
      pending = undefined

      if (!next) return

      layout.scroll.set(props.session, "context", next)
    })
  }

  // Restores the stored scroll a frame after the messages change; on mount the viewport ref restores it.
  createKeyed(
    createMemo(on(messages, (list) => list, { defer: true })),
    () => void requestAnimationFrame(restoreScroll),
  )

  onCleanup(() => {
    if (frame === undefined) return
    cancelAnimationFrame(frame)
  })

  const maxRowTokens = createMemo(() => {
    const list = breakdown().categories
    return list.reduce((max, item) => (item.tokens > max ? item.tokens : max), 0)
  })

  const barScale = createMemo(() => {
    const b = breakdown()
    return b.limit && b.limit > 0 ? b.limit : b.total > 0 ? b.total : 1
  })

  const modeTabs: { id: TimelineMode; key: string }[] = [
    { id: "added", key: "timeline.added" },
    { id: "total", key: "timeline.total" },
    { id: "cache", key: "timeline.cache" },
  ]

  return (
    <div
      class="@container ctx-panel h-full overflow-y-auto"
      data-scrollable
      ref={(el) => {
        scroll = el
        // The ref runs before the content renders into the element.
        onMount(restoreScroll)
      }}
      onScroll={handleScroll}
    >
      <div data-slot="session-usage-content" class="px-4 pt-4 pb-6 flex flex-col gap-5 md:px-5 md:pb-8">
        {/* Top summary header */}
        <div class="flex flex-col gap-2.5">
          <div class="flex items-center gap-2 min-w-0">
            <ProgressCircle
              appearance="indicator"
              size={18}
              strokeWidth={2.2}
              percentage={breakdown().usagePct ?? 0}
              style={{
                "--progress-circle-background": "var(--v2-background-bg-layer-04)",
                "--progress-circle-background-overlay": "var(--v2-overlay-simple-overlay-pressed, transparent)",
                "--progress-circle-progress": "var(--v2-icon-icon-base, var(--icon-base))",
              }}
            />
            <span class="text-14-medium text-text-strong shrink-0">
              {breakdown().usagePct !== null ? `${breakdown().usagePct}%` : "—"}
            </span>
            <span class="text-12-regular text-text-weak truncate">
              · {formatCompactTokens(breakdown().total)}
              <Show when={breakdown().limit}>
                {(limit) => ` / ${formatCompactTokens(limit())}`}
              </Show>
              <Show when={breakdown().cacheHitPct !== null}>
                {` · ${ctx.t("summary.cacheHit", { percent: `${breakdown().cacheHitPct!.toFixed(2)}%` })}`}
              </Show>
            </span>
            <div class="ml-auto flex items-center gap-1 shrink-0">
              <Button
                size="small"
                variant="ghost"
                class="px-2 text-12-regular text-text-weak hover:text-text-strong"
                onClick={() => setShowRaw((prev) => !prev)}
              >
                {ctx.t(showRaw() ? "view.visual" : "view.raw")}
              </Button>
              <Tooltip placement="bottom" value={ctx.t("export.session")}>
                <Button
                  size="small"
                  variant="ghost"
                  class="px-1.5 text-text-weak hover:text-text-strong"
                  aria-label={ctx.t("export.session")}
                  onClick={exportSession}
                >
                  <Icon name="download" size="small" />
                </Button>
              </Tooltip>
            </div>
          </div>

          <div class="ctx-bar-track">
            <For each={breakdown().categories.filter((c) => c.tokens > 0)}>
              {(seg) => (
                <div
                  class="ctx-bar-seg"
                  style={{
                    width: `${Math.max(0.5, (seg.tokens / barScale()) * 100)}%`,
                    background: seg.color,
                  }}
                />
              )}
            </For>
            <Show when={breakdown().triggerPct}>
              {(pct) => <div class="ctx-bar-tick" style={{ left: `${pct()}%` }} />}
            </Show>
          </div>
        </div>

        <Show
          when={!showRaw()}
          fallback={
            <div class="flex flex-col gap-6">
              <div class="grid grid-cols-1 @[32rem]:grid-cols-2 gap-4">
                <For each={stats}>{(stat) => <Stat label={ctx.t(stat.label)} value={stat.value()} />}</For>
              </div>

              <Show when={systemPrompt()}>
                {(prompt) => (
                  <div class="flex flex-col gap-2">
                    <div class="text-12-regular text-text-weak">{ctx.t("systemPrompt.title")}</div>
                    <div class="border border-v2-border-border-base rounded-md bg-surface-base px-3 py-2">
                      <Markdown text={prompt()} class="text-12-regular" />
                    </div>
                  </div>
                )}
              </Show>

              <div class="flex flex-col gap-2">
                <div class="text-12-regular text-text-weak">{ctx.t("rawMessages.title")}</div>
                <Accordion multiple>
                  <For each={messages()}>
                    {(message) => <RawMessage message={message} onRendered={restoreScroll} time={formatter().time} />}
                  </For>
                </Accordion>
              </div>
            </div>
          }
        >
          {/* Context used treemap */}
          <div class="flex flex-col gap-2">
            <div class="text-12-medium text-text-weak">{ctx.t("treemap.title")}</div>
            <Show
              when={breakdown().treemap.length > 0}
              fallback={
                <div class="flex h-24 items-center justify-center rounded-lg border border-v2-border-border-weak text-12-regular text-text-weak">
                  {ctx.t("treemap.empty")}
                </div>
              }
            >
              <div class="ctx-treemap">
                <For each={breakdown().treemap}>
                  {(tile) => <TreemapBlock tile={tile} label={ctx.t(tile.labelKey)} />}
                </For>
              </div>
            </Show>
          </div>

          {/* Added over time chart */}
          <Show when={breakdown().timeline.length > 0}>
            <div class="flex flex-col gap-2">
              <div class="flex items-center justify-between gap-2">
                <span class="text-12-medium text-text-weak">{ctx.t("timeline.title")}</span>
                <div class="flex items-center gap-2">
                  <For each={modeTabs}>
                    {(tab) => (
                      <button
                        type="button"
                        class="text-12-regular transition-colors cursor-pointer"
                        classList={{
                          "text-text-strong font-medium": timelineMode() === tab.id,
                          "text-text-weak hover:text-text-base": timelineMode() !== tab.id,
                        }}
                        onClick={() => setTimelineMode(tab.id)}
                      >
                        {ctx.t(tab.key)}
                      </button>
                    )}
                  </For>
                </div>
              </div>
              <TimelineChart
                points={breakdown().timeline}
                mode={timelineMode()}
                peakAdded={breakdown().peakAdded}
                lastIndex={breakdown().lastIndex}
                lastTotal={breakdown().lastTotal}
                peakLabel={ctx.t("timeline.peak", { value: formatCompactTokens(breakdown().peakAdded) })}
              />
            </div>
          </Show>

          {/* Session breakdown */}
          <div class="flex flex-col gap-1">
            <div class="flex items-center justify-between pb-1 border-b border-v2-border-border-weak">
              <span class="text-12-medium text-text-weak">{ctx.t("section.session")}</span>
              <span class="text-12-regular text-text-weak">
                {formatCompactTokens(breakdown().sessionSubtotal)}
              </span>
            </div>
            <div class="flex flex-col pt-1">
              <For each={breakdown().sessionRows}>
                {(row) => (
                  <BreakdownRow item={row} maxTokens={maxRowTokens()} label={ctx.t(row.labelKey)} />
                )}
              </For>
            </div>
          </div>

          {/* Setup & rules breakdown */}
          <div class="flex flex-col gap-1">
            <div class="flex items-center justify-between pb-1 border-b border-v2-border-border-weak">
              <span class="text-12-medium text-text-weak">{ctx.t("section.setup")}</span>
              <span class="text-12-regular text-text-weak">
                {formatCompactTokens(breakdown().setupSubtotal)}
              </span>
            </div>
            <div class="flex flex-col pt-1">
              <For each={breakdown().setupRows}>
                {(row) => (
                  <BreakdownRow item={row} maxTokens={maxRowTokens()} label={ctx.t(row.labelKey)} />
                )}
              </For>
            </div>
          </div>
        </Show>
      </div>
    </div>
  )
}

function same<T>(a: readonly T[] | undefined, b: readonly T[] | undefined) {
  if (a === b) return true

  if (!a || !b) return false

  if (a.length !== b.length) return false

  return a.every((x, i) => x === b[i])
}
