//! Tool schemas, `partitions` fan-out, hot-start dispatch, and `roster` waits.

#[path = "partitions_roster/hot_start.rs"]
mod hot_start;
#[path = "partitions_roster/partitions.rs"]
mod partitions;
#[path = "partitions_roster/roster.rs"]
mod roster;
#[path = "partitions_roster/tools.rs"]
mod tools;
#[path = "partitions_roster/wait_all.rs"]
mod wait_all;
