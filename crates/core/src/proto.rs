//! What the terminal program and the daemon say to each other: one JSON object per line.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Request {
    /// Always first. `cwd` chooses the project.
    Hello {
        version: String,
        cwd: PathBuf,
    },
    Trust {
        yes: bool,
    },
    Say {
        text: String,
    },
    Interrupt,
    NewChat,
    Answer {
        id: String,
        allow: bool,
        always: bool,
        reason: String,
    },
    TaskSay {
        task: u32,
        text: String,
    },
    TaskStop {
        task: u32,
    },
    TaskResume {
        task: u32,
    },
    Merge {
        task: u32,
        /// The branch the user was shown. Their yes counts for no other one.
        into: String,
    },
    Discard {
        task: u32,
    },
    Diff {
        task: u32,
    },
    Log {
        task: u32,
    },
    /// Stop using a session so that the user can open it in Claude Code itself.
    Hold {
        task: Option<u32>,
    },
    Release {
        task: Option<u32>,
    },
    /// Which projects there are. Only as the first and only message.
    Projects,
    /// Ends the daemon and every agent.
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Reply {
    Welcome(Box<Welcome>),
    Item(Item),
    /// A piece of the answer being written. The complete text follows as an [`Item`].
    Delta {
        text: String,
    },
    Busy {
        on: bool,
    },
    Task(Task),
    Approval(Approval),
    ApprovalGone {
        id: String,
    },
    Quota(Quota),
    Info(Info),
    /// Something long to read: a diff, a log.
    Page {
        title: String,
        body: String,
        diff: bool,
    },
    /// Run this in the terminal, then send [`Request::Release`].
    Held {
        task: Option<u32>,
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
    },
    /// The projects the user agreed to.
    Projects {
        list: Vec<ProjectInfo>,
    },
    Error {
        text: String,
    },
    /// The conversation was started anew.
    Cleared,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub root: PathBuf,
    pub name: String,
    pub busy: bool,
    /// Open questions.
    pub waiting: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Welcome {
    pub version: String,
    pub project: String,
    pub root: PathBuf,
    pub branch: String,
    pub trusted: bool,
    /// Commands that decide whether a task is good.
    pub checks: Vec<String>,
    /// Commands workers may run without asking.
    pub allow: Vec<String>,
    pub check_network: bool,
    /// Commands that bring the project's packages, with network.
    #[serde(default)]
    pub setup: Vec<String>,
    /// A mistake in the project's settings that must be corrected first.
    pub problem: Option<String>,
    pub items: Vec<Item>,
    pub tasks: Vec<Task>,
    pub approvals: Vec<Approval>,
    pub quotas: Vec<Quota>,
    pub busy: bool,
    /// The part of the current answer that was already written.
    pub partial: String,
    #[serde(default)]
    pub info: Info,
}

/// Facts around the conversation, for the side of the screen.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Info {
    pub branch: String,
    /// The last commit: short id and subject.
    pub head: String,
    /// Files that differ from it. `None`: not counted yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty: Option<usize>,
    /// What the orchestrator runs on, as chosen or, once known, as the agent named it.
    pub model: String,
    /// The version of Claude Code, once known.
    pub agent: Option<String>,
    /// `None`: whatever Claude Code uses.
    pub worker_model: Option<String>,
    pub max_workers: usize,
    /// All agents of this project since the daemon started or the conversation began.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    /// Seconds since 1970 when the current answer was asked for.
    pub since: Option<u64>,
    /// How long the last answer took, in seconds.
    pub took: Option<u64>,
    pub free_gb: Option<f64>,
    /// The user's color for highlights: a name or `#rrggbb`.
    pub accent: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    User,
    Assistant,
    Tool,
    Info,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub kind: ItemKind,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Running,
    /// The agent is done; sippy runs the project's checks.
    Checking,
    /// Good, waiting for the user to merge it.
    Ready,
    /// Finished without any change to the files.
    Done,
    /// Cannot go on without an answer.
    NeedsUser,
    /// Stopped by the user, a limit or a restart. Can go on.
    Paused,
    Failed,
    Merged,
    Discarded,
}

impl TaskState {
    pub const ALL: [Self; 10] = [
        Self::Queued,
        Self::Running,
        Self::Checking,
        Self::Ready,
        Self::Done,
        Self::NeedsUser,
        Self::Paused,
        Self::Failed,
        Self::Merged,
        Self::Discarded,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Checking => "checking",
            Self::Ready => "ready",
            Self::Done => "done",
            Self::NeedsUser => "needs you",
            Self::Paused => "paused",
            Self::Failed => "failed",
            Self::Merged => "merged",
            Self::Discarded => "discarded",
        }
    }

    /// An agent or the checks are at work.
    pub fn active(self) -> bool {
        matches!(self, Self::Running | Self::Checking)
    }

    /// Nothing will happen to it any more.
    pub fn closed(self) -> bool {
        matches!(self, Self::Done | Self::Merged | Self::Discarded)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: u32,
    pub title: String,
    pub state: TaskState,
    /// What it does right now, or how it ended.
    pub note: String,
    pub branch: String,
    pub added: u32,
    pub removed: u32,
    /// `None`: the project has no checks, or they did not run yet.
    pub checks: Option<bool>,
    /// Seconds since 1970 of the last change of state.
    pub since: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Approval {
    pub id: String,
    /// "sippy" or "T3".
    pub who: String,
    pub tool: String,
    /// All of it, cleaned for the terminal.
    pub detail: String,
    /// Whether "always" can be offered.
    pub can_always: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Quota {
    pub agent: String,
    pub window: String,
    pub percent: Option<f64>,
    pub resets_at: Option<u64>,
    pub blocked: bool,
}
