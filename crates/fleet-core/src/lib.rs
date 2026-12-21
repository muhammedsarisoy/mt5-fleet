//! IO-free domain logic for mt5-fleet.
//!
//! Everything here is pure and unit-tested. No threads, no files, no processes.
//! The bridge (`fleet-bridge`) and the UI (`fleet-app`) depend on these types;
//! changing a public type here is a contract change (see `AGENTS.md`).

pub mod backend;
pub mod fleet;
pub mod model;
pub mod plan;
pub mod protocol;
pub mod risk;
pub mod sizing;
pub mod symbols;

pub use model::*;
