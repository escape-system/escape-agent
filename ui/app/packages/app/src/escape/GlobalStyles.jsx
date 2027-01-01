// Escape Agent — global visual system.
//
// The palette lives in the theme (`@escape/ui/theme/themes/oc-2.json`).
// Surface rules are split across `./styles` so each stylesheet stays small.
// Component selectors stay on `data-component`/`data-slot` hooks, and layout
// is left to upstream so re-vendoring stays a small diff.

import "./styles/base.css"
import "./styles/shell.css"
import "./styles/surfaces.css"
import "./styles/connect.css"
import "./styles/about.css"
import "./styles/deploy.css"
import "./styles/agents.css"
import "./styles/mobile.css"

export function GlobalStyles() {
  return null
}

export default GlobalStyles
