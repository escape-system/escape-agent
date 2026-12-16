//! Filesystem route tests: raw reads, ranges, `ETag`s, listing, finding and
//! location confinement.

#[path = "fs/find.rs"]
mod find;
#[path = "fs/list.rs"]
mod list;
#[path = "fs/location.rs"]
mod location;
#[path = "fs/read.rs"]
mod read;
#[path = "fs/support.rs"]
mod support;
