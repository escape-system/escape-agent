import { createEffect, createSignal, For, onCleanup, Show } from "solid-js"
import { showToast } from "@escape/ui/toast"
import { createKeyed, type MountedSession } from "@escape/plugin/gui"

type VcsFileEntry = {
  file: string
  status: string
  additions: number
  deletions: number
  indexCode?: string
  worktreeCode?: string
  origPath?: string
}

type VcsSummary = {
  branch?: string
  upstream?: string
  headOid?: string
  state?: string
  detached: boolean
  ahead: number
  behind: number
  conflicted: VcsFileEntry[]
  staged: VcsFileEntry[]
  unstaged: VcsFileEntry[]
  untracked: VcsFileEntry[]
}

type LogEntry = {
  oid: string
  shortOid: string
  parents: string[]
  author: string
  email: string
  date: string
  refs: string[]
  subject: string
}

type StashEntry = {
  index: number
  ref: string
  oid: string
  date: string
  message: string
}

function buildUrl(base: string, path: string, directory: string, extra?: Record<string, string>) {
  const root = base.endsWith("/") ? base : `${base}/`
  const url = new URL(path.replace(/^\//, ""), root)
  url.searchParams.set("location[directory]", directory)
  if (extra) {
    for (const [k, v] of Object.entries(extra)) url.searchParams.set(k, v)
  }
  return url.toString()
}

function authHeaders(password?: string): Record<string, string> {
  if (!password) return {}
  return { Authorization: `Basic ${btoa(`escape:${password}`)}` }
}

function shortTime(iso: string): string {
  const ts = Date.parse(iso)
  if (!Number.isFinite(ts)) return ""
  const diff = Math.max(0, Math.floor((Date.now() - ts) / 1000))
  if (diff < 60) return `${diff}s`
  if (diff < 3600) return `${Math.floor(diff / 60)}m`
  if (diff < 86400) return `${Math.floor(diff / 3600)}h`
  return `${Math.floor(diff / 86400)}d`
}

export function GitControls(props: {
  session: MountedSession
  onSelectFile?: (path: string) => void
  onChanged?: () => void
  compact?: boolean
}) {
  const [summary, setSummary] = createSignal<VcsSummary | undefined>()
  const [branches, setBranches] = createSignal<string[]>([])
  const [branchMenuOpen, setBranchMenuOpen] = createSignal(false)
  const [branchFilter, setBranchFilter] = createSignal("")
  const [newBranch, setNewBranch] = createSignal("")
  const [commitMessage, setCommitMessage] = createSignal("")
  const [amend, setAmend] = createSignal(false)
  const [busy, setBusy] = createSignal<string | undefined>()
  const [tab, setTab] = createSignal<"changes" | "history" | "stashes">("changes")
  const [commits, setCommits] = createSignal<LogEntry[]>([])
  const [stashes, setStashes] = createSignal<StashEntry[]>([])
  const [expanded, setExpanded] = createSignal(!props.compact)
  let abortSummary: AbortController | undefined

  const serverUrl = () => props.session.server.url
  const serverPw = () => props.session.server.password
  const dir = () => props.session.directory

  const request = async <T,>(
    path: string,
    init?: RequestInit & { query?: Record<string, string>; signal?: AbortSignal },
  ): Promise<T | undefined> => {
    const url = buildUrl(serverUrl(), path, dir(), init?.query)
    const headers: Record<string, string> = {
      ...authHeaders(serverPw()),
      ...(init?.body !== undefined ? { "Content-Type": "application/json" } : {}),
    }
    const res = await fetch(url, { ...init, headers, credentials: "include" })
    if (!res.ok) {
      let msg = `${res.status} ${res.statusText}`.trim()
      try {
        const body = (await res.json()) as { message?: string }
        if (typeof body?.message === "string" && body.message) msg = body.message
      } catch {
        // non-json error body
      }
      throw new Error(msg)
    }
    if (res.status === 204) return undefined
    const json = (await res.json()) as { data?: T }
    return json.data
  }

  const refreshSummary = async () => {
    abortSummary?.abort()
    const ctrl = new AbortController()
    abortSummary = ctrl
    try {
      const data = await request<VcsSummary>("/api/vcs/summary", { signal: ctrl.signal })
      if (data && !ctrl.signal.aborted) setSummary(data)
    } catch (err) {
      if (ctrl.signal.aborted) return
      console.debug("[git-controls] summary error", err)
    }
  }

  const refreshBranches = async () => {
    try {
      const data = await request<string[]>("/api/vcs/branch", { query: { limit: "100" } })
      if (data) setBranches(data)
    } catch (err) {
      console.debug("[git-controls] branch error", err)
    }
  }

  const refreshLog = async () => {
    try {
      const data = await request<LogEntry[]>("/api/vcs/log", { query: { limit: "30" } })
      if (data) setCommits(data)
    } catch (err) {
      console.debug("[git-controls] log error", err)
    }
  }

  const refreshStashes = async () => {
    try {
      const data = await request<StashEntry[]>("/api/vcs/stash")
      if (data) setStashes(data)
    } catch (err) {
      console.debug("[git-controls] stash error", err)
    }
  }

  const runAction = async (label: string, fn: () => Promise<void>, refreshAll = false) => {
    setBusy(label)
    try {
      await fn()
      await refreshSummary()
      if (refreshAll) {
        await Promise.all([refreshBranches(), tab() === "history" ? refreshLog() : Promise.resolve()])
      }
      props.onChanged?.()
    } catch (err) {
      showToast({
        variant: "error",
        title: label,
        description: err instanceof Error ? err.message : String(err),
      })
    } finally {
      setBusy(undefined)
    }
  }

  createEffect(() => {
    void dir()
    void refreshSummary()
  })

  createKeyed(
    () => ({ directory: dir(), data: props.session.server.data }),
    (current) =>
      onCleanup(
        current.data.listen(({ details }) => {
          const evt = details as { type: string; location?: { directory?: string } }
          if (evt.location?.directory && evt.location.directory !== current.directory) return
          if (evt.type === "vcs.branch.updated" || evt.type === "vcs.status.updated") {
            void refreshSummary()
            if (tab() === "history") void refreshLog()
          }
        }),
      ),
    { equals: (a, b) => a.directory === b.directory && a.data === b.data },
  )

  onCleanup(() => abortSummary?.abort())

  const filteredBranches = () => {
    const q = branchFilter().trim().toLowerCase()
    const list = branches()
    return q ? list.filter((b) => b.toLowerCase().includes(q)) : list
  }

  const totalPending = () => {
    const s = summary()
    if (!s) return 0
    return s.conflicted.length + s.staged.length + s.unstaged.length + s.untracked.length
  }

  const submitCommit = () => {
    const msg = commitMessage().trim()
    if (!msg && !amend()) return
    void runAction(
      amend() ? "Amend commit" : "Commit",
      async () => {
        await request("/api/vcs/commit", {
          method: "POST",
          body: JSON.stringify({ message: msg, amend: amend() }),
        })
        setCommitMessage("")
        setAmend(false)
        showToast({ variant: "success", title: amend() ? "Amended commit" : "Committed changes" })
      },
      true,
    )
  }

  const renderGroup = (
    title: string,
    items: VcsFileEntry[],
    actionLabel: string,
    onAction: (file: string) => void,
    onDiscard?: (file: string) => void,
  ) => (
    <Show when={items.length > 0}>
      <div class="border-t border-v2-border-border-muted/60 pt-1.5">
        <div class="flex items-center justify-between px-1 pb-1 text-[11px] font-medium uppercase tracking-wide text-v2-text-text-faint">
          <span>
            {title} ({items.length})
          </span>
        </div>
        <div class="flex flex-col gap-0.5 max-h-40 overflow-y-auto overscroll-contain">
          <For each={items}>
            {(item) => (
              <div class="group flex min-h-8 sm:min-h-7 items-center gap-1 rounded px-1 hover:bg-v2-background-bg-layer-02 text-[12px]">
                <button
                  type="button"
                  class="min-w-0 flex-1 truncate text-left text-v2-text-text-base cursor-pointer"
                  title={item.file}
                  onClick={() => props.onSelectFile?.(item.file)}
                >
                  {item.file.split("/").pop() ?? item.file}
                  <span class="ml-1 text-[10px] opacity-55">
                    +{item.additions} -{item.deletions}
                  </span>
                </button>
                <Show when={onDiscard}>
                  {(discardFn) => (
                    <button
                      type="button"
                      class="min-h-7 min-w-7 rounded px-1 text-[11px] text-red-400 hover:bg-red-500/15 cursor-pointer"
                      title="Discard"
                      disabled={!!busy()}
                      onClick={() => {
                        if (window.confirm(`Discard changes in ${item.file}?`)) discardFn()(item.file)
                      }}
                    >
                      ↺
                    </button>
                  )}
                </Show>
                <button
                  type="button"
                  class="min-h-7 min-w-7 rounded px-1 text-[12px] font-semibold hover:bg-v2-background-bg-layer-03 cursor-pointer"
                  title={actionLabel}
                  disabled={!!busy()}
                  onClick={() => onAction(item.file)}
                >
                  {actionLabel === "Stage" ? "+" : "−"}
                </button>
              </div>
            )}
          </For>
        </div>
      </div>
    </Show>
  )

  return (
    <Show when={summary()}>
      {(s) => (
        <div
          data-component="git-controls"
          class="border-b border-v2-border-border-base bg-v2-background-bg-layer-01/60 px-2 py-1.5 text-[12px] text-v2-text-text-base"
        >
          {/* Branch + sync toolbar */}
          <div class="flex flex-wrap items-center gap-1">
            <button
              type="button"
              class="flex min-h-8 min-w-0 flex-1 items-center gap-1.5 rounded-md border border-v2-border-border-base bg-v2-background-bg-base px-2 text-left text-[12px] font-medium hover:bg-v2-background-bg-layer-02 cursor-pointer"
              onClick={() => {
                const next = !branchMenuOpen()
                setBranchMenuOpen(next)
                if (next) void refreshBranches()
              }}
            >
              <span class="truncate">{s().detached ? `HEAD @ ${s().headOid?.slice(0, 7) ?? "detached"}` : (s().branch ?? "git")}</span>
              <Show when={s().ahead > 0 || s().behind > 0}>
                <span class="shrink-0 text-[10px] opacity-70 tabular-nums">
                  {s().ahead > 0 ? `↑${s().ahead}` : ""}
                  {s().behind > 0 ? `↓${s().behind}` : ""}
                </span>
              </Show>
            </button>
            <button
              type="button"
              class="min-h-8 rounded-md border border-v2-border-border-base px-1.5 text-[11px] hover:bg-v2-background-bg-layer-02 disabled:opacity-40 cursor-pointer"
              title="Fetch"
              disabled={!!busy()}
              onClick={() => void runAction("Fetch", async () => { await request("/api/vcs/fetch", { method: "POST", body: "{}" }) }, true)}
            >
              ⟳
            </button>
            <button
              type="button"
              class="min-h-8 rounded-md border border-v2-border-border-base px-1.5 text-[11px] hover:bg-v2-background-bg-layer-02 disabled:opacity-40 cursor-pointer"
              title="Pull"
              disabled={!!busy()}
              onClick={() => void runAction("Pull", async () => { await request("/api/vcs/pull", { method: "POST", body: "{}" }) }, true)}
            >
              ↓
            </button>
            <button
              type="button"
              class="min-h-8 rounded-md border border-v2-border-border-base px-1.5 text-[11px] hover:bg-v2-background-bg-layer-02 disabled:opacity-40 cursor-pointer"
              title="Push"
              disabled={!!busy()}
              onClick={() => void runAction("Push", async () => { await request("/api/vcs/push", { method: "POST", body: "{}" }) })}
            >
              ↑
            </button>
            <button
              type="button"
              class="min-h-8 rounded-md border border-v2-border-border-base px-1.5 text-[11px] hover:bg-v2-background-bg-layer-02 cursor-pointer"
              aria-expanded={expanded()}
              title={expanded() ? "Collapse Git controls" : "Expand Git controls"}
              onClick={() => setExpanded((prev) => !prev)}
            >
              {expanded() ? "▾" : `▸ ${totalPending()}`}
            </button>
          </div>

          {/* Branch switcher popover */}
          <Show when={branchMenuOpen()}>
            <div class="mt-1.5 rounded-md border border-v2-border-border-base bg-v2-background-bg-base p-2 shadow-sm flex flex-col gap-1.5">
              <input
                type="search"
                class="min-h-8 w-full rounded border border-v2-border-border-base bg-transparent px-2 text-[12px]"
                placeholder="Filter branches…"
                value={branchFilter()}
                onInput={(e) => setBranchFilter(e.currentTarget.value)}
              />
              <div class="max-h-36 overflow-y-auto flex flex-col gap-0.5">
                <For each={filteredBranches()}>
                  {(name) => (
                    <button
                      type="button"
                      class="flex min-h-8 items-center justify-between rounded px-2 text-left text-[12px] hover:bg-v2-background-bg-layer-02 cursor-pointer"
                      classList={{ "font-semibold": name === s().branch }}
                      disabled={!!busy()}
                      onClick={() => {
                        setBranchMenuOpen(false)
                        void runAction(`Switch to ${name}`, async () => {
                          await request("/api/vcs/branch/checkout", {
                            method: "POST",
                            body: JSON.stringify({ name }),
                          })
                        }, true)
                      }}
                    >
                      <span class="truncate">{name}</span>
                      <Show when={name === s().branch}>
                        <span class="text-[10px] opacity-70">✓</span>
                      </Show>
                    </button>
                  )}
                </For>
              </div>
              <form
                class="flex gap-1 border-t border-v2-border-border-muted pt-1.5"
                onSubmit={(e) => {
                  e.preventDefault()
                  const name = newBranch().trim()
                  if (!name) return
                  setBranchMenuOpen(false)
                  setNewBranch("")
                  void runAction(`Create ${name}`, async () => {
                    await request("/api/vcs/branch", {
                      method: "POST",
                      body: JSON.stringify({ name, checkout: true }),
                    })
                  }, true)
                }}
              >
                <input
                  type="text"
                  class="min-h-8 min-w-0 flex-1 rounded border border-v2-border-border-base bg-transparent px-2 text-[12px]"
                  placeholder="New branch name…"
                  value={newBranch()}
                  onInput={(e) => setNewBranch(e.currentTarget.value)}
                />
                <button
                  type="submit"
                  class="min-h-8 rounded border border-v2-border-border-base px-2 text-[11px] font-medium hover:bg-v2-background-bg-layer-02 cursor-pointer"
                >
                  Create
                </button>
              </form>
            </div>
          </Show>

          {/* Conflict / operation banner */}
          <Show when={s().state || s().conflicted.length > 0}>
            <div class="mt-1.5 flex items-center justify-between gap-2 rounded-md border border-amber-500/40 bg-amber-500/10 px-2 py-1.5 text-[11px]">
              <span class="truncate font-medium">
                {s().state ? `${s().state} in progress` : "Merge conflicts"} ({s().conflicted.length})
              </span>
              <Show when={s().state}>
                <button
                  type="button"
                  class="shrink-0 rounded border border-amber-500/50 px-1.5 py-0.5 text-[11px] hover:bg-amber-500/20 cursor-pointer"
                  disabled={!!busy()}
                  onClick={() => void runAction("Abort", async () => { await request("/api/vcs/abort", { method: "POST" }) }, true)}
                >
                  Abort
                </button>
              </Show>
            </div>
          </Show>

          {/* Expanded Source Control body */}
          <Show when={expanded()}>
            <div class="mt-1.5 flex gap-1 border-b border-v2-border-border-muted pb-1">
              <button
                type="button"
                class="min-h-7 flex-1 rounded px-1.5 text-[11px] font-medium cursor-pointer"
                classList={{ "bg-v2-background-bg-layer-03": tab() === "changes" }}
                onClick={() => setTab("changes")}
              >
                Changes ({totalPending()})
              </button>
              <button
                type="button"
                class="min-h-7 flex-1 rounded px-1.5 text-[11px] font-medium cursor-pointer"
                classList={{ "bg-v2-background-bg-layer-03": tab() === "history" }}
                onClick={() => {
                  setTab("history")
                  void refreshLog()
                }}
              >
                Log
              </button>
              <button
                type="button"
                class="min-h-7 flex-1 rounded px-1.5 text-[11px] font-medium cursor-pointer"
                classList={{ "bg-v2-background-bg-layer-03": tab() === "stashes" }}
                onClick={() => {
                  setTab("stashes")
                  void refreshStashes()
                }}
              >
                Stash
              </button>
            </div>

            <Show when={tab() === "changes"}>
              <div class="mt-1.5 flex flex-col gap-1.5">
                <textarea
                  rows={2}
                  class="w-full resize-none rounded-md border border-v2-border-border-base bg-v2-background-bg-base px-2 py-1.5 text-[12px] leading-snug"
                  placeholder={amend() ? "Amended commit message (optional)" : "Commit message (Ctrl/Cmd+Enter)"}
                  value={commitMessage()}
                  onInput={(e) => setCommitMessage(e.currentTarget.value)}
                  onKeyDown={(e) => {
                    if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
                      e.preventDefault()
                      submitCommit()
                    }
                  }}
                />
                <div class="flex flex-wrap items-center justify-between gap-1">
                  <div class="flex items-center gap-1.5">
                    <button
                      type="button"
                      class="min-h-7 rounded border border-v2-border-border-base px-1.5 text-[11px] hover:bg-v2-background-bg-layer-02 cursor-pointer"
                      disabled={!!busy()}
                      onClick={() => void runAction("Stage all", async () => { await request("/api/vcs/stage", { method: "POST", body: JSON.stringify({ all: true }) }) })}
                    >
                      Stage all
                    </button>
                    <Show when={s().staged.length > 0}>
                      <button
                        type="button"
                        class="min-h-7 rounded border border-v2-border-border-base px-1.5 text-[11px] hover:bg-v2-background-bg-layer-02 cursor-pointer"
                        disabled={!!busy()}
                        onClick={() => void runAction("Unstage all", async () => { await request("/api/vcs/unstage", { method: "POST", body: JSON.stringify({ all: true }) }) })}
                      >
                        Unstage
                      </button>
                    </Show>
                    <label class="inline-flex items-center gap-1 text-[11px] opacity-80 cursor-pointer">
                      <input type="checkbox" checked={amend()} onChange={(e) => setAmend(e.currentTarget.checked)} />
                      Amend
                    </label>
                  </div>
                  <button
                    type="button"
                    class="min-h-7 rounded bg-button-primary-base px-2.5 text-[11px] font-medium text-button-primary-text disabled:opacity-40 cursor-pointer"
                    disabled={!!busy() || (!commitMessage().trim() && !amend())}
                    onClick={submitCommit}
                  >
                    {busy() === "Commit" || busy() === "Amend commit" ? "…" : amend() ? "Amend" : "Commit"}
                  </button>
                </div>
                <For each={s().conflicted}>
                  {(item) => (
                    <div class="flex items-center justify-between gap-1 rounded bg-red-500/10 px-1.5 py-1 text-[11px]">
                      <span class="min-w-0 flex-1 truncate">{item.file}</span>
                      <button
                        type="button"
                        class="rounded border border-v2-border-border-base px-1 hover:bg-v2-background-bg-layer-02 cursor-pointer"
                        onClick={() => void runAction("Resolve ours", async () => { await request("/api/vcs/conflict/resolve", { method: "POST", body: JSON.stringify({ path: item.file, strategy: "ours" }) }) })}
                      >
                        Ours
                      </button>
                      <button
                        type="button"
                        class="rounded border border-v2-border-border-base px-1 hover:bg-v2-background-bg-layer-02 cursor-pointer"
                        onClick={() => void runAction("Resolve theirs", async () => { await request("/api/vcs/conflict/resolve", { method: "POST", body: JSON.stringify({ path: item.file, strategy: "theirs" }) }) })}
                      >
                        Theirs
                      </button>
                    </div>
                  )}
                </For>
                {renderGroup("Staged", s().staged, "Unstage", (file) => {
                  void runAction("Unstage", async () => {
                    await request("/api/vcs/unstage", { method: "POST", body: JSON.stringify({ paths: [file] }) })
                  })
                })}
                {renderGroup(
                  "Unstaged",
                  s().unstaged,
                  "Stage",
                  (file) => {
                    void runAction("Stage", async () => {
                      await request("/api/vcs/stage", { method: "POST", body: JSON.stringify({ paths: [file] }) })
                    })
                  },
                  (file) => {
                    void runAction("Discard", async () => {
                      await request("/api/vcs/discard", { method: "POST", body: JSON.stringify({ paths: [file] }) })
                    })
                  },
                )}
                {renderGroup(
                  "Untracked",
                  s().untracked,
                  "Stage",
                  (file) => {
                    void runAction("Stage", async () => {
                      await request("/api/vcs/stage", { method: "POST", body: JSON.stringify({ paths: [file] }) })
                    })
                  },
                  (file) => {
                    void runAction("Delete untracked", async () => {
                      await request("/api/vcs/discard", {
                        method: "POST",
                        body: JSON.stringify({ paths: [file], untracked: true }),
                      })
                    })
                  },
                )}
              </div>
            </Show>

            <Show when={tab() === "history"}>
              <div class="mt-1.5 flex max-h-56 flex-col gap-1 overflow-y-auto overscroll-contain">
                <For each={commits()} fallback={<div class="py-2 text-center opacity-60">No commits yet</div>}>
                  {(entry) => (
                    <div class="rounded px-1.5 py-1 hover:bg-v2-background-bg-layer-02">
                      <div class="flex items-center gap-1.5 text-[11px]">
                        <span class="font-mono opacity-65">{entry.shortOid}</span>
                        <span class="min-w-0 flex-1 truncate font-medium">{entry.subject}</span>
                        <span class="shrink-0 opacity-55">{shortTime(entry.date)}</span>
                      </div>
                      <div class="flex flex-wrap items-center gap-1 text-[10px] opacity-65">
                        <span>{entry.author}</span>
                        <For each={entry.refs}>
                          {(ref) => (
                            <span class="rounded border border-v2-border-border-base px-1 font-mono">{ref}</span>
                          )}
                        </For>
                      </div>
                    </div>
                  )}
                </For>
              </div>
            </Show>

            <Show when={tab() === "stashes"}>
              <div class="mt-1.5 flex flex-col gap-1.5">
                <button
                  type="button"
                  class="min-h-7 w-full rounded border border-v2-border-border-base text-[11px] font-medium hover:bg-v2-background-bg-layer-02 cursor-pointer"
                  disabled={!!busy()}
                  onClick={() =>
                    void runAction("Stash", async () => {
                      await request("/api/vcs/stash", {
                        method: "POST",
                        body: JSON.stringify({ includeUntracked: true }),
                      })
                      await refreshStashes()
                    })
                  }
                >
                  Save stash (incl. untracked)
                </button>
                <div class="max-h-40 overflow-y-auto flex flex-col gap-1">
                  <For each={stashes()} fallback={<div class="py-1 text-center opacity-60">No stashes</div>}>
                    {(st) => (
                      <div class="flex items-center justify-between gap-1 rounded px-1.5 py-1 hover:bg-v2-background-bg-layer-02 text-[11px]">
                        <span class="min-w-0 flex-1 truncate" title={st.message}>
                          {st.message || st.ref}
                        </span>
                        <button
                          type="button"
                          class="rounded border border-v2-border-border-base px-1 cursor-pointer"
                          onClick={() =>
                            void runAction("Pop stash", async () => {
                              await request(`/api/vcs/stash/${st.index}/pop`, { method: "POST" })
                              await refreshStashes()
                            })
                          }
                        >
                          Pop
                        </button>
                        <button
                          type="button"
                          class="rounded border border-red-500/40 px-1 text-red-400 cursor-pointer"
                          onClick={() =>
                            void runAction("Drop stash", async () => {
                              await request(`/api/vcs/stash/${st.index}`, { method: "DELETE" })
                              await refreshStashes()
                            })
                          }
                        >
                          ×
                        </button>
                      </div>
                    )}
                  </For>
                </div>
              </div>
            </Show>
          </Show>
        </div>
      )}
    </Show>
  )
}
