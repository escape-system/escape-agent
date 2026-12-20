import { afterEach, describe, expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createComposerAttachments, MAX_INLINE_BYTES, prepareInlineImage } from "./attachments"
import type { ComposerPrompt } from "../types"

const originalCreateImageBitmap = globalThis.createImageBitmap
const originalOffscreenCanvas = globalThis.OffscreenCanvas

function restoreGlobals() {
  if (originalCreateImageBitmap === undefined) {
    Reflect.deleteProperty(globalThis, "createImageBitmap")
  } else {
    globalThis.createImageBitmap = originalCreateImageBitmap
  }

  if (originalOffscreenCanvas === undefined) {
    Reflect.deleteProperty(globalThis, "OffscreenCanvas")
  } else {
    globalThis.OffscreenCanvas = originalOffscreenCanvas
  }
}

function mockImagePipeline(input: {
  width: number
  height: number
  encode: (type: string, quality: number, width: number, height: number) => Blob | null | Promise<Blob | null>
}) {
  const draws: Array<{ width: number; height: number }> = []
  const encodes: Array<{ type: string; quality: number; width: number; height: number }> = []
  let closed = 0

  globalThis.createImageBitmap = (async () => ({
    width: input.width,
    height: input.height,
    close() {
      closed++
    },
  })) as unknown as typeof globalThis.createImageBitmap

  globalThis.OffscreenCanvas = class MockOffscreenCanvas {
    width: number
    height: number

    constructor(width: number, height: number) {
      this.width = width
      this.height = height
    }

    getContext() {
      return {
        drawImage: (_bitmap: unknown, _x: number, _y: number, width: number, height: number) => {
          draws.push({ width, height })
        },
      }
    }

    async convertToBlob(options?: { type?: string; quality?: number }) {
      const type = options?.type ?? "image/png"
      const quality = options?.quality ?? 1
      encodes.push({ type, quality, width: this.width, height: this.height })

      return input.encode(type, quality, this.width, this.height)
    }
  } as unknown as typeof globalThis.OffscreenCanvas

  return { draws, encodes, closed: () => closed }
}

function makeFile(size: number, name: string, type: string) {
  return new File([new Uint8Array(size)], name, { type, lastModified: 1234 })
}

function makeHarness(input: {
  getPathForFile?: (file: File) => string
  local?: boolean
  image?: boolean
}) {
  let prompt: ComposerPrompt = []
  const uploads: File[] = []
  const errors: unknown[] = []
  const editor = document.createElement("div")

  const attachments = createRoot(() =>
    createComposerAttachments({
      directory: () => "/repo",
      destination: () => ({
        input: { image: input.image ?? true, pdf: true },
        local: input.local ?? true,
        upload: async (file) => {
          uploads.push(file)

          return `/tmp/uploads/${file.name}`
        },
      }),
      isDialogActive: () => false,
      duplicate() {},
      onError: (error) => errors.push(error),
      onUploadError: (error) => errors.push(error),
      getPathForFile: input.getPathForFile,
      store: async (file) => ({ id: `blob:${file.size}:${file.type}`, url: `blob:mock/${file.name}` }),
      capture: () => ({
        current: () => prompt,
        cursor: () => 0,
        set: (next) => {
          prompt = next
        },
      }),
      editor: () => editor,
      focusEditor() {},
      addPart: () => true,
      setDraggingType() {},
    }),
  )

  return { attachments, prompt: () => prompt, uploads, errors }
}

afterEach(restoreGlobals)

describe("composer attachment compression and inline cap", () => {
  test("MAX_INLINE_BYTES is aligned to 10 MiB", () => {
    expect(MAX_INLINE_BYTES).toBe(10 * 1024 * 1024)
  })

  test("leaves small raster images untouched when <= 1.5 MiB and <= 2048px", async () => {
    const pipeline = mockImagePipeline({
      width: 1600,
      height: 1200,
      encode: () => new Blob([new Uint8Array(10)], { type: "image/webp" }),
    })

    const file = makeFile(512, "small.png", "image/png")
    const result = await prepareInlineImage(file, "image/png")

    expect(result.file).toBe(file)
    expect(result.mime).toBe("image/png")
    expect(pipeline.encodes).toEqual([])
    expect(pipeline.closed()).toBe(1)
  })

  test("falls back cleanly without createImageBitmap so non-DOM tests keep working", async () => {
    Reflect.deleteProperty(globalThis, "createImageBitmap")
    const small = makeFile(256, "tiny.png", "image/png")
    const smallResult = await prepareInlineImage(small, "image/png")
    expect(smallResult.file).toBe(small)
    expect(smallResult.mime).toBe("image/png")

    const oversized = makeFile(MAX_INLINE_BYTES + 1, "huge.png", "image/png")
    const harness = makeHarness({ getPathForFile: (file) => `/abs/${file.name}`, local: true })
    await harness.attachments.addAttachments([oversized])

    expect(harness.errors).toEqual([])
    expect(harness.prompt()).toEqual([
      expect.objectContaining({ type: "path", filename: "huge.png", mime: "image/png", path: "/abs/huge.png" }),
    ])
  })

  test("skips animated gif, svg, and pdf", async () => {
    const pipeline = mockImagePipeline({
      width: 4096,
      height: 4096,
      encode: () => new Blob([new Uint8Array(10)], { type: "image/webp" }),
    })

    for (const [name, mime] of [
      ["anim.gif", "image/gif"],
      ["vec.svg", "image/svg+xml"],
      ["doc.pdf", "application/pdf"],
    ] as const) {
      const file = makeFile(2 * 1024 * 1024, name, mime)
      const result = await prepareInlineImage(file, mime)
      expect(result.file).toBe(file)
      expect(result.mime).toBe(mime)
    }

    expect(pipeline.encodes).toEqual([])
  })

  test("scales large raster images to <= 2048px, tries webp 0.85 and jpeg 0.82, and picks the smaller output", async () => {
    const pipeline = mockImagePipeline({
      width: 4096,
      height: 2048,
      encode: (type) =>
        new Blob([new Uint8Array(type === "image/jpeg" ? 120_000 : 240_000)], {
          type,
        }),
    })

    const file = makeFile(4 * 1024 * 1024, "wide.png", "image/png")
    const result = await prepareInlineImage(file, "image/png")

    expect(pipeline.draws).toEqual([{ width: 2048, height: 1024 }])
    expect(pipeline.encodes).toEqual([
      { type: "image/webp", quality: 0.85, width: 2048, height: 1024 },
      { type: "image/jpeg", quality: 0.82, width: 2048, height: 1024 },
    ])
    expect(result.mime).toBe("image/jpeg")
    expect(result.file.type).toBe("image/jpeg")
    expect(result.file.size).toBe(120_000)
    expect(result.file.name).toBe("wide.png")
    expect(pipeline.closed()).toBe(1)
  })

  test("uses the actual blob mime when encoder falls back to another format", async () => {
    mockImagePipeline({
      width: 3000,
      height: 2000,
      encode: (type) =>
        type === "image/webp"
          ? new Blob([new Uint8Array(50_000)], { type: "image/png" })
          : new Blob([new Uint8Array(90_000)], { type: "image/jpeg" }),
    })

    const file = makeFile(2 * 1024 * 1024, "fallback.jpg", "image/jpeg")
    const result = await prepareInlineImage(file, "image/jpeg")

    expect(result.mime).toBe("image/png")
    expect(result.file.type).toBe("image/png")
    expect(result.file.size).toBe(50_000)
  })

  test("retries scaled to <= 1568px when the 2048px encode is still > 3.5 MiB", async () => {
    const pipeline = mockImagePipeline({
      width: 4000,
      height: 2000,
      encode: (type, _quality, width) => {
        if (width === 2048) {
          return new Blob([new Uint8Array(4 * 1024 * 1024)], { type })
        }

        return new Blob([new Uint8Array(type === "image/webp" ? 1_200_000 : 1_800_000)], { type })
      },
    })

    const file = makeFile(11 * 1024 * 1024, "retina.png", "image/png")
    const result = await prepareInlineImage(file, "image/png")

    expect(pipeline.draws).toEqual([
      { width: 2048, height: 1024 },
      { width: 1568, height: 784 },
    ])
    expect(result.mime).toBe("image/webp")
    expect(result.file.size).toBe(1_200_000)
  })

  test("keeps original when re-encoding does not shrink it and it is within limit", async () => {
    mockImagePipeline({
      width: 3000,
      height: 1500,
      encode: (type) => new Blob([new Uint8Array(3 * 1024 * 1024)], { type }),
    })

    const file = makeFile(1 * 1024 * 1024, "already-tight.png", "image/png")
    const result = await prepareInlineImage(file, "image/png")

    expect(result.file).toBe(file)
    expect(result.mime).toBe("image/png")
  })

  test("inlines an oversized >10 MiB screenshot once compressed under limit and preserves sourcePath", async () => {
    mockImagePipeline({
      width: 3840,
      height: 2160,
      encode: (type) => new Blob([new Uint8Array(type === "image/webp" ? 800_000 : 1_100_000)], { type }),
    })

    const original = makeFile(12 * 1024 * 1024, "4k.png", "image/png")
    const harness = makeHarness({
      getPathForFile: (file) => (file === original ? "/shots/4k.png" : ""),
    })

    await harness.attachments.addAttachments([original])

    expect(harness.errors).toEqual([])
    expect(harness.prompt()).toEqual([
      expect.objectContaining({
        type: "image",
        filename: "4k.png",
        sourcePath: "/shots/4k.png",
        mime: "image/webp",
        blob: { id: "blob:800000:image/webp", url: "blob:mock/4k.png" },
      }),
    ])
  })
})
