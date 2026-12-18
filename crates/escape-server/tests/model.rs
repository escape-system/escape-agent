//! Model/provider route tests with a tiny three-provider catalog fixture.
//!
//! The fixture separates the three availability sources: `test` is configured
//! in the `providers` map, `other` has a stored credential, and `third` is
//! reachable through environment variables that every supported platform sets
//! (`PATH` plus a platform home variable). A fourth provider created by
//! configuration is disabled and must never surface.

#[path = "model/catalog.rs"]
mod catalog;
#[path = "model/default.rs"]
mod default;
#[path = "model/listing.rs"]
mod listing;
#[path = "model/support.rs"]
mod support;
#[path = "model/visibility.rs"]
mod visibility;
