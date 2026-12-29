//! Types shared by every part of sippy. Nothing here does I/O.

pub mod policy;
pub mod proto;
mod text;

use serde_json::Value;
use std::{fmt, str::FromStr};
pub use text::{clean, one_line, summarize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentKind {
    Claude,
    Codex,
    Antigravity,
}

impl AgentKind {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Antigravity];

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "agy",
        }
    }
}

impl fmt::Display for AgentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.name())
    }
}

impl FromStr for AgentKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "agy" | "antigravity" => Ok(Self::Antigravity),
            _ => Err(format!("unknown agent '{s}' (use claude, codex or agy)")),
        }
    }
}

/// What a session may do without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Access {
    /// Look at files. Everything else asks or is refused.
    ReadOnly,
    /// Also edit files inside its own folder.
    #[default]
    Edit,
}

/// What the owner of a session can tell it.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// A new prompt. Waits its turn when the agent is busy.
    Send(String),
    /// Reaches the agent during the current turn where the agent supports it.
    Steer(String),
    /// End the current turn, keep the session.
    Interrupt,
    /// The answer to an [`Event::Approval`].
    Answer { id: String, decision: Decision },
    /// The result of an [`Event::ToolCall`].
    ToolResult { id: String, result: Value },
    /// End the session.
    Stop,
}

/// There is no "always allow" here on purpose: agents store such rules in their own
/// settings, where they would outlive sippy's control. sippy remembers its own rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    pub id: String,
    pub tool: String,
    /// One line, safe to print.
    pub summary: String,
    /// Everything the agent sent. Not cleaned: run it through [`clean`] before printing.
    pub detail: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailKind {
    /// The agent's own login is missing or expired.
    Login,
    /// A plan or rate limit was reached.
    Quota,
    /// The program ended in the middle of a turn.
    Died,
    /// No internet, or the service has a problem. Passes by itself.
    Unreachable,
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Completed,
    Interrupted,
    Failed { kind: FailKind, message: String },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The agent accepted the session. `session_id` resumes it later.
    Ready {
        session_id: String,
        model: Option<String>,
        version: Option<String>,
    },
    /// A piece of text while it is being written.
    Delta(String),
    /// A complete message; repeats the text of its deltas.
    Message(String),
    ToolStart {
        id: String,
        name: String,
        summary: String,
    },
    ToolEnd {
        id: String,
        ok: bool,
    },
    Approval(ApprovalRequest),
    /// The agent no longer waits for this answer.
    ApprovalGone {
        id: String,
    },
    /// The agent called one of sippy's own tools. Answer with [`Command::ToolResult`].
    ToolCall {
        id: String,
        name: String,
        args: Value,
    },
    Quota {
        window: String,
        used_percent: Option<f64>,
        resets_at: Option<u64>,
        blocked: bool,
    },
    /// Exactly one for every [`Command::Send`], also when the program dies. A
    /// [`Command::Steer`] that came too late for its turn gets one of its own.
    TurnDone {
        outcome: Outcome,
        usage: Usage,
        /// Other prompts are waiting, so the agent stays busy.
        more: bool,
        /// How many [`Command::Send`] and [`Command::Steer`] the agent's side had received
        /// by then. If the owner sent more, those were still on their way and get their own
        /// end later.
        heard: u64,
    },
    Warning(String),
    /// Always the last event.
    Exited {
        code: Option<i32>,
        stderr: String,
    },
}
