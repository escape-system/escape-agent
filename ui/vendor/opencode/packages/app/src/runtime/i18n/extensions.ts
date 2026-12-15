import { useLanguage } from "@/runtime/i18n/language"

const EN = {
  "acp.pool.title": "Account Pool (ToS-Safe Sandboxes)",
  "acp.pool.hint": "Each profile runs its own isolated `agy acp` directory. Auto-rotates cleanly on rate limit or quota exhaustion.",
  "acp.pool.active": "Active",
  "acp.pool.cooling": "Cooling {{seconds}}s",
  "acp.pool.rotate": "Rotate account",
  "acp.pool.addButton": "Add profile",
  "acp.pool.idPlaceholder": "Profile ID (e.g. work)",
  "acp.pool.labelPlaceholder": "Display label (optional)",
  "acp.pool.create": "Save profile",
  "acp.pool.remove": "Remove profile",
  "acp.pool.switchedToast": "Switched active Antigravity profile",
  "acp.console.title": "Live ACP Console",
  "acp.console.open": "Open console",
  "acp.console.hide": "Hide console",
  "acp.console.newSession": "New ACP session",
  "acp.console.cwdPlaceholder": "Working directory (e.g. /workspace)",
  "acp.console.modeLabel": "Approval mode",
  "acp.console.promptPlaceholder": "Send prompt via official ACP...",
  "acp.console.send": "Send",
  "acp.console.stop": "Cancel turn",
  "acp.console.empty": "Start an ACP session above to stream live plans, reasoning, and tool calls.",
  "acp.console.streaming": "Streaming",
  "flags.title": "Execution Flags",
  "flags.complex.label": "Complex",
  "flags.complex.off": "Basic",
  "flags.complex.level1": "L1 · Light",
  "flags.complex.level2": "L2 · Orchestrator",
  "flags.complex.level3": "L3 · Deep",
  "flags.complex.level4": "L4 · Max",
  "flags.complex.depth": "Max depth {{depth}}",
  "flags.complex.tooltip": "Controls subagent tree depth and root delegation discipline.",
  "flags.heavy.subagent": "Heavy Agent",
  "flags.heavy.subagentTip": "Allow spawning `heavy` whole-file worker subagents (120 steps).",
  "flags.heavy.main": "Heavy Main",
  "flags.heavy.mainTip": "Run primary agent in whole-file mode when direct tools are active (Basic / Complex L1); at Complex L2–L4 root stays strictly orchestrated via `organizer` and prefers `heavy` workers.",
  "flags.on": "On",
  "flags.off": "Off",
  "flags.tree.heavyWorker": "WHOLE READ",
  "flags.tree.complexBadge": "Complex L{{level}}",
  "models.heavy.title": "Heavy worker model",
  "models.heavy.description": "Model used by the `heavy` whole-file worker (120 steps, untruncated file reads). Automatic fallback stays off.",
  "models.heavy.inherit": "Inherit parent / default model",
  "acp.provider.name": "Google Antigravity",
  "acp.provider.note": "Installs the official `agy` CLI and connects isolated ToS-safe ACP profiles.",
  "acp.provider.manage": "Manage",
  "acp.provider.profilesBadge": "{{count}} profiles",
  "acp.provider.setupNoticeTitle": "Official `agy` CLI Installation & Isolation",
  "acp.provider.setupNoticeBody": "Connecting installs and launches the official `agy` CLI inside an isolated directory. Each account keeps its own sandboxed `agy acp` profile instead of proxying consumer OAuth tokens.",
  "acp.provider.installAndConnect": "Install agy & Connect",
  "session.retry.now": "Retry now",
  "session.working.delegates": "Delegates working",
} as const

const TR: Partial<Record<keyof typeof EN, string>> = {
  "acp.pool.title": "Hesap Havuzu (ToS Uyumlu Yalıtım)",
  "acp.pool.hint": "Her profil kendi yalıtılmış `agy acp` dizinini kullanır. Kota veya hız limitinde otomatik hesap döndürür.",
  "acp.pool.active": "Aktif",
  "acp.pool.cooling": "Bekleme {{seconds}}sn",
  "acp.pool.rotate": "Hesap değiştir",
  "acp.pool.addButton": "Profil ekle",
  "acp.pool.idPlaceholder": "Profil kimliği (ör. work)",
  "acp.pool.labelPlaceholder": "Görünür ad (isteğe bağlı)",
  "acp.pool.create": "Profili kaydet",
  "acp.pool.remove": "Profili kaldır",
  "acp.pool.switchedToast": "Aktif Antigravity profili değiştirildi",
  "acp.console.title": "Canlı ACP Konsolu",
  "acp.console.open": "Konsolu aç",
  "acp.console.hide": "Konsolu gizle",
  "acp.console.newSession": "Yeni ACP oturumu",
  "acp.console.cwdPlaceholder": "Çalışma dizini (ör. /workspace)",
  "acp.console.modeLabel": "Onay modu",
  "acp.console.promptPlaceholder": "Resmi ACP üzerinden mesaj gönder...",
  "acp.console.send": "Gönder",
  "acp.console.stop": "Durdur",
  "acp.console.empty": "Canlı plan, akıl yürütme ve araç çağrılarını akıtmak için bir ACP oturumu başlatın.",
  "acp.console.streaming": "Akış aktif",
  "flags.title": "Çalışma Bayrakları",
  "flags.complex.label": "Complex",
  "flags.complex.off": "Basit",
  "flags.complex.level1": "S1 · Hafif",
  "flags.complex.level2": "S2 · Orkestratör",
  "flags.complex.level3": "S3 · Derin",
  "flags.complex.level4": "S4 · Maks",
  "flags.complex.depth": "Maks derinlik {{depth}}",
  "flags.complex.tooltip": "Alt ajan ağaç derinliğini ve kök delege disiplinini ayarlar.",
  "flags.heavy.subagent": "Heavy Ajan",
  "flags.heavy.subagentTip": "Bütün dosya okuyan `heavy` alt ajanlarını başlatmaya izin ver (120 adım).",
  "flags.heavy.main": "Heavy Ana Mod",
  "flags.heavy.mainTip": "Doğrudan araçların açık olduğu modlarda (Basit / Complex S1) ana ajanı bütün-dosya modunda çalıştırır; Complex S2–S4 seviyelerinde kök yine `organizer` ile yönetilir ve `heavy` işçileri tercih edilir.",
  "flags.on": "Açık",
  "flags.off": "Kapalı",
  "flags.tree.heavyWorker": "BÜTÜN OKUMA",
  "flags.tree.complexBadge": "Complex S{{level}}",
  "models.heavy.title": "Heavy ajan modeli",
  "models.heavy.description": "Bütün-dosya okuyan `heavy` işçi ajanı (120 adım) için kullanılan model. Otomatik model atlama kapalıdır.",
  "models.heavy.inherit": "Üst / varsayılan modeli devral",
  "acp.provider.name": "Google Antigravity",
  "acp.provider.note": "Bağlandığınızda resmi `agy` CLI kurulur ve ToS uyumlu yalıtılmış ACP profilleri açılır.",
  "acp.provider.manage": "Yönet",
  "acp.provider.profilesBadge": "{{count}} profil",
  "acp.provider.setupNoticeTitle": "Resmi `agy` CLI Kurulumu ve Yalıtım",
  "acp.provider.setupNoticeBody": "Bu sağlayıcıyı bağlamak cihazınıza resmi `agy` CLI çalışma zamanını indirip kuracaktır. Tüketici OAuth proxy'si yerine her hesap kendi yalıtılmış `agy acp` profil dizininde çalıştırılır (ToS uyumlu).",
  "acp.provider.installAndConnect": "agy Kur ve Bağlan",
  "session.retry.now": "Şimdi dene",
  "session.working.delegates": "Alt ajanlar çalışıyor",
}

export type ExtKey = keyof typeof EN

export function formatExt(
  locale: string,
  key: ExtKey,
  params?: Record<string, string | number>,
): string {
  const isTr = locale.toLowerCase().startsWith("tr")
  let text: string = (isTr ? TR[key] : undefined) ?? EN[key]
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      text = text.replaceAll(`{{${k}}}`, String(v))
    }
  }
  return text
}

export function useExtText() {
  const language = useLanguage()
  return (key: ExtKey, params?: Record<string, string | number>) => formatExt(language.locale(), key, params)
}
