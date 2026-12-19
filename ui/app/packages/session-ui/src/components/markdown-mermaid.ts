let sequence = 0

export async function renderMermaidSvg(source: string) {
  const pele = await import("pele/lazy")

  if (!pele.detectType(source)) return

  const font =
    getComputedStyle(document.documentElement).getPropertyValue("--font-family-sans").trim() ||
    "ui-sans-serif, system-ui, sans-serif"

  const result = await pele.renderAsync(source, {
    idPrefix: `markdown-mermaid-${sequence++}-`,
    // Pele sizes boxes from measured label widths, so it must measure the font the CSS applies.
    fontFamily: font,
    fontSize: 14,
    images: false,
    linkRel: "noopener noreferrer",
  })

  return result.svg
}

export async function detectMermaidType(source: string) {
  const pele = await import("pele/lazy")
  return pele.detectType(source)
}
