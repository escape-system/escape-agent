import en from "./en"

type Keys = keyof typeof en

import { ne_01 } from "./ne-01"
import { ne_02 } from "./ne-02"
import { ne_03 } from "./ne-03"

export const dict = {
  ...ne_01,
  ...ne_02,
  ...ne_03,
} satisfies Partial<Record<Keys, string>>
