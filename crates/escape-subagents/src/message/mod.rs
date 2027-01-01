//! Session-tree messaging and write authorization.
//!
//! The caller supplies the tree through [`TreeLookup`]; production code backs
//! it with `Store` session rows (parent links), tests with [`SessionTree`].

include!("policy.rs");
include!("tests.rs");
