import { WorkerPoolManager } from "@pierre/diffs/worker"
import DiffsWorkerUrl from "@pierre/diffs/worker/worker.js?worker&url"
import { highlightOptions } from "./index"

function createPool(lineDiffType: "none" | "word-line") {
  const pool = new WorkerPoolManager(
    {
      workerFactory: () => new Worker(DiffsWorkerUrl, { type: "module" }),
      // Keep the plain fallback pool single-worker so large reviews do not spin
      // up 4 simultaneous highlighting workers duplicating Shiki memory.
      poolSize: lineDiffType === "none" ? 1 : 2,
    },
    {
      ...highlightOptions,
      lineDiffType,
      // Pierre renders with the pool's options, not the viewer's, whenever the pool works. The "none" pool only
      // serves diffs above the large-file threshold, so it carries the plain-text fallback the viewer requests.
      ...(lineDiffType === "none" && { maxLineDiffLength: 0, tokenizeMaxLineLength: 1 }),
    },
  )

  void pool.initialize()

  return pool
}

let plain: WorkerPoolManager | undefined

let diff: WorkerPoolManager | undefined

export function getWorkerPool(lineDiffType: "none" | "word-line" = "word-line"): WorkerPoolManager | undefined {
  if (typeof window === "undefined") return

  if (lineDiffType === "none") {
    if (!plain) plain = createPool("none")

    return plain
  }

  if (!diff) diff = createPool("word-line")

  return diff
}
