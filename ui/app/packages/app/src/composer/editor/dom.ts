function getNodeLength(node: Node): number {
  if (node.nodeType === Node.ELEMENT_NODE && (node as HTMLElement).tagName === "BR") return 1

  return (node.textContent ?? "").replace(/\u200B/g, "").length
}

/**
 * Counts the caret offset inside `editor`, treating `<br>` elements as single newline
 * characters and keeping mention pill text lengths consistent with `parseComposerEditor`.
 */
export function getCursorPosition(editor: HTMLElement): number {
  const selection = window.getSelection()

  if (!selection?.rangeCount || !editor.contains(selection.anchorNode)) {
    let total = 0
    for (const child of editor.childNodes) total += getNodeLength(child)
    return total
  }

  const anchorNode = selection.anchorNode!
  const anchorOffset = selection.anchorOffset

  let offset = 0
  let done = false

  const walk = (node: Node) => {
    if (done) return

    if (node === anchorNode) {
      if (node.nodeType === Node.TEXT_NODE) {
        offset += (node.textContent ?? "").slice(0, anchorOffset).replace(/\u200B/g, "").length
      } else {
        const limit = Math.min(anchorOffset, node.childNodes.length)
        for (let i = 0; i < limit; i += 1) {
          offset += getNodeLength(node.childNodes[i]!)
        }
      }
      done = true
      return
    }

    if (node.nodeType === Node.TEXT_NODE) {
      offset += (node.textContent ?? "").replace(/\u200B/g, "").length
      return
    }

    if (node.nodeType === Node.ELEMENT_NODE) {
      const element = node as HTMLElement
      if (element.tagName === "BR") {
        offset += 1
        return
      }
      if (element.dataset.mention) {
        offset += (element.textContent ?? "").replace(/\u200B/g, "").length
        return
      }
      for (const child of element.childNodes) {
        walk(child)
        if (done) return
      }
    }
  }

  for (const child of editor.childNodes) {
    walk(child)
    if (done) break
  }

  return offset
}

export function setCursorPosition(parent: HTMLElement, position: number) {
  let remaining = position
  let node = parent.firstChild

  while (node) {
    const length = getNodeLength(node)
    const isText = node.nodeType === Node.TEXT_NODE
    const isPill = node.nodeType === Node.ELEMENT_NODE && !!(node as HTMLElement).dataset.mention
    const isBreak = node.nodeType === Node.ELEMENT_NODE && (node as HTMLElement).tagName === "BR"

    if (isText && remaining <= length) {
      const range = document.createRange()
      const selection = window.getSelection()
      range.setStart(node, remaining)
      range.collapse(true)
      selection?.removeAllRanges()
      selection?.addRange(range)

      return
    }

    if ((isPill || isBreak) && remaining <= length) {
      const range = document.createRange()
      const selection = window.getSelection()

      if (remaining === 0) {
        range.setStartBefore(node)
      }

      if (remaining > 0 && isPill) {
        range.setStartAfter(node)
      }

      if (remaining > 0 && isBreak) {
        const next = node.nextSibling

        if (next && next.nodeType === Node.TEXT_NODE) {
          range.setStart(next, 0)
        }

        if (!next || next.nodeType !== Node.TEXT_NODE) {
          range.setStartAfter(node)
        }
      }

      range.collapse(true)
      selection?.removeAllRanges()
      selection?.addRange(range)

      return
    }

    remaining -= length
    node = node.nextSibling
  }

  const fallbackRange = document.createRange()
  const fallbackSelection = window.getSelection()
  const last = parent.lastChild

  if (last && last.nodeType === Node.TEXT_NODE) {
    const len = last.textContent ? last.textContent.length : 0
    fallbackRange.setStart(last, len)
  }

  if (!last || last.nodeType !== Node.TEXT_NODE) {
    fallbackRange.selectNodeContents(parent)
  }

  fallbackRange.collapse(false)
  fallbackSelection?.removeAllRanges()
  fallbackSelection?.addRange(fallbackRange)
}
