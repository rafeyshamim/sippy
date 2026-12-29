//! Runs Claude Code, Codex and Antigravity behind one interface.
//!
//! Each agent has a *driver*: a state machine that turns the agent's messages into
//! [`Event`]s and [`Command`]s into messages, without any I/O. One runner does the I/O
//! for all of them, so process handling exists once and drivers are easy to test.

mod acp;
pub mod bridge;
mod claude;
mod codex;
mod driver;
mod lines;
#[cfg(test)]
mod random_tests;
mod session;

pub use driver::Driver;
pub use lines::{Line, next_line};
pub use session::{CLAUDE_FLAGS, Role, Session, Spec, driver_for, spawn};
pub use sippy_core::*;
