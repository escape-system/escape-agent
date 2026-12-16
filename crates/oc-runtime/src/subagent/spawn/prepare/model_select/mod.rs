//! Child model selection and continuation overrides.

mod continuation;
mod policy;
mod quota;
mod selection;
mod types;

pub(in crate::subagent::spawn) use self::continuation::resolve_continuation_model;
pub(super) use self::selection::select_child_model;
pub(super) use self::types::SelectModelParams;
// Kept at the original module path even though callers only use it inside `selection`.
#[allow(unused_imports)]
pub(super) use self::types::SelectedChildModel;
