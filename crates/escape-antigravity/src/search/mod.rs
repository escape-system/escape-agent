//! Grounded Google Search (`google_search`) and URL context analysis tool via Cloud Code Assist.

mod execute;
mod parse;
mod tool;
mod types;

pub use execute::execute_google_search;
// Preserve `crate::search::validate_search_urls` (used by crate tests only).
#[allow(unused_imports)]
pub(crate) use execute::validate_search_urls;
pub use tool::GoogleSearchTool;
pub use types::{GoogleSearchOutput, SearchCitation};
