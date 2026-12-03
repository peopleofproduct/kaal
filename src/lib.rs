//! kaal — zero-config Shadow-Git Time Machine and Cross-Agent Context
//! Handoff engine.
//!
//! Module map:
//! - [`shadow_git`]: isolated bare object store at `.git/kaal-shadow`
//! - [`attribution`]: process-aware agent detection
//! - [`watcher`]: debounced filesystem watcher -> snapshots
//! - [`handoff`]: negative-constraint context packets
//! - [`tui`]: ratatui timeline scrubber
//! - [`meta`]/[`error`]: shared types

pub mod attribution;
pub mod cli;
pub mod commands;
pub mod error;
pub mod handoff;
pub mod meta;
pub mod shadow_git;
pub mod transcripts;
pub mod tui;
pub mod watcher;
