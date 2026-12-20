import { createMemo, createSignal, createUniqueId, on, onCleanup, onMount, For, Show } from "solid-js"
import type { JSX } from "solid-js"
import { checksum } from "@escape/util/encode"
import { Icon } from "@escape/ui/icon"
import { Accordion } from "@escape/ui/accordion"
import { Popover } from "@escape/ui/popover"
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
  CONTEXT_SMALL_KEY,
  binTimelinePoints,
  buildContextBreakdown,
  categoryMeta,
  formatBytes,
  formatCompactTokens,
  formatSharePercent,
  type ContextCategoryId,
  type ContextCategorySlice,
  type ContextTimelinePoint,
  type TreemapTile,
} from "./breakdown"
import { catalogModel, syncCatalog } from "./catalog"
import {
  SESSION_EXPORT_MODES,
  fetchSessionExport,
  formatSessionExport,
  sessionExportFilename,
  type SessionExportMode,
} from "./export"
import { createSessionContextFormatter } from "./format"
import "./tab.css"

type TimelineMode = "added" | "total" | "cache"
type FocusKey = ContextCategoryId | typeof CONTEXT_SMALL_KEY | null

function focusMatches(
  focus: FocusKey,
  catID: ContextCategoryId,
  smallSet: ReadonlySet<ContextCategoryId>,
): boolean {
  if (!focus) return false
  if (focus === CONTEXT_SMALL_KEY) return smallSet.has(catID)
  return focus === catID
}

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

function TreemapBlock(props: {
  tile: TreemapTile
  label: string
  prefix: string
  selected: FocusKey
  focus: FocusKey
  smallSet: ReadonlySet<ContextCategoryId>
  onHover: (key: FocusKey) => void
  onSelect: (key: FocusKey) => void
}) {
  const targetKey = (): FocusKey =>
    props.tile.isSmall ? CONTEXT_SMALL_KEY : props.tile.isOther ? "unattributed" : props.tile.id
  const isPinned = () => {
    const sel = props.selected
    if (!sel) return false
    if (props.tile.isSmall) return sel === CONTEXT_SMALL_KEY || props.smallSet.has(sel as ContextCategoryId)
    return sel === targetKey()
  }
  const isFocused = () => {
    const foc = props.focus
    if (!foc) return false
    if (props.tile.isSmall) return foc === CONTEXT_SMALL_KEY || props.smallSet.has(foc as ContextCategoryId)
    return foc === targetKey()
  }
  const isDim = () => props.focus !== null && !isFocused()

  const isLarge = () => props.tile.w >= 26 && props.tile.h >= 54
  const isMedium = () => !isLarge() && props.tile.w >= 14 && props.tile.h >= 40
  const isTallIcon = () => !isLarge() && !isMedium() && props.tile.w >= 10 && props.tile.h >= 56
  const showCompactIcon = () => props.tile.w >= 4.5 && props.tile.h >= 20

  const tooltip = () =>
    `${props.label} · ${props.prefix}${formatCompactTokens(props.tile.tokens)} (${props.prefix}${formatSharePercent(props.tile.percent)})`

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
      <Tooltip placement="top" value={tooltip()} class="block h-full w-full">
        <button
          type="button"
          class="block h-full w-full border-0 bg-transparent p-0 text-left cursor-pointer"
          aria-label={props.label}
          aria-pressed={isPinned()}
          onMouseEnter={() => props.onHover(targetKey())}
          onMouseLeave={() => props.onHover(null)}
          onClick={() => props.onSelect(targetKey())}
        >
          <div
            class="ctx-tile-inner"
            classList={{
              "ctx-tile-sheen": !props.tile.isOther,
              "ctx-tile-hatch": Boolean(props.tile.isOther),
              "ctx-tile-compact": !isLarge() && !isMedium(),
              "ctx-tile-tight": isMedium(),
              "is-focused": isFocused(),
              "is-pinned": isPinned(),
              "is-dim": isDim(),
            }}
            style={{
              background: props.tile.bg,
              "border-color": props.tile.border,
            }}
          >
            <Show when={isLarge()}>
              <div class="flex items-center gap-[5px] min-w-0">
                <Icon
                  name={props.tile.icon}
                  size="small"
                  class="shrink-0"
                  style={{ color: props.tile.isOther ? "var(--v2-text-text-muted)" : props.tile.iconColor }}
                />
                <span class="ctx-tile-label truncate">{props.label}</span>
              </div>
              <div class="flex items-baseline gap-[5px] min-w-0">
                <span class="ctx-tile-pct-lg">{`${props.prefix}${formatSharePercent(props.tile.percent)}`}</span>
                <span class="ctx-tile-tok truncate">{`${props.prefix}${formatCompactTokens(props.tile.tokens)}`}</span>
              </div>
            </Show>
            <Show when={isMedium()}>
              <div class="flex items-center gap-[4px] min-w-0">
                <Icon
                  name={props.tile.icon}
                  size="small"
                  class="shrink-0"
                  style={{ color: props.tile.isOther ? "var(--v2-text-text-muted)" : props.tile.iconColor }}
                />
                <span class="ctx-tile-label truncate">{props.label}</span>
              </div>
              <span class="ctx-tile-pct-sm">{`${props.prefix}${formatSharePercent(props.tile.percent)}`}</span>
            </Show>
            <Show when={isTallIcon()}>
              <div class="flex h-full w-full flex-col items-start justify-between p-[2px]">
                <Icon
                  name={props.tile.icon}
                  size="small"
                  class="shrink-0"
                  style={{ color: props.tile.isOther ? "var(--v2-text-text-muted)" : props.tile.iconColor }}
                />
                <span class="ctx-tile-pct-sm">{`${props.prefix}${formatSharePercent(props.tile.percent)}`}</span>
              </div>
            </Show>
            <Show when={!isLarge() && !isMedium() && !isTallIcon() && showCompactIcon()}>
              <Icon
                name={props.tile.icon}
                size="small"
                class="shrink-0"
                style={{ color: props.tile.isOther ? "var(--v2-text-text-muted)" : props.tile.iconColor }}
              />
            </Show>
          </div>
        </button>
      </Tooltip>
    </div>
  )
}

function TotalCurve(props: {
  points: readonly ContextTimelinePoint[]
  limit: number | undefined
  trigger: number | undefined
}) {
  const gradID = `ctx-total-fill-${createUniqueId()}`
  const geometry = createMemo(() => {
    const pts = props.points
    if (pts.length === 0) return { line: "", area: "", triggerY: null as number | null }
    const maxY = Math.max(
      1,
      props.limit ?? 0,
      ...pts.map((p) => p.total),
    )
    const w = 100
    const h = 40
    const coords = pts.map((p, idx) => {
      const x = pts.length === 1 ? w : (idx / (pts.length - 1)) * w
      const y = h - (Math.min(maxY, p.total) / maxY) * (h - 4) - 2
      return { x, y }
    })
    const line = coords.map((c, idx) => `${idx === 0 ? "M" : "L"}${c.x.toFixed(2)},${c.y.toFixed(2)}`).join(" ")
    const area = `${line} L${coords[coords.length - 1].x.toFixed(2)},${h} L${coords[0].x.toFixed(2)},${h} Z`
    const triggerY =
      props.trigger && props.trigger > 0 && props.trigger < maxY
        ? h - (props.trigger / maxY) * (h - 4) - 2
        : null
    return { line, area, triggerY }
  })

  return (
    <svg class="h-full w-full overflow-visible" viewBox="0 0 100 40" preserveAspectRatio="none" aria-hidden="true">
      <defs>
        <linearGradient id={gradID} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stop-color="#7eaec4" stop-opacity="0.32" />
          <stop offset="100%" stop-color="#7eaec4" stop-opacity="0.02" />
        </linearGradient>
      </defs>
      <Show when={geometry().triggerY !== null}>
        <line
          x1="0"
          y1={geometry().triggerY!}
          x2="100"
          y2={geometry().triggerY!}
          stroke="var(--v2-text-text-faint, #848896)"
          stroke-opacity="0.55"
          stroke-width="0.6"
          stroke-dasharray="2 2"
        />
      </Show>
      <Show when={geometry().area}>
        <path d={geometry().area} fill={`url(#${gradID})`} />
        <path
          d={geometry().line}
          fill="none"
          stroke="#9dc6d8"
          stroke-width="1.2"
          vector-effect="non-scaling-stroke"
        />
      </Show>
    </svg>
  )
}

function TimelineCard(props: {
  points: readonly ContextTimelinePoint[]
  smallSet: ReadonlySet<ContextCategoryId>
  mode: TimelineMode
  focus: FocusKey
  limit: number | undefined
  trigger: number | undefined
  firstIndex: number
  firstTotal: number
  lastIndex: number
  lastTotal: number
  peakAdded: number
  cacheHitPct: number | null
  lastCachePct: number | null
  cacheMissCount: number
  peakLabel: string
  compactLabel: string
  lastPctLabel: string
  missLabel: string
}) {
  const bins = createMemo(() => binTimelinePoints(props.points, props.smallSet, 44))
  const midCacheLabel = () => {
    const pct = props.cacheHitPct !== null ? `${props.cacheHitPct.toFixed(1)}%` : "—"
    return props.cacheMissCount > 0 ? `${pct} · ${props.missLabel}` : pct
  }

  return (
    <div class="ctx-time-card">
      <div class="ctx-chart-surface">
        <Show when={props.mode === "total"}>
          <TotalCurve points={props.points} limit={props.limit} trigger={props.trigger} />
        </Show>
        <Show when={props.mode === "added"}>
          <For each={bins()}>
            {(bin) => {
              const isHi = () => {
                if (!props.focus) return false
                if (props.focus === CONTEXT_SMALL_KEY) return bin.hasSmall
                return bin.categories.has(props.focus) || bin.category === props.focus
              }
              const isDim = () => props.focus !== null && !isHi()
              const bg = () => {
                if (bin.added <= 0) return "var(--v2-background-bg-layer-03, rgba(255,255,255,0.1))"
                if (isHi()) return "var(--v2-text-text-strong, #ececf1)"
                return categoryMeta(bin.category).color
              }
              const opacity = () => {
                if (bin.added <= 0) return 0.35
                if (isDim()) return 0.28
                if (isHi() || bin.isPeak) return 0.96
                return 0.82
              }
              return (
                <Tooltip placement="top" value={`#${bin.index} · +${formatCompactTokens(bin.added)}`} class="ctx-chart-slot">
                  <div
                    class="ctx-chart-bar"
                    style={{
                      height: `${bin.added > 0 ? bin.heightPct : 3}%`,
                      background: bg(),
                      opacity: opacity(),
                    }}
                  />
                </Tooltip>
              )
            }}
          </For>
        </Show>
        <Show when={props.mode === "cache"}>
          <For each={bins()}>
            {(bin) => {
              const isMiss = () => bin.hadMiss && bin.cachePct < 65
              const bg = () =>
                bin.cachePct <= 1
                  ? bin.index === 1
                    ? "var(--v2-background-bg-layer-03, rgba(255,255,255,0.16))"
                    : "var(--v2-state-fg-warning, #e0aa52)"
                  : isMiss()
                    ? "var(--v2-state-fg-warning, #e0aa52)"
                    : "var(--v2-text-text-muted, #9ea2b0)"
              return (
                <Tooltip placement="top" value={`#${bin.index} · ${bin.cachePct.toFixed(1)}%`} class="ctx-chart-slot">
                  <div
                    class="ctx-chart-bar"
                    style={{
                      height: `${bin.cachePct <= 1 ? 6 : Math.max(8, bin.cachePct)}%`,
                      background: bg(),
                      opacity: isMiss() ? 0.85 : bin.cachePct >= 90 ? 0.86 : 0.62,
                    }}
                  />
                </Tooltip>
              )
            }}
          </For>
        </Show>
      </div>
      <div class="ctx-chart-axis">
        <Show
          when={props.mode === "cache"}
          fallback={
            <>
              <span>{`#${props.firstIndex} · ${formatCompactTokens(props.firstTotal)}`}</span>
              <span>{props.mode === "total" ? props.compactLabel : props.points.length > 1 ? props.peakLabel : ""}</span>
              <span class="ctx-chart-axis-last">{`#${props.lastIndex} · ${formatCompactTokens(props.lastTotal)}`}</span>
            </>
          }
        >
          <span>0–100%</span>
          <span>{midCacheLabel()}</span>
          <span class="ctx-chart-axis-last">{props.lastPctLabel}</span>
        </Show>
      </div>
    </div>
  )
}

function LedgerRow(props: {
  item: ContextCategorySlice
  denom: number
  label: string
  prefix: string
  hint?: string
  note?: string
  selected: FocusKey
  focus: FocusKey
  smallSet: ReadonlySet<ContextCategoryId>
  showAll: boolean
  moreLabel: (count: number) => string
  onHover: (key: FocusKey) => void
  onSelect: (key: FocusKey) => void
  onShowAll: () => void
  onInspect: (messageID: string) => void
}) {
  const isSel = () => props.selected === props.item.id
  const isSelGroup = () => props.selected === CONTEXT_SMALL_KEY && props.smallSet.has(props.item.id)
  const isFocus = () => focusMatches(props.focus, props.item.id, props.smallSet)
  const isDim = () => props.focus !== null && !isFocus()
  const items = () => props.item.items ?? []
  const hasDetails = () => items().length > 0 || Boolean(props.note)
  const visible = () => (props.showAll ? items() : items().slice(0, 8))
  const extraCount = () => Math.max(0, items().length - visible().length)
  const barPct = () => {
    if (props.denom <= 0 || props.item.tokens <= 0) return 0
    return Math.min(100, Math.max(2, (props.item.tokens / props.denom) * 100))
  }

  return (
    <>
      <button
        type="button"
        class="ctx-ledger-row"
        classList={{
          "is-selected": isSel() || isSelGroup(),
          "is-focused": isFocus(),
          "is-dim": isDim(),
        }}
        aria-expanded={isSel() && hasDetails()}
        onMouseEnter={() => props.onHover(props.item.id)}
        onMouseLeave={() => props.onHover(null)}
        onClick={() => props.onSelect(props.item.id)}
      >
        <Icon
          name={props.item.icon}
          size="small"
          class="shrink-0"
          style={{
            color:
              props.item.id === "unattributed"
                ? "var(--v2-text-text-muted)"
                : isFocus()
                  ? "var(--v2-text-text-strong)"
                  : props.item.iconColor,
          }}
        />
        <span class="ctx-ledger-label">{props.label}</span>
        <Show when={props.hint}>{(hint) => <span class="ctx-ledger-hint">{hint()}</span>}</Show>
        <div class="ctx-row-track">
          <div
            class="ctx-row-fill"
            classList={{ "ctx-row-fill-hatch": props.item.id === "unattributed" }}
            style={{
              width: `${barPct()}%`,
              background:
                props.item.id === "unattributed"
                  ? "var(--v2-text-text-faint)"
                  : isFocus()
                    ? "var(--v2-text-text-strong)"
                    : props.item.color,
            }}
          />
        </div>
        <span class="ctx-ledger-tok">{`${props.prefix}${formatCompactTokens(props.item.tokens)}`}</span>
        <span class="ctx-ledger-pct">{formatSharePercent(props.item.percent)}</span>
      </button>

      <Show when={isSel() && hasDetails()}>
        <div class="ctx-drilldown">
          <Show when={props.note && items().length === 0}>
            <div class="px-[33px] pr-[12px] py-[5px] text-11-regular text-text-weak leading-relaxed">
              {props.note}
            </div>
          </Show>
          <For each={visible()}>
            {(entry) => (
              <button
                type="button"
                class="ctx-drilldown-row"
                onClick={() => props.onInspect(entry.messageID)}
              >
                <span class="ctx-drilldown-label">{entry.label}</span>
                <Icon name="chevron-right" size="small" class="shrink-0 text-text-weak opacity-60" />
                <span class="ctx-drilldown-tok">{`${props.prefix}${formatCompactTokens(entry.tokens)}`}</span>
              </button>
            )}
          </For>
          <Show when={extraCount() > 0}>
            <button type="button" class="ctx-drilldown-row" onClick={props.onShowAll}>
              <span class="ctx-drilldown-label text-text-weak">{props.moreLabel(extraCount())}</span>
            </button>
          </Show>
        </div>
      </Show>
    </>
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
  const [hoverKey, setHoverKey] = createSignal<FocusKey>(null)
  const [selectedKey, setSelectedKey] = createSignal<FocusKey>(null)
  const [showAllCats, setShowAllCats] = createSignal<Record<string, boolean>>({})
  const [exportMenuOpen, setExportMenuOpen] = createSignal(false)
  const [rawOpenIds, setRawOpenIds] = createSignal<string[]>([])

  let hoverTimer: ReturnType<typeof setTimeout> | undefined
  onCleanup(() => {
    if (hoverTimer !== undefined) clearTimeout(hoverTimer)
  })

  const setHover = (key: FocusKey) => {
    if (hoverTimer !== undefined) {
      clearTimeout(hoverTimer)
      hoverTimer = undefined
    }
    if (key !== null) {
      setHoverKey(key)
      return
    }
    hoverTimer = setTimeout(() => {
      hoverTimer = undefined
      setHoverKey(null)
    }, 115)
  }

  const toggleSelect = (key: FocusKey) => {
    setSelectedKey((prev) => (prev === key ? null : key))
  }

  const focusKey = (): FocusKey => hoverKey() ?? selectedKey()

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

  const prefix = () => (breakdown().isEstimated ? "~" : "")
  const formatter = createMemo(() => createSessionContextFormatter(i18n.locale()))
  const cost = createMemo(() => usd().format(props.session.id ? data().session.cost(props.session.id) : 0))

  const counts = createMemo(() => {
    const all = messages()
    const user = all.reduce((count, message) => count + (message.type === "user" ? 1 : 0), 0)
    const assistant = all.reduce((count, message) => count + (message.type === "assistant" ? 1 : 0), 0)
    return { all: all.length, user, assistant }
  })

  const systemPrompt = createMemo(() => {
    const sys = messages().findLast((message) => message.type === "system")?.text
    if (!sys) return
    const trimmed = sys.trim()
    return trimmed || undefined
  })

  const stats = [
    { label: "stats.session", value: () => info()?.title ?? (props.session.id || "—") },
    { label: "stats.messages", value: () => counts().all.toLocaleString(i18n.locale()) },
    { label: "stats.provider", value: () => context()?.providerLabel ?? "—" },
    { label: "stats.model", value: () => context()?.modelLabel ?? "—" },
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

  const exportSession = async (mode: SessionExportMode) => {
    setExportMenuOpen(false)
    const sessionID = props.session.id
    if (!sessionID) return

    try {
      const exported = await fetchSessionExport({
        sessionID,
        api: props.session.server.client,
      })
      const payload = formatSessionExport(exported, mode)
      const filename = sessionExportFilename(exported.info, mode)
      if (!(await system.save({ name: filename, content: JSON.stringify(payload, null, 2) }))) return
      showToast({
        variant: "success",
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

  const inspectMessage = (messageID: string) => {
    setRawOpenIds([messageID])
    setShowRaw(true)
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

  createKeyed(
    createMemo(on(messages, (list) => list, { defer: true })),
    () => void requestAnimationFrame(restoreScroll),
  )

  onCleanup(() => {
    if (frame === undefined) return
    cancelAnimationFrame(frame)
  })

  const activeDenom = createMemo(() => Math.max(1, breakdown().total))
  const railDenom = createMemo(() => {
    const b = breakdown()
    return b.limit && b.limit > 0 ? Math.max(b.limit, b.total) : Math.max(1, b.total)
  })

  const modeTabs: { id: TimelineMode; key: string }[] = [
    { id: "added", key: "timeline.added" },
    { id: "total", key: "timeline.total" },
    { id: "cache", key: "timeline.cache" },
  ]

  const timelineTitleKey = () =>
    timelineMode() === "total"
      ? "timeline.totalTitle"
      : timelineMode() === "cache"
        ? "timeline.cacheTitle"
        : "timeline.title"

  const cacheTooltip = () => {
    const base = ctx.t("summary.cacheDetail", {
      read: formatCompactTokens(breakdown().sessCacheRead),
      fresh: formatCompactTokens(breakdown().sessCacheIn),
      write: formatCompactTokens(breakdown().sessCacheWrite),
    })
    const drop = breakdown().cacheDrop
    return drop ? `${base} · ↓ #${drop.step}: ${drop.fromPct}% → ${drop.toPct}%` : base
  }

  const rowHint = (row: ContextCategorySlice): string | undefined => {
    if (row.id === "codemode" && row.inputPct !== undefined) {
      return ctx.t("ledger.inPct", { pct: String(row.inputPct) })
    }
    if (row.id === "media" && breakdown().media.count > 0) {
      return `${breakdown().media.count} · ${formatBytes(breakdown().media.bytes)}`
    }
    return undefined
  }

  const hasMediaRow = () =>
    breakdown().media.count > 0 && !breakdown().sessionRows.some((row) => row.id === "media")

  const unattributedSlice = createMemo<ContextCategorySlice>(() => ({
    ...categoryMeta("unattributed"),
    tokens: breakdown().unattributedTokens,
    percent: breakdown().total > 0 ? (breakdown().unattributedTokens / breakdown().total) * 100 : 0,
  }))

  return (
    <div
      class="@container ctx-panel h-full overflow-y-auto"
      data-scrollable
      ref={(el) => {
        scroll = el
        onMount(restoreScroll)
      }}
      onScroll={handleScroll}
    >
      <div data-slot="session-usage-content" class="ctx-content">
        {/* 1. Header + full-window needle rail */}
        <div class="ctx-header">
          <div class="flex items-center gap-0 min-w-0">
            <ProgressCircle
              appearance="indicator"
              size={16}
              strokeWidth={2}
              percentage={breakdown().usagePct ?? 0}
              style={{
                "--progress-circle-background": "var(--v2-background-bg-layer-04)",
                "--progress-circle-background-overlay": "var(--v2-overlay-simple-overlay-pressed, transparent)",
                "--progress-circle-progress": "var(--v2-icon-icon-base, var(--icon-base))",
              }}
            />
            <span class="w-[7px] shrink-0" />
            <span class="ctx-hero-pct">
              {breakdown().usagePct !== null
                ? `${prefix()}${breakdown().usagePct}%`
                : `${prefix()}${formatCompactTokens(breakdown().total)}`}
            </span>
            <span class="w-[7px] shrink-0" />
            <span class="ctx-dot" aria-hidden="true" />
            <span class="w-[7px] shrink-0" />
            <span class="ctx-hero-meta truncate">
              {`${prefix()}${formatCompactTokens(breakdown().total)}`}
              <Show when={breakdown().limit}>
                {(limit) => ` / ${formatCompactTokens(limit())}`}
              </Show>
            </span>
            <Show when={breakdown().cacheHitPct !== null}>
              <span class="w-[7px] shrink-0" />
              <span class="ctx-dot" aria-hidden="true" />
              <span class="w-[2px] shrink-0" />
              <Tooltip placement="bottom" value={cacheTooltip()}>
                <button
                  type="button"
                  class="ctx-cache-btn"
                  classList={{
                    "is-active": timelineMode() === "cache",
                    "is-low": breakdown().cacheLow || breakdown().cacheDrop !== null,
                  }}
                  onClick={() => setTimelineMode((prev) => (prev === "cache" ? "added" : "cache"))}
                >
                  {ctx.t("summary.cacheHit", { percent: `${breakdown().cacheHitPct!.toFixed(2)}%` })}
                </button>
              </Tooltip>
            </Show>
            <Show when={breakdown().overflow}>
              <span class="w-[4px] shrink-0" />
              <span class="ctx-over-limit">{ctx.t("summary.overLimit")}</span>
            </Show>

            <div class="ml-auto flex items-center gap-[2px] shrink-0">
              <button
                type="button"
                class="ctx-action-btn"
                classList={{ "is-active": showRaw() }}
                onClick={() => {
                  setRawOpenIds([])
                  setShowRaw((prev) => !prev)
                }}
              >
                {ctx.t(showRaw() ? "view.visual" : "view.raw")}
              </button>
              <Popover
                portal
                placement="bottom-end"
                open={exportMenuOpen()}
                onOpenChange={setExportMenuOpen}
                triggerAs="button"
                triggerProps={{
                  type: "button",
                  class: "ctx-action-btn ctx-action-icon",
                  "aria-label": ctx.t("export.session"),
                  "data-testid": "context-export-trigger",
                }}
                trigger={<Icon name="download" size="small" />}
              >
                <div class="ctx-export-menu" data-testid="context-export-menu">
                  <div class="ctx-export-heading">{ctx.t("export.menu.title")}</div>
                  <For each={SESSION_EXPORT_MODES}>
                    {(mode) => (
                      <button
                        type="button"
                        class="ctx-export-option"
                        data-testid={`context-export-mode-${mode}`}
                        onClick={() => void exportSession(mode)}
                      >
                        <span class="ctx-export-option-title">{ctx.t(`export.mode.${mode}.title`)}</span>
                        <span class="ctx-export-option-desc">{ctx.t(`export.mode.${mode}.description`)}</span>
                      </button>
                    )}
                  </For>
                </div>
              </Popover>
            </div>
          </div>

          <div class="ctx-rail">
            <div class="ctx-rail-track" />
            <div class="ctx-rail-segs">
              <For each={breakdown().railSegments}>
                {(seg) => {
                  const hi = () => focusMatches(focusKey(), seg.id, breakdown().smallSet)
                  const dim = () => focusKey() !== null && !hi()
                  return (
                    <div
                      class="ctx-rail-seg"
                      style={{
                        "flex-grow": String(seg.tokens),
                        "flex-basis": "0",
                        "min-width": "2px",
                        background:
                          seg.id === "unattributed"
                            ? "var(--v2-background-bg-layer-03)"
                            : hi()
                              ? "var(--v2-text-text-strong)"
                              : seg.color,
                        opacity: dim() ? 0.3 : hi() ? 1 : 0.92,
                      }}
                    />
                  )
                }}
              </For>
              <Show when={Math.max(0, railDenom() - breakdown().total) > 0}>
                <div style={{ "flex-grow": String(Math.max(0, railDenom() - breakdown().total)), "flex-basis": "0" }} />
              </Show>
            </div>
            <Show when={breakdown().triggerPct}>
              {(pct) => <div class="ctx-rail-notch" style={{ left: `${pct()}%` }} />}
            </Show>
          </div>
        </div>

        <Show
          when={!showRaw()}
          fallback={
            <div class="flex flex-col gap-6 pt-1">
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
                <Accordion multiple value={rawOpenIds()} onChange={setRawOpenIds}>
                  <For each={messages()}>
                    {(message) => <RawMessage message={message} onRendered={restoreScroll} time={formatter().time} />}
                  </For>
                </Accordion>
              </div>
            </div>
          }
        >
          {/* 2. Recessed proportional treemap */}
          <div class="ctx-sec">
            <div class="ctx-sec-hdr">
              <span class="ctx-sec-title">{ctx.t("treemap.title")}</span>
            </div>
            <Show
              when={breakdown().treemap.length > 0}
              fallback={
                <div class="ctx-map-tray">
                  <div class="flex h-[88px] items-center justify-center text-12-regular text-text-weak">
                    {ctx.t("treemap.empty")}
                  </div>
                </div>
              }
            >
              <div class="ctx-map-tray">
                <div class="ctx-treemap">
                  <For each={breakdown().treemap}>
                    {(tile) => (
                      <TreemapBlock
                        tile={tile}
                        label={ctx.t(tile.shortKey)}
                        prefix={prefix()}
                        selected={selectedKey()}
                        focus={focusKey()}
                        smallSet={breakdown().smallSet}
                        onHover={setHover}
                        onSelect={toggleSelect}
                      />
                    )}
                  </For>
                </div>
              </div>
            </Show>
          </div>

          {/* 3. Compact temporal strip */}
          <Show when={breakdown().timeline.length > 0}>
            <div class="ctx-sec">
              <div class="ctx-sec-hdr">
                <span class="ctx-sec-title">{ctx.t(timelineTitleKey())}</span>
                <div class="flex items-center gap-[2px]">
                  <For each={modeTabs}>
                    {(tab) => (
                      <button
                        type="button"
                        class="ctx-mode-btn"
                        classList={{ "is-active": timelineMode() === tab.id }}
                        onClick={() => setTimelineMode(tab.id)}
                      >
                        {ctx.t(tab.key)}
                      </button>
                    )}
                  </For>
                </div>
              </div>
              <TimelineCard
                points={breakdown().timeline}
                smallSet={breakdown().smallSet}
                mode={timelineMode()}
                focus={focusKey()}
                limit={breakdown().limit}
                trigger={breakdown().trigger}
                firstIndex={breakdown().firstIndex}
                firstTotal={breakdown().firstTotal}
                lastIndex={breakdown().lastIndex}
                lastTotal={breakdown().lastTotal}
                peakAdded={breakdown().peakAdded}
                cacheHitPct={breakdown().cacheHitPct}
                lastCachePct={breakdown().lastCachePct}
                cacheMissCount={breakdown().cacheMissCount}
                peakLabel={ctx.t("timeline.peak", { value: formatCompactTokens(breakdown().peakAdded) })}
                compactLabel={
                  breakdown().trigger
                    ? ctx.t("timeline.compactAt", { value: formatCompactTokens(breakdown().trigger!) })
                    : ""
                }
                lastPctLabel={ctx.t("timeline.lastPct", {
                  percent: breakdown().lastCachePct !== null ? `${breakdown().lastCachePct!.toFixed(1)}%` : "—",
                })}
                missLabel={ctx.t("timeline.misses", { count: String(breakdown().cacheMissCount) })}
              />
            </div>
          </Show>

          {/* 4. Session ledger */}
          <Show when={breakdown().sessionRows.length > 0 || (breakdown().setupRows.length === 0 && (breakdown().showUnattributedRow || hasMediaRow()))}>
            <div class="ctx-sec">
              <div class="ctx-sec-hdr">
                <span class="ctx-sec-title">{ctx.t("section.session")}</span>
                <span class="ctx-sec-sum">{`${prefix()}${formatCompactTokens(breakdown().sessionSubtotal)}`}</span>
              </div>
              <div class="ctx-ledger-card">
                <For each={breakdown().sessionRows}>
                  {(row) => (
                    <LedgerRow
                      item={row}
                      denom={activeDenom()}
                      label={ctx.t(row.labelKey)}
                      prefix={prefix()}
                      hint={rowHint(row)}
                      selected={selectedKey()}
                      focus={focusKey()}
                      smallSet={breakdown().smallSet}
                      showAll={Boolean(showAllCats()[row.id])}
                      moreLabel={(count) => ctx.t("ledger.showMore", { count: String(count) })}
                      onHover={setHover}
                      onSelect={toggleSelect}
                      onShowAll={() => setShowAllCats((prev) => ({ ...prev, [row.id]: true }))}
                      onInspect={inspectMessage}
                    />
                  )}
                </For>
                <Show when={breakdown().setupRows.length === 0 && breakdown().showUnattributedRow}>
                  <LedgerRow
                    item={unattributedSlice()}
                    denom={activeDenom()}
                    label={ctx.t("category.unattributed")}
                    prefix={prefix()}
                    note={ctx.t("ledger.unattributedNote")}
                    selected={selectedKey()}
                    focus={focusKey()}
                    smallSet={breakdown().smallSet}
                    showAll={false}
                    moreLabel={(count) => ctx.t("ledger.showMore", { count: String(count) })}
                    onHover={setHover}
                    onSelect={toggleSelect}
                    onShowAll={() => {}}
                    onInspect={inspectMessage}
                  />
                </Show>
                <Show when={breakdown().setupRows.length === 0 && hasMediaRow()}>
                  <div class="ctx-media-footer">
                    <Icon name="photo" size="small" class="shrink-0" style={{ color: "#ebb791" }} />
                    <span class="flex-1 truncate">{ctx.t("ledger.mediaCount", { count: String(breakdown().media.count) })}</span>
                    <span class="text-11-regular text-text-weak">{formatBytes(breakdown().media.bytes)}</span>
                  </div>
                </Show>
              </div>
            </div>
          </Show>

          {/* 5. Setup & rules ledger */}
          <Show when={breakdown().setupRows.length > 0}>
            <div class="ctx-sec">
              <div class="ctx-sec-hdr">
                <span class="ctx-sec-title">{ctx.t("section.setup")}</span>
                <span class="ctx-sec-sum">{`${prefix()}${formatCompactTokens(breakdown().setupSubtotal)}`}</span>
              </div>
              <div class="ctx-ledger-card">
                <For each={breakdown().setupRows}>
                  {(row) => (
                    <LedgerRow
                      item={row}
                      denom={activeDenom()}
                      label={ctx.t(row.labelKey)}
                      prefix={prefix()}
                      hint={rowHint(row)}
                      selected={selectedKey()}
                      focus={focusKey()}
                      smallSet={breakdown().smallSet}
                      showAll={Boolean(showAllCats()[row.id])}
                      moreLabel={(count) => ctx.t("ledger.showMore", { count: String(count) })}
                      onHover={setHover}
                      onSelect={toggleSelect}
                      onShowAll={() => setShowAllCats((prev) => ({ ...prev, [row.id]: true }))}
                      onInspect={inspectMessage}
                    />
                  )}
                </For>
                <Show when={breakdown().showUnattributedRow}>
                  <LedgerRow
                    item={unattributedSlice()}
                    denom={activeDenom()}
                    label={ctx.t("category.unattributed")}
                    prefix={prefix()}
                    note={ctx.t("ledger.unattributedNote")}
                    selected={selectedKey()}
                    focus={focusKey()}
                    smallSet={breakdown().smallSet}
                    showAll={false}
                    moreLabel={(count) => ctx.t("ledger.showMore", { count: String(count) })}
                    onHover={setHover}
                    onSelect={toggleSelect}
                    onShowAll={() => {}}
                    onInspect={inspectMessage}
                  />
                </Show>
                <Show when={hasMediaRow()}>
                  <div class="ctx-media-footer">
                    <Icon name="photo" size="small" class="shrink-0" style={{ color: "#ebb791" }} />
                    <span class="flex-1 truncate">{ctx.t("ledger.mediaCount", { count: String(breakdown().media.count) })}</span>
                    <span class="text-11-regular text-text-weak">{formatBytes(breakdown().media.bytes)}</span>
                  </div>
                </Show>
              </div>
            </div>
          </Show>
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
