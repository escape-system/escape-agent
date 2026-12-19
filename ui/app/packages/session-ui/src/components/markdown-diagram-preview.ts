// Interactive fullscreen vector SVG diagram lightbox ported from upstream
// opencode `diagram-preview.tsx`, enhanced with 2-finger touch pinch-zoom,
// theme tokens, Copy SVG, and Download SVG.

const STEP = Math.SQRT2
const ARROW_PAN = 0.15
const MIN_SCALE = 0.2
const MAX_SCALE = 8
const FIT_MAX = 2
const KEEP_VISIBLE = 64

type ViewState = { scale: number; x: number; y: number }

export function serializeDiagramSvg(svg: SVGSVGElement): string {
  const clone = svg.cloneNode(true) as SVGSVGElement
  if (!clone.getAttribute("xmlns")) clone.setAttribute("xmlns", "http://www.w3.org/2000/svg")
  return new XMLSerializer().serializeToString(clone)
}

export function downloadTextFile(filename: string, content: string, mime: string) {
  const blob = new Blob([content], { type: mime })
  const url = URL.createObjectURL(blob)
  const link = document.createElement("a")
  link.href = url
  link.download = filename
  document.body.appendChild(link)
  link.click()
  link.remove()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}

function naturalSvgSize(svg: SVGSVGElement): { width: number; height: number } {
  const attrW = svg.width?.baseVal?.value || 0
  const attrH = svg.height?.baseVal?.value || 0
  if (attrW > 0 && attrH > 0) return { width: attrW, height: attrH }
  const vb = svg.viewBox?.baseVal
  if (vb && vb.width > 0 && vb.height > 0) return { width: vb.width, height: vb.height }
  const rect = svg.getBoundingClientRect()
  return { width: Math.max(rect.width, 320), height: Math.max(rect.height, 200) }
}

function wheelPixels(event: WheelEvent, delta: number) {
  if (event.deltaMode === 1) return delta * 16
  if (event.deltaMode === 2) return delta * window.innerHeight
  return delta
}

function wheelZoomFactor(pixels: number) {
  const clamped = Math.max(-200, Math.min(200, pixels))
  return Math.exp(-clamped * 0.0025)
}

function arrowDirection(key: string) {
  if (key === "ArrowLeft") return { x: 1, y: 0 }
  if (key === "ArrowRight") return { x: -1, y: 0 }
  if (key === "ArrowUp") return { x: 0, y: 1 }
  if (key === "ArrowDown") return { x: 0, y: -1 }
  return undefined
}

function createToolbarButton(label: string, title: string, onClick: () => void, slot?: string) {
  const btn = document.createElement("button")
  btn.type = "button"
  btn.textContent = label
  btn.title = title
  btn.setAttribute("aria-label", title)
  if (slot) btn.dataset.slot = slot
  btn.addEventListener("click", (event) => {
    event.stopPropagation()
    onClick()
  })
  return btn
}

export function openDiagramLightbox(sourceSvg: SVGSVGElement) {
  if (typeof document === "undefined") return
  const opener = document.activeElement instanceof HTMLElement ? document.activeElement : null
  const svg = sourceSvg.cloneNode(true) as SVGSVGElement
  const natural = naturalSvgSize(sourceSvg)
  svg.style.maxWidth = "none"
  svg.style.display = "block"

  let fitScale = 1
  let view: ViewState = { scale: 1, x: 0, y: 0 }
  const pointers = new Map<number, { x: number; y: number }>()
  let lastPinchDist = 0
  let panned = false
  let startedOnBackdrop = false

  const backdrop = document.createElement("div")
  backdrop.dataset.component = "markdown-diagram-lightbox"
  backdrop.setAttribute("role", "dialog")
  backdrop.setAttribute("aria-modal", "true")
  backdrop.setAttribute("aria-label", "Diagram preview")

  const stage = document.createElement("div")
  stage.dataset.slot = "diagram-lightbox-stage"

  const canvas = document.createElement("div")
  canvas.dataset.slot = "diagram-lightbox-canvas"
  canvas.appendChild(svg)
  stage.appendChild(canvas)

  const controls = document.createElement("div")
  controls.dataset.slot = "diagram-lightbox-controls"

  const levelBtn = createToolbarButton("100%", "Zoom to fit (0)", () => reset(), "diagram-lightbox-level")

  const clampPan = (next: ViewState): ViewState => {
    const drawW = natural.width * fitScale * next.scale
    const drawH = natural.height * fitScale * next.scale
    const reachX = Math.max(0, (stage.clientWidth + drawW) / 2 - Math.min(KEEP_VISIBLE, drawW))
    const reachY = Math.max(0, (stage.clientHeight + drawH) / 2 - Math.min(KEEP_VISIBLE, drawH))
    return {
      scale: next.scale,
      x: Math.max(-reachX, Math.min(reachX, next.x)),
      y: Math.max(-reachY, Math.min(reachY, next.y)),
    }
  }

  const apply = (next: ViewState) => {
    view = clampPan(next)
    canvas.style.transform = `translate3d(${view.x}px, ${view.y}px, 0) scale(${view.scale})`
    levelBtn.textContent = `${Math.round(view.scale * fitScale * 100)}%`
    backdrop.toggleAttribute("data-zoomed", view.scale > 1.001)
  }

  const zoomAbout = (factor: number, cx = 0, cy = 0) => {
    const minZoom = Math.min(1, MIN_SCALE / fitScale)
    const maxZoom = Math.max(1, MAX_SCALE / fitScale)
    const nextScale = Math.max(minZoom, Math.min(maxZoom, view.scale * factor))
    if (nextScale === view.scale) return
    const ratio = nextScale / view.scale
    apply({
      scale: nextScale,
      x: cx - (cx - view.x) * ratio,
      y: cy - (cy - view.y) * ratio,
    })
  }

  const reset = () => apply({ scale: 1, x: 0, y: 0 })

  const fit = () => {
    const padX = Math.max(24, Math.min(72, stage.clientWidth * 0.06))
    const padY = 96
    const roomW = Math.max(120, stage.clientWidth - padX)
    const roomH = Math.max(120, stage.clientHeight - padY)
    fitScale = Math.min(FIT_MAX, roomW / Math.max(1, natural.width + 32), roomH / Math.max(1, natural.height + 32))
    svg.style.width = `${natural.width * fitScale}px`
    svg.style.height = `${natural.height * fitScale}px`
    apply(view)
  }

  const stagePoint = (clientX: number, clientY: number) => {
    const rect = stage.getBoundingClientRect()
    return { x: clientX - rect.left - rect.width / 2, y: clientY - rect.top - rect.height / 2 }
  }

  const copySvgBtn = createToolbarButton("Copy SVG", "Copy SVG markup", () => {
    const markup = serializeDiagramSvg(sourceSvg)
    void navigator.clipboard?.writeText(markup).then(() => {
      copySvgBtn.textContent = "Copied"
      setTimeout(() => {
        copySvgBtn.textContent = "Copy SVG"
      }, 1500)
    })
  })

  const saveSvgBtn = createToolbarButton("SVG ↓", "Download SVG file", () => {
    downloadTextFile("diagram.svg", serializeDiagramSvg(sourceSvg), "image/svg+xml;charset=utf-8")
  })

  const closeBtn = createToolbarButton("✕", "Close (Escape)", () => close(), "diagram-lightbox-close")
  const divider = document.createElement("span")
  divider.dataset.slot = "diagram-lightbox-divider"

  controls.append(
    createToolbarButton("−", "Zoom out (-)", () => zoomAbout(1 / STEP)),
    levelBtn,
    createToolbarButton("+", "Zoom in (+)", () => zoomAbout(STEP)),
    divider,
    copySvgBtn,
    saveSvgBtn,
    closeBtn,
  )

  backdrop.append(stage, controls)
  document.body.append(backdrop)
  fit()
  closeBtn.focus({ preventScroll: true })

  const onResize = () => fit()
  const onWheel = (event: WheelEvent) => {
    event.preventDefault()
    event.stopPropagation()
    const modZoom = event.ctrlKey || event.metaKey
    if (modZoom || (!event.shiftKey && Math.abs(event.deltaX) < Math.abs(event.deltaY) * 0.5)) {
      const pt = stagePoint(event.clientX, event.clientY)
      zoomAbout(wheelZoomFactor(wheelPixels(event, event.deltaY)), pt.x, pt.y)
      return
    }
    const dx = event.shiftKey && event.deltaX === 0 ? event.deltaY : event.deltaX
    const dy = event.shiftKey && event.deltaX === 0 ? 0 : event.deltaY
    apply({ scale: view.scale, x: view.x - wheelPixels(event, dx), y: view.y - wheelPixels(event, dy) })
  }

  const onPointerDown = (event: PointerEvent) => {
    startedOnBackdrop = event.target === stage
    panned = false
    pointers.set(event.pointerId, { x: event.clientX, y: event.clientY })
    stage.setPointerCapture?.(event.pointerId)
    if (pointers.size === 2) {
      const [a, b] = Array.from(pointers.values())
      lastPinchDist = Math.hypot(b.x - a.x, b.y - a.y)
    }
    stage.toggleAttribute("data-dragging", pointers.size === 1)
  }

  const onPointerMove = (event: PointerEvent) => {
    const prev = pointers.get(event.pointerId)
    if (!prev) return
    pointers.set(event.pointerId, { x: event.clientX, y: event.clientY })

    if (pointers.size === 2) {
      const [a, b] = Array.from(pointers.values())
      const dist = Math.hypot(b.x - a.x, b.y - a.y)
      if (lastPinchDist > 8 && dist > 8) {
        const mid = stagePoint((a.x + b.x) / 2, (a.y + b.y) / 2)
        zoomAbout(dist / lastPinchDist, mid.x, mid.y)
        panned = true
      }
      lastPinchDist = dist
      return
    }

    const dx = event.clientX - prev.x
    const dy = event.clientY - prev.y
    if (Math.abs(dx) > 1 || Math.abs(dy) > 1) panned = true
    apply({ scale: view.scale, x: view.x + dx, y: view.y + dy })
  }

  const onPointerUp = (event: PointerEvent) => {
    pointers.delete(event.pointerId)
    if (pointers.size < 2) lastPinchDist = 0
    stage.toggleAttribute("data-dragging", pointers.size === 1)
    try {
      if (stage.hasPointerCapture?.(event.pointerId)) stage.releasePointerCapture(event.pointerId)
    } catch {
      // ignore lost capture
    }
  }

  const onDblClick = (event: MouseEvent) => {
    if (view.scale > 1.05) {
      reset()
      return
    }
    const pt = stagePoint(event.clientX, event.clientY)
    zoomAbout(Math.max(2, 1 / fitScale), pt.x, pt.y)
  }

  const onStageClick = (event: MouseEvent) => {
    if (startedOnBackdrop && !panned && event.target === stage) close()
  }

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === "Escape") {
      event.preventDefault()
      event.stopPropagation()
      // Match upstream `diagram-preview.tsx`: first Escape zooms out to fit, second closes.
      if (view.scale > 1.05) reset()
      else close()
      return
    }
    const bare = !event.metaKey && !event.ctrlKey && !event.altKey
    const arrow = bare ? arrowDirection(event.key) : undefined
    if (arrow) {
      event.preventDefault()
      event.stopPropagation()
      const factor = event.shiftKey ? 1 : ARROW_PAN
      apply({
        scale: view.scale,
        x: view.x + arrow.x * factor * stage.clientWidth,
        y: view.y + arrow.y * factor * stage.clientHeight,
      })
      return
    }
    if (event.key === "0") {
      event.preventDefault()
      event.stopPropagation()
      reset()
    } else if (event.key === "+" || event.key === "=") {
      event.preventDefault()
      event.stopPropagation()
      zoomAbout(STEP)
    } else if (event.key === "-" || event.key === "_") {
      event.preventDefault()
      event.stopPropagation()
      zoomAbout(1 / STEP)
    }
  }

  const close = () => {
    window.removeEventListener("keydown", onKeyDown, true)
    window.removeEventListener("resize", onResize)
    stage.removeEventListener("wheel", onWheel)
    stage.removeEventListener("pointerdown", onPointerDown)
    stage.removeEventListener("pointermove", onPointerMove)
    stage.removeEventListener("pointerup", onPointerUp)
    stage.removeEventListener("pointercancel", onPointerUp)
    stage.removeEventListener("lostpointercapture", onPointerUp)
    stage.removeEventListener("dblclick", onDblClick)
    stage.removeEventListener("click", onStageClick)
    backdrop.remove()
    if (opener?.isConnected) opener.focus({ preventScroll: true })
  }

  window.addEventListener("keydown", onKeyDown, true)
  window.addEventListener("resize", onResize)
  stage.addEventListener("wheel", onWheel, { passive: false })
  stage.addEventListener("pointerdown", onPointerDown)
  stage.addEventListener("pointermove", onPointerMove)
  stage.addEventListener("pointerup", onPointerUp)
  stage.addEventListener("pointercancel", onPointerUp)
  stage.addEventListener("lostpointercapture", onPointerUp)
  stage.addEventListener("dblclick", onDblClick)
  stage.addEventListener("click", onStageClick)
}
