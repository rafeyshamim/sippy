//! Runs an agent program and connects it to its driver.

use crate::{
    acp::Acp,
    bridge::{Bridge, BridgeMsg, Registration},
    claude::Claude,
    codex::Codex,
    driver::{Action, Driver, Out},
    lines::{Line, next_line},
};
use anyhow::{Context, Result};
use nix::{
    sys::signal::{Signal, kill, killpg},
    unistd::Pid,
};
use serde_json::{Value, json};
use sippy_core::*;
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin},
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until},
};
use uuid::Uuid;

/// Tool results with images can be large; anything above this is dropped with a warning.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// Above this many waiting events the agent's output is left in its pipe.
const MAX_WAITING: usize = 256;
/// How long to wait for more output once the agent has ended.
const LAST_WORDS: Duration = Duration::from_millis(500);
const STDERR_TAIL: usize = 8 * 1024;

/// Every option of Claude Code that sippy uses. `sippy doctor` and a test look for them in
/// `claude --help`.
pub const CLAUDE_FLAGS: [&str; 18] = [
    "--allowedTools",
    "--append-system-prompt",
    "--disallowedTools",
    "--include-partial-messages",
    "--input-format",
    "--mcp-config",
    "--model",
    "--output-format",
    "--permission-mode",
    "--permission-prompt-tool",
    "--permission-prompts",
    "--resume",
    "--session-id",
    "--settings",
    "--strict-mcp-config",
    "--tools",
    "--verbose",
    "-p",
];

#[derive(Debug, Clone)]
pub struct Spec {
    pub kind: AgentKind,
    pub program: PathBuf,
    pub cwd: PathBuf,
    pub access: Access,
    pub model: Option<String>,
    /// Continue this session instead of starting a new one.
    pub resume: Option<String>,
    /// Added to the agent's own system prompt. Claude only.
    pub instructions: Option<String>,
    /// Which of sippy's tools the session gets. Claude only.
    pub role: Role,
    /// Run shell commands in Claude's sandbox, where they need no permission.
    pub sandbox: bool,
    /// Folders outside `cwd` that sandboxed commands may write to.
    pub writable: Vec<PathBuf>,
    pub env: Vec<(String, String)>,
    /// Files and folders the agent must never read. Claude only.
    pub secret: Vec<PathBuf>,
    /// Folders that sandboxed commands must not write to, wherever they are. Claude only.
    pub read_only: Vec<PathBuf>,
    /// Only check that the agent answers. No session, no prompt, no usage.
    pub probe: bool,
    /// Our own program, started by Claude as `sippy mcp`.
    pub sippy: PathBuf,
    /// How long each step of stopping may take: close stdin, SIGTERM, SIGKILL.
    pub grace: Duration,
}

impl Spec {
    pub fn new(kind: AgentKind, cwd: PathBuf, sippy: PathBuf) -> Self {
        Self {
            kind,
            program: kind.name().into(),
            cwd,
            access: Access::default(),
            model: None,
            resume: None,
            instructions: None,
            role: Role::Plain,
            sandbox: false,
            writable: Vec::new(),
            env: Vec::new(),
            secret: Vec::new(),
            read_only: Vec::new(),
            probe: false,
            sippy,
            grace: Duration::from_secs(3),
        }
    }
}

/// Decides which tools `sippy mcp` offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Permission questions only.
    Plain,
    /// The session the user talks to: hands out tasks.
    Brain,
    /// Works on one task.
    Worker,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Brain => "brain",
            Self::Worker => "worker",
        }
    }
}

/// A running agent. Dropping it stops the agent.
pub struct Session {
    pub commands: mpsc::UnboundedSender<Command>,
    pub events: mpsc::Receiver<Event>,
    pub pid: u32,
}

pub fn driver_for(spec: &Spec) -> Box<dyn Driver> {
    let cwd = spec.cwd.to_string_lossy().into_owned();
    let (access, model, resume, probe) =
        (spec.access, spec.model.clone(), spec.resume.clone(), spec.probe);
    match spec.kind {
        AgentKind::Claude => Box::new(Claude::default()),
        AgentKind::Codex => Box::new(Codex::new(cwd, access, model, resume, probe)),
        AgentKind::Antigravity => Box::new(Acp::new(cwd, access, model, resume, probe)),
    }
}

fn command_for(spec: &Spec, bridge: Option<&Registration>) -> Result<tokio::process::Command> {
    let mut c = tokio::process::Command::new(&spec.program);
    match spec.kind {
        AgentKind::Codex => {
            c.arg("app-server");
        }
        AgentKind::Antigravity => {
            c.args(["acp", "--sandbox"]);
        }
        AgentKind::Claude => {
            c.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json"]);
            c.args(["--verbose", "--include-partial-messages"]);
            // Subagents multiply usage; sippy hands out the work itself. Questions with
            // choices need a form that does not exist yet, so Claude asks in its text.
            c.args(["--disallowedTools", "Agent,AskUserQuestion"]);
            match spec.access {
                Access::ReadOnly => {
                    c.args(["--permission-mode", "manual", "--tools", "Read,Grep,Glob"])
                }
                Access::Edit => c.args(["--permission-mode", "acceptEdits"]),
            };
            match &spec.resume {
                Some(id) => c.args(["--resume", id]),
                None => c.args(["--session-id", &Uuid::new_v4().to_string()]),
            };
            if let Some(m) = &spec.model {
                c.args(["--model", m]);
            }
            if let Some(text) = &spec.instructions {
                c.args(["--append-system-prompt", text]);
            }
            let mut settings = json!({});
            if !spec.secret.is_empty() {
                // Two slashes start an absolute path in these rules.
                let rules = spec.secret.iter().map(|p| {
                    let inside = if p.is_file() { "" } else { "/**" };
                    format!("Read(/{}{inside})", p.display())
                });
                settings["permissions"] = json!({"deny": rules.collect::<Vec<_>>()});
            }
            if spec.sandbox {
                settings["sandbox"] = json!({
                    "enabled": true,
                    "autoAllowBashIfSandboxed": true,
                    // Otherwise commands would run without it when it cannot start.
                    "failIfUnavailable": true,
                    "filesystem": {
                        "allowWrite": spec.writable,
                        "denyRead": spec.secret,
                        "denyWrite": spec.read_only,
                    },
                    // Refused at once. Without this a command only hangs until it gives up.
                    "network": {"strictAllowlist": true},
                });
            }
            if settings != json!({}) {
                c.args(["--settings", &settings.to_string()]);
            }
            match bridge {
                Some(b) => {
                    c.arg("--mcp-config").arg(b.mcp_config(&spec.sippy, spec.role)?);
                    // Only our own server: the user's others would cost start time and tokens.
                    c.arg("--strict-mcp-config");
                    c.args(["--permission-prompt-tool", "mcp__sippy__approve"]);
                    c.args(["--allowedTools", "mcp__sippy__*"]);
                    // By default Claude gives up on a silent tool after 30 minutes, but a
                    // person may take longer to answer.
                    c.env("CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT", "0");
                }
                None => {
                    c.args(["--permission-prompts", "none"]);
                }
            }
            // Set when sippy itself runs inside a Claude Code session.
            c.env_remove("CLAUDECODE").env_remove("CLAUDE_CODE_ENTRYPOINT");
        }
    }
    Ok(c)
}

/// Starts the agent. Must be called inside a [`tokio::task::LocalSet`].
///
/// Without a `bridge`, whatever Claude would have to ask about is refused.
pub fn spawn(spec: &Spec, bridge: Option<&Bridge>) -> Result<Session> {
    let bridge = bridge.filter(|_| spec.kind == AgentKind::Claude).map(Bridge::register);
    let mut child = command_for(spec, bridge.as_ref())?
        .current_dir(&spec.cwd)
        .envs(spec.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Its own group, so that Ctrl+C in our terminal does not reach it and so that
        // everything it started can be stopped with it.
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("cannot start {}", spec.program.display()))?;
    let pid = child.id().context("the agent ended at once")?;
    let (commands, cmd_rx) = mpsc::unbounded_channel();
    let (event_tx, events) = mpsc::channel(64);
    let stdin = child.stdin.take().context("no stdin")?;
    let stdout = child.stdout.take().context("no stdout")?;
    let stderr = child.stderr.take().context("no stderr")?;

    let (line_tx, line_rx) = mpsc::channel(16);
    tokio::task::spawn_local(async move {
        let mut r = BufReader::with_capacity(32 * 1024, stdout);
        while let Ok(Some(line)) = next_line(&mut r, MAX_LINE).await {
            if line_tx.send(line).await.is_err() {
                break;
            }
        }
    });
    let (write_tx, write_rx) = mpsc::unbounded_channel();
    tokio::task::spawn_local(write_all(stdin, write_rx));

    let run = Run {
        driver: driver_for(spec),
        group: Group(Some(Pid::from_raw(pid as i32))),
        writer: Some(write_tx),
        waiting: VecDeque::new(),
        bridge,
        questions: HashMap::new(),
        grace: spec.grace,
        stopping: 0,
        heard: 0,
        deadline: Instant::now(),
    };
    tokio::task::spawn_local(run.run(
        child,
        line_rx,
        cmd_rx,
        event_tx,
        tokio::task::spawn_local(tail(stderr)),
    ));
    Ok(Session { commands, events, pid })
}

/// A separate task, so that an agent that does not read cannot block the runner.
async fn write_all(mut stdin: ChildStdin, mut rx: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(bytes) = rx.recv().await {
        if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
            return;
        }
    }
}

async fn tail(mut r: impl AsyncRead + Unpin) -> String {
    let mut keep = Vec::new();
    let mut buf = [0; 4096];
    while let Ok(n @ 1..) = r.read(&mut buf).await {
        keep.extend_from_slice(&buf[..n]);
        if keep.len() > 2 * STDERR_TAIL {
            keep.drain(..keep.len() - STDERR_TAIL);
        }
    }
    let start = keep.len().saturating_sub(STDERR_TAIL);
    clean(&String::from_utf8_lossy(&keep[start..]))
}

/// The agent and everything it started. Killed when dropped, so nothing stays behind.
/// Empty once that happened: the system may give the same number to another program.
struct Group(Option<Pid>);

impl Group {
    fn signal(&self, s: Signal) {
        if let Some(pid) = self.0 {
            let _ = killpg(pid, s);
        }
    }

    fn end(&mut self) {
        self.signal(Signal::SIGKILL);
        self.0 = None;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.end();
    }
}

struct Run {
    driver: Box<dyn Driver>,
    group: Group,
    writer: Option<mpsc::UnboundedSender<Vec<u8>>>,
    waiting: VecDeque<Event>,
    bridge: Option<Registration>,
    /// Open questions that came through the bridge.
    questions: HashMap<String, oneshot::Sender<Value>>,
    grace: Duration,
    /// 0 no, 1 stdin closed, 2 SIGTERM sent, 3 SIGKILL sent.
    stopping: u8,
    deadline: Instant,
    /// Prompts passed to the driver.
    heard: u64,
}

impl Run {
    /// Closing stdin asks the agent to end. The deadline then gets less polite.
    fn close(&mut self) {
        if self.stopping == 0 {
            self.stopping = 1;
            self.writer = None;
            self.deadline = Instant::now() + self.grace;
        }
    }

    fn insist(&mut self) {
        self.group.signal(if self.stopping == 1 { Signal::SIGTERM } else { Signal::SIGKILL });
        self.stopping = 3.min(self.stopping + 1);
        self.deadline = Instant::now() + self.grace;
    }

    fn apply(&mut self, out: Out) {
        for action in out {
            match action {
                Action::Emit(e) => self.emit(e),
                Action::Write(v) => {
                    if let Some(w) = &self.writer {
                        let _ = w.send(format!("{v}\n").into_bytes());
                    }
                }
                Action::Close => self.close(),
                Action::Signal => {
                    // Only the agent itself: it stops its own tools.
                    if let Some(pid) = self.group.0 {
                        let _ = kill(pid, Signal::SIGINT);
                    }
                }
            }
        }
    }

    fn emit(&mut self, mut e: Event) {
        if let Event::TurnDone { heard, .. } = &mut e {
            *heard = self.heard;
        }
        // A slow reader gets the text in larger pieces instead of a longer queue.
        if let (Event::Delta(new), Some(Event::Delta(last))) = (&e, self.waiting.back_mut()) {
            last.push_str(new);
            return;
        }
        self.waiting.push_back(e);
    }

    fn on_line(&mut self, line: Line) {
        match line {
            Line::Text(t) if t.iter().all(u8::is_ascii_whitespace) => {}
            Line::Text(t) => match serde_json::from_slice(&t) {
                Ok(v) => {
                    let mut out = Out::new();
                    self.driver.on_message(v, &mut out);
                    self.apply(out);
                }
                Err(_) => {
                    let start = one_line(&String::from_utf8_lossy(&t[..t.len().min(400)]), 100);
                    self.emit(Event::Warning(format!("not JSON, ignored: {start}")));
                }
            },
            Line::TooLong => self.emit(Event::Warning("a message above 16 MB was dropped".into())),
        }
    }

    fn on_command(&mut self, cmd: Command) {
        if let Command::Answer { id, decision } = &cmd
            && let Some(reply) = self.questions.remove(id)
        {
            let _ = reply.send(match decision {
                Decision::Allow => json!({"behavior": "allow"}),
                Decision::Deny(why) => {
                    let why = if why.is_empty() { "The user refused this." } else { why };
                    json!({"behavior": "deny", "message": why})
                }
            });
            return;
        }
        if let Command::ToolResult { id, result } = cmd {
            if let Some(reply) = self.questions.remove(&id) {
                let _ = reply.send(result);
            }
            return;
        }
        if let Command::Send(_) | Command::Steer(_) = cmd {
            self.heard += 1;
        }
        let mut out = Out::new();
        self.driver.on_command(cmd, &mut out);
        self.apply(out);
    }

    fn on_bridge(&mut self, msg: BridgeMsg) {
        match msg {
            BridgeMsg::Ask { id, mut args, reply } => {
                let name = args["tool"].as_str().unwrap_or_default().to_owned();
                let args = args["args"].take();
                self.questions.insert(id.clone(), reply);
                if name != "approve" {
                    self.emit(Event::ToolCall { id, name, args });
                    return;
                }
                let detail = args["input"].clone();
                let tool = one_line(args["tool_name"].as_str().unwrap_or("tool"), 80);
                let summary = summarize(&detail);
                self.emit(Event::Approval(ApprovalRequest { id, tool, summary, detail }));
            }
            BridgeMsg::Gone { id } => {
                if self.questions.remove(&id).is_some() {
                    self.emit(Event::ApprovalGone { id });
                }
            }
        }
    }

    async fn run(
        mut self,
        mut child: Child,
        mut lines: mpsc::Receiver<Line>,
        mut commands: mpsc::UnboundedReceiver<Command>,
        events: mpsc::Sender<Event>,
        stderr: tokio::task::JoinHandle<String>,
    ) {
        let mut out = Out::new();
        self.driver.start(&mut out);
        self.apply(out);

        let mut listening = true;
        let mut lines_open = true;
        let mut stopped = false;
        let mut exited = false;
        let mut code = None;
        loop {
            tokio::select! {
                biased;
                slot = events.reserve(), if !self.waiting.is_empty() => match (slot, self.waiting.pop_front()) {
                    (Ok(slot), Some(e)) => {
                        slot.send(e);
                        if exited {
                            self.deadline = Instant::now() + LAST_WORDS;
                        }
                    }
                    // Nobody reads any more. `Group` ends the agent.
                    _ => return,
                },
                cmd = commands.recv(), if listening => match cmd {
                    Some(Command::Stop) | None => {
                        listening = false;
                        stopped = true;
                        if !exited {
                            self.on_command(Command::Interrupt);
                            self.close();
                        }
                    }
                    Some(cmd) => self.on_command(cmd),
                },
                Some(msg) = next_question(&mut self.bridge) => self.on_bridge(msg),
                line = lines.recv(), if lines_open && self.waiting.len() < MAX_WAITING => match line {
                    Some(line) => {
                        self.on_line(line);
                        if exited {
                            self.deadline = Instant::now() + LAST_WORDS;
                        }
                    }
                    None if exited => break,
                    // Still running, but it cannot talk to us any more.
                    None => {
                        lines_open = false;
                        self.close();
                    }
                },
                s = child.wait(), if !exited => {
                    exited = true;
                    code = s.ok().and_then(|s| s.code());
                    self.group.end();
                    if !lines_open {
                        break;
                    }
                    // A program that left the group may hold the pipe open: read what is there, then go.
                    self.deadline = Instant::now() + LAST_WORDS;
                }
                // While the reader is behind, the rest of the output waits for it.
                () = sleep_until(self.deadline), if if exited { self.waiting.len() < MAX_WAITING } else { self.stopping > 0 } => {
                    if exited {
                        break;
                    }
                    self.insist();
                }
            }
        }
        self.group.end();
        for (id, _) in std::mem::take(&mut self.questions) {
            self.emit(Event::ApprovalGone { id });
        }
        let mut out = Out::new();
        // Prompts that came too late still get their end.
        commands.close();
        while let Ok(cmd) = commands.try_recv() {
            if let Command::Send(_) | Command::Steer(_) = cmd {
                self.heard += 1;
                self.driver.on_command(cmd, &mut out);
            }
        }
        self.driver.on_exit(&mut out);
        for action in &mut out {
            // Ending in the middle of a turn is no failure when we asked for it.
            if let Action::Emit(Event::TurnDone {
                outcome: o @ Outcome::Failed { kind: FailKind::Died, .. },
                ..
            }) = action
                && stopped
            {
                *o = Outcome::Interrupted;
            }
        }
        self.apply(out);
        let stderr = tokio::time::timeout(Duration::from_millis(500), stderr).await;
        self.emit(Event::Exited {
            code,
            stderr: stderr.ok().and_then(Result::ok).unwrap_or_default(),
        });
        for e in std::mem::take(&mut self.waiting) {
            if events.send(e).await.is_err() {
                return;
            }
        }
    }
}

async fn next_question(bridge: &mut Option<Registration>) -> Option<BridgeMsg> {
    match bridge {
        Some(b) => b.rx.recv().await,
        None => std::future::pending().await,
    }
}
