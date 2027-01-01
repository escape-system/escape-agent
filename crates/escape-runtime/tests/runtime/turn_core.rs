//! Core turn-loop behaviour: persistence, tools, permissions, steps and compaction.

#[path = "turn_core/basic_turn.rs"]
mod basic_turn;
#[path = "turn_core/compaction.rs"]
mod compaction;
#[path = "turn_core/compaction_lifecycle.rs"]
mod compaction_lifecycle;
#[path = "turn_core/loop_guards.rs"]
mod loop_guards;
#[path = "turn_core/mission_budget.rs"]
mod mission_budget;
#[path = "turn_core/mission_budget_resume.rs"]
mod mission_budget_resume;
#[path = "turn_core/mission_compaction.rs"]
mod mission_compaction;
#[path = "turn_core/recovery.rs"]
mod recovery;
#[path = "turn_core/step_limits.rs"]
mod step_limits;
#[path = "turn_core/tools/mod.rs"]
mod tools;
#[path = "turn_core/verify_ledger.rs"]
mod verify_ledger;
#[path = "turn_core/verify_ledger_meta.rs"]
mod verify_ledger_meta;
#[path = "turn_core/verify_on_stop.rs"]
mod verify_on_stop;

// ---------------------------------------------------------------------------
// Observer wiring
// ---------------------------------------------------------------------------
