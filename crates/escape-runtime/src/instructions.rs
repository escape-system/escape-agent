//! Hash-frozen instruction sources and their deltas.
//!
//! Order is most-shared → least-shared so the provider prompt cache prefix
//! stays stable:
//! code-mode → MCP → references → skills → discovery → builtins →
//! project-boxes → boxes → goal → session.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Canonical source ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceKind {
    CodeMode,
    Mcp,
    References,
    Skills,
    Discovery,
    Builtins,
    ProjectBoxes,
    Boxes,
    Goal,
    Session,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionSource {
    pub kind: SourceKind,
    pub key: String,
    pub text: String,
}

impl InstructionSource {
    #[must_use]
    pub fn new(kind: SourceKind, key: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            kind,
            key: key.into(),
            text: text.into(),
        }
    }

    #[must_use]
    pub fn hash(&self) -> String {
        hash_text(&self.text)
    }
}

/// Stable short hash used in `session.instructions.updated`.
#[must_use]
pub fn hash_text(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    escape_types::hex::encode(&digest[..8])
}

/// Render sources in canonical order. Empty sources are skipped; parts are
/// joined with a blank line (upstream `"\n\n"`).
#[must_use]
pub fn render(sources: &[InstructionSource]) -> String {
    let mut sorted: Vec<&InstructionSource> = sources
        .iter()
        .filter(|source| !source.text.trim().is_empty())
        .collect();
    sorted.sort_by(|left, right| {
        (left.kind, left.key.as_str()).cmp(&(right.kind, right.key.as_str()))
    });
    sorted
        .iter()
        .map(|source| source.text.trim_end())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The frozen instruction prefix plus per-key hashes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionSet {
    initial: String,
    hashes: BTreeMap<String, String>,
    sources: BTreeMap<String, InstructionSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstructionDelta {
    /// Changed keys → new hash; removed keys → `"removed"`.
    pub delta: BTreeMap<String, String>,
    /// Full new prefix when anything changed.
    pub text: Option<String>,
}

impl InstructionSet {
    #[must_use]
    pub fn new(sources: &[InstructionSource]) -> Self {
        Self {
            initial: render(sources),
            hashes: sources
                .iter()
                .map(|source| (source.key.clone(), source.hash()))
                .collect(),
            sources: sources
                .iter()
                .map(|source| (source.key.clone(), source.clone()))
                .collect(),
        }
    }

    #[must_use]
    pub fn initial(&self) -> &str {
        &self.initial
    }

    #[must_use]
    pub fn hashes(&self) -> &BTreeMap<String, String> {
        &self.hashes
    }

    #[must_use]
    pub fn source(&self, key: &str) -> Option<&InstructionSource> {
        self.sources.get(key)
    }

    /// Stabilize volatile sources (`date`, an already-established
    /// `oc/project-boxes` index, `oc/boxes`, and `oc/goal`) within an active
    /// epoch so UTC midnight rollovers or mid-epoch writes never bust the
    /// provider prompt cache unnecessarily.
    ///
    /// The `oc/project-boxes` pin holds while every key it rendered at epoch
    /// start is still live in the store. When a pinned project box is deleted,
    /// the fresh index replaces (or removes) it immediately without emitting a
    /// tail `<system-reminder>`.
    #[must_use]
    pub fn stabilize_epoch_sources(&self, next: &[InstructionSource]) -> Vec<InstructionSource> {
        self.stabilize_epoch_sources_with(next, self.project_box_pin_holds(next))
    }

    /// Stabilize volatile sources with an explicit `pin_project_boxes` decision.
    #[must_use]
    pub fn stabilize_epoch_sources_with(
        &self,
        next: &[InstructionSource],
        pin_project_boxes: bool,
    ) -> Vec<InstructionSource> {
        let mut out: Vec<InstructionSource> = Vec::with_capacity(next.len() + 2);
        for source in next {
            if source.key == "date"
                && let Some(pinned) = self.sources.get("date")
            {
                out.push(pinned.clone());
                continue;
            }
            if source.key == "oc/project-boxes" {
                if let Some(pinned) = self.sources.get("oc/project-boxes") {
                    if pin_project_boxes {
                        out.push(pinned.clone());
                    } else {
                        out.push(source.clone());
                    }
                }
                // If the epoch started without project boxes, keep the cached
                // initial prefix unchanged; tools still inspect project boxes.
                continue;
            }
            if source.key == "oc/goal" || source.key == "oc/boxes" {
                if let Some(pinned) = self.sources.get(&source.key) {
                    out.push(pinned.clone());
                }
                // When the epoch started without the source, keep it out of the
                // system prefix and deliver it via `epoch_supplement` so a
                // mid-session change does not bust the prompt cache.
                continue;
            }
            out.push(source.clone());
        }
        if pin_project_boxes
            && let Some(pinned_project_boxes) = self.sources.get("oc/project-boxes")
            && !out.iter().any(|source| source.key == "oc/project-boxes")
        {
            out.push(pinned_project_boxes.clone());
        }
        // When `oc/boxes` or `oc/goal` is absent from `next` (every box deleted/expired
        // or goal cleared), stop re-injecting the stale pin so the prefix clears once
        // and matches the cleared tail notice from `epoch_supplement`.
        out.sort_by(|left, right| {
            (left.kind, left.key.as_str()).cmp(&(right.kind, right.key.as_str()))
        });
        out
    }

    /// Whether the pinned `oc/project-boxes` block still matches `next`.
    #[must_use]
    pub fn project_box_pin_holds(&self, next: &[InstructionSource]) -> bool {
        let Some(pinned) = self.sources.get("oc/project-boxes") else {
            return true;
        };
        let Some(candidate) = next.iter().find(|source| source.key == "oc/project-boxes") else {
            return false;
        };
        let fresh: BTreeSet<&str> = rendered_box_keys(&candidate.text).collect();
        rendered_box_keys(&pinned.text).all(|key| fresh.contains(key))
    }

    /// Whether the pinned `oc/project-boxes` block still holds given every live
    /// project-box key currently in the store.
    #[must_use]
    pub fn project_box_pin_holds_with_live_keys(
        &self,
        next: &[InstructionSource],
        live_keys: &BTreeSet<String>,
    ) -> bool {
        if self.project_box_pin_holds(next) {
            return true;
        }
        let Some(pinned) = self.sources.get("oc/project-boxes") else {
            return true;
        };
        let keys: Vec<&str> = rendered_box_keys(&pinned.text).collect();
        !keys.is_empty() && keys.into_iter().all(|key| live_keys.contains(key))
    }

    /// Extract tail supplements for in-session `oc/boxes` and `oc/goal`
    /// changes within an active epoch so the model sees updated session/tree
    /// box state or goal state without mutating the cached system prefix.
    /// `oc/project-boxes` is initial-epoch only and never emits tail reminders.
    #[must_use]
    pub fn epoch_supplement(&self, next: &[InstructionSource]) -> Option<String> {
        let mut blocks = Vec::new();
        for key in ["oc/boxes", "oc/goal"] {
            if let Some(candidate) = next.iter().find(|source| source.key == key) {
                let changed = self
                    .sources
                    .get(key)
                    .is_none_or(|pinned| pinned.text != candidate.text);
                if changed {
                    blocks.push(candidate.text.trim().to_owned());
                }
            } else if let Some(pinned) = self.sources.get(key) {
                if key == "oc/boxes" {
                    blocks.push(empty_boxes_notice(&pinned.text));
                } else {
                    blocks.push("<goal status=\"cleared\"/>".to_owned());
                }
            }
        }
        if blocks.is_empty() {
            None
        } else {
            Some(format!(
                "<system-reminder>\n{}\n</system-reminder>",
                blocks.join("\n\n")
            ))
        }
    }

    /// Compute the delta to `next` without mutating self.
    #[must_use]
    pub fn delta(&self, next: &[InstructionSource]) -> InstructionDelta {
        let mut delta = BTreeMap::new();
        let mut next_hashes = BTreeMap::new();

        for source in next {
            let hash = source.hash();
            next_hashes.insert(source.key.clone(), hash.clone());
            if self.hashes.get(&source.key) != Some(&hash) {
                delta.insert(source.key.clone(), hash);
            }
        }
        for key in self.hashes.keys() {
            if !next_hashes.contains_key(key) {
                delta.insert(key.clone(), "removed".to_owned());
            }
        }

        let text = (!delta.is_empty()).then(|| render(next));
        InstructionDelta { delta, text }
    }

    /// Apply a delta and return it.
    pub fn commit(&mut self, next: &[InstructionSource]) -> InstructionDelta {
        let delta = self.delta(next);
        if !delta.delta.is_empty() {
            self.initial = render(next);
            self.hashes = next
                .iter()
                .map(|source| (source.key.clone(), source.hash()))
                .collect();
            self.sources = next
                .iter()
                .map(|source| (source.key.clone(), source.clone()))
                .collect();
        }
        delta
    }
}

/// Every box key rendered in `- [...] {key} ({size} chars)…` lines.
fn rendered_box_keys(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|line| {
        let trimmed = line.trim();
        let after_badge = trimmed.strip_prefix("- [")?.split_once("] ")?.1;
        let key = after_badge.split(" (").next()?.trim();
        (!key.is_empty()).then_some(key)
    })
}

fn empty_boxes_notice(pinned_text: &str) -> String {
    if let Some(start) = pinned_text.find("root=\"") {
        let rest = &pinned_text[start + 6..];
        if let Some(end) = rest.find('"') {
            return format!("<boxes root=\"{}\" status=\"empty\"/>", &rest[..end]);
        }
    }
    "<boxes status=\"empty\"/>".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(kind: SourceKind, key: &str, text: &str) -> InstructionSource {
        InstructionSource::new(kind, key, text)
    }

    #[test]
    fn renders_in_canonical_order() {
        let rendered = render(&[
            source(SourceKind::Session, "session/a", "SESSION"),
            source(SourceKind::CodeMode, "core/codemode", "CODEMODE"),
            source(SourceKind::Skills, "core/skill-guidance", "SKILLS"),
            source(SourceKind::Builtins, "core/builtins", "BUILTINS"),
        ]);
        assert_eq!(rendered, "CODEMODE\n\nSKILLS\n\nBUILTINS\n\nSESSION");
    }

    #[test]
    fn empty_sources_are_skipped() {
        assert_eq!(
            render(&[
                source(SourceKind::Mcp, "mcp", "  "),
                source(SourceKind::Discovery, "discovery", "AGENTS"),
            ]),
            "AGENTS"
        );
    }

    #[test]
    fn delta_reports_added_changed_and_removed() {
        let mut set = InstructionSet::new(&[
            source(SourceKind::Builtins, "builtins", "date"),
            source(SourceKind::Skills, "skills", "old"),
        ]);
        let delta = set.commit(&[
            source(SourceKind::Builtins, "builtins", "date"),
            source(SourceKind::Skills, "skills", "new"),
            source(
                SourceKind::ProjectBoxes,
                "oc/project-boxes",
                "project-boxes",
            ),
        ]);
        assert_eq!(delta.delta.len(), 2);
        assert_eq!(delta.delta["oc/project-boxes"], hash_text("project-boxes"));
        assert_eq!(delta.delta["skills"], hash_text("new"));
        assert!(!delta.delta.contains_key("builtins"));
        assert_eq!(delta.text.as_deref(), Some("new\n\ndate\n\nproject-boxes"));

        let removed = set.commit(&[source(SourceKind::Builtins, "builtins", "date")]);
        assert_eq!(removed.delta["oc/project-boxes"], "removed");
        assert_eq!(removed.delta["skills"], "removed");
        assert_eq!(set.initial(), "date");
    }

    #[test]
    fn unchanged_sources_produce_no_delta() {
        let sources = [source(SourceKind::Builtins, "builtins", "date")];
        let mut set = InstructionSet::new(&sources);
        let delta = set.commit(&sources);
        assert!(delta.delta.is_empty());
        assert!(delta.text.is_none());
    }

    #[test]
    fn hash_is_stable_and_short() {
        assert_eq!(hash_text("abc"), hash_text("abc"));
        assert_ne!(hash_text("abc"), hash_text("abd"));
        assert_eq!(hash_text("abc").len(), 16);
    }

    #[test]
    fn stabilize_epoch_sources_pins_date_and_project_boxes_and_unpins_on_delete() {
        let initial = [
            source(
                SourceKind::Builtins,
                "date",
                "Today's date is 2026-04-17 (UTC).",
            ),
            source(
                SourceKind::ProjectBoxes,
                "oc/project-boxes",
                "<boxes scope=\"project\" project=\"prj_1\">\n- [project] alpha (12 chars) — Alpha note\n</boxes>",
            ),
        ];
        let mut set = InstructionSet::new(&initial);
        let with_added = [
            source(
                SourceKind::Builtins,
                "date",
                "Today's date is 2026-04-18 (UTC).",
            ),
            source(
                SourceKind::ProjectBoxes,
                "oc/project-boxes",
                "<boxes scope=\"project\" project=\"prj_1\">\n- [project] alpha (12 chars) — Alpha note\n- [project] beta (10 chars) — Beta note\n</boxes>",
            ),
        ];
        assert!(
            set.epoch_supplement(&with_added).is_none(),
            "project boxes must never emit tail <system-reminder> spam"
        );
        let stabilized = set.stabilize_epoch_sources(&with_added);
        let delta = set.commit(&stabilized);
        assert!(
            delta.delta.is_empty(),
            "date rollover and mid-epoch project additions keep the cached prefix pinned"
        );

        let after_delete = [source(
            SourceKind::Builtins,
            "date",
            "Today's date is 2026-04-18 (UTC).",
        )];
        let live_keys = BTreeSet::from(["beta".to_owned()]);
        let pin = set.project_box_pin_holds_with_live_keys(&after_delete, &live_keys);
        assert!(!pin, "deleted pinned project key must drop the pin");
        assert!(
            set.epoch_supplement(&after_delete).is_none(),
            "deleted project boxes drop cleanly without emitting tail reminders"
        );
        let unpinned = set.stabilize_epoch_sources_with(&after_delete, pin);
        let delta = set.commit(&unpinned);
        assert_eq!(
            delta.delta.get("oc/project-boxes").map(String::as_str),
            Some("removed")
        );
        assert!(set.source("oc/project-boxes").is_none());
    }

    #[test]
    fn clearing_all_boxes_emits_empty_notice_once_and_unpins() {
        let initial = [source(
            SourceKind::Boxes,
            "oc/boxes",
            "<boxes root=\"ses_r\">\n- [temporary] temp (4 chars)\n</boxes>",
        )];
        let mut set = InstructionSet::new(&initial);
        let next = Vec::new();
        let supplement = set.epoch_supplement(&next).expect("empty notice");
        assert!(supplement.contains("<boxes root=\"ses_r\" status=\"empty\"/>"));

        let stabilized = set.stabilize_epoch_sources(&next);
        let delta = set.commit(&stabilized);
        assert_eq!(
            delta.delta.get("oc/boxes").map(String::as_str),
            Some("removed")
        );
        assert!(set.source("oc/boxes").is_none());
        assert!(set.epoch_supplement(&next).is_none());
    }
}
