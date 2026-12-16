//! Standalone `ripwire` operations (`plan_lanes`, `exercises`, `layout`,
//! `overview`) and the native `recall`/`pattern` search fallbacks.

mod exercises;
mod layout;
mod overview;
mod pattern;
mod plan_lanes;
mod recall;

pub(super) use pattern::native_pattern_search;
pub(super) use recall::native_markdown_recall;
