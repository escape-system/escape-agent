import en from "./en"

type Keys = keyof typeof en

import { zht_01 } from "./zht-01"
import { zht_02 } from "./zht-02"
import { zht_03 } from "./zht-03"

export const dict = {
  ...zht_01,
  ...zht_02,
  ...zht_03,
} satisfies Partial<Record<Keys, string>>
