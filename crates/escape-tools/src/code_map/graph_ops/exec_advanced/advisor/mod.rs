//! AI advisor (`recommend`), read-only `git` inspection, and contextual next-step hints
//! for `code_intel`.

mod advice;
mod git;
mod recommend;
mod xml;

pub(in crate::code_map) use advice::attach_ai_advice;
