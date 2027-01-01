//! Strict parsing and validation of the observer verdict.
//!
//! The model must answer with one JSON object (optionally inside a fenced
//! code block tagged `json`). Unknown actions are errors: silently mapping
//! them to `none` would hide a model failure and let a broken prompt look
//! healthy. Unknown *fields* are ignored, as allowed by
//! `docs/08-goals-observer.md` §3.

include!("parse.rs");
include!("normalize.rs");
