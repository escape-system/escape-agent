import { describe, expect, test } from "bun:test"
import { classifyPtyFrame } from "./frames"

const decode = (bytes: Uint8Array) => new TextDecoder().decode(bytes)
const encode = (text: string) => {
  const bytes = new TextEncoder().encode(text)
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
}
const asText = (frame: ReturnType<typeof classifyPtyFrame>) =>
  frame.type === "output" ? decode(frame.data) : frame.type === "output-text" ? frame.text : undefined

describe("classifyPtyFrame", () => {
  test("binary frame starting with ESC is raw output bytes", () => {
    const frame = classifyPtyFrame(encode("\u001b]0;root@host: ~/project\u0007root@host:~# "), decode)
    expect(frame.type).toBe("output")
    expect(asText(frame)).toBe("\u001b]0;root@host: ~/project\u0007root@host:~# ")
    if (frame.type === "output") expect(frame.bytes).toBe(38)
  })

  test("protocol v2 treats NUL-prefixed binary frames as raw PTY output", () => {
    const raw = new Uint8Array([0, 0xe2, 0xa0, 0xbf, 65])
    const buf = raw.buffer.slice(raw.byteOffset, raw.byteOffset + raw.byteLength)
    const frame = classifyPtyFrame(buf, decode, { protocolV2: true })
    expect(frame.type).toBe("output")
    if (frame.type === "output") {
      expect(frame.bytes).toBe(5)
      expect(Array.from(frame.data)).toEqual([0, 0xe2, 0xa0, 0xbf, 65])
    }
  })

  test("protocol v2 parses Text JSON control frames including truncated flag", () => {
    expect(classifyPtyFrame('{"cursor":1024,"truncated":true}', decode, { protocolV2: true })).toEqual({
      type: "cursor",
      cursor: 1024,
      truncated: true,
    })
    expect(classifyPtyFrame('{"cursor":512}', decode, { protocolV2: true })).toEqual({
      type: "cursor",
      cursor: 512,
    })
    expect(classifyPtyFrame("not-json", decode, { protocolV2: true })).toEqual({ type: "ignore" })
  })

  test("legacy NUL-prefixed frame is the cursor control frame", () => {
    expect(classifyPtyFrame(encode('\u0000{"cursor":391}'), decode)).toEqual({ type: "cursor", cursor: 391 })
    expect(classifyPtyFrame(encode('\u0000{"cursor":900,"truncated":true}'), decode)).toEqual({
      type: "cursor",
      cursor: 900,
      truncated: true,
    })
    expect(classifyPtyFrame(encode("\u0000not json"), decode)).toEqual({ type: "ignore" })
    expect(classifyPtyFrame(encode('\u0000{"cursor":-1}'), decode)).toEqual({ type: "cursor", cursor: undefined })
    expect(classifyPtyFrame(encode('\u0000{"other":1}'), decode)).toEqual({ type: "cursor", cursor: undefined })
  })

  test("empty frame is ignored", () => {
    expect(classifyPtyFrame(new ArrayBuffer(0), decode)).toEqual({ type: "ignore" })
    expect(classifyPtyFrame("", decode, { protocolV2: true })).toEqual({ type: "ignore" })
  })

  test("legacy text frames report UTF-8 byte length (not UTF-16 code units)", () => {
    const sample = "⣿─" // 2 UTF-16 code units, 6 UTF-8 bytes
    const frame = classifyPtyFrame(sample, decode)
    expect(frame).toEqual({ type: "output-text", text: sample, bytes: 6 })
  })

  test("typed-array frame is classified without copying", () => {
    const bytes = new TextEncoder().encode("view-frame")
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
    const frame = classifyPtyFrame(view, decode, { protocolV2: true })
    expect(frame.type).toBe("output")
    if (frame.type === "output") {
      expect(frame.bytes).toBe(10)
      expect(decode(frame.data)).toBe("view-frame")
    }
  })
})
