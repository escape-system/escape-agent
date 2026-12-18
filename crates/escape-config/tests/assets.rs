//! Tests for skill, command, markdown-agent and instruction discovery.
//!
//! Every fixture is isolated under its own temporary directory. The
//! instruction walk legitimately reaches the filesystem root, so assertions
//! filter to paths inside the fixture.

#[path = "assets/commands_and_agents.rs"]
mod commands_and_agents;
#[path = "assets/helpers.rs"]
mod helpers;
#[path = "assets/instructions.rs"]
mod instructions;
#[path = "assets/skills.rs"]
mod skills;
