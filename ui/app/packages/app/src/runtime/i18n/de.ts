import en from "./en"

type Keys = keyof typeof en

import { de_01 } from "./de-01"
import { de_02 } from "./de-02"
import { de_03 } from "./de-03"

export const dict = {
  ...de_01,
  ...de_02,
  ...de_03,
} satisfies Partial<Record<Keys, string>>
