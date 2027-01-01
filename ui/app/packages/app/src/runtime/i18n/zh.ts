import en from "./en"

type Keys = keyof typeof en

import { zh_01 } from "./zh-01"
import { zh_02 } from "./zh-02"
import { zh_03 } from "./zh-03"

export const dict = {
  ...zh_01,
  ...zh_02,
  ...zh_03,
} satisfies Partial<Record<Keys, string>>

export default dict
