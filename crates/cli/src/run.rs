//! One agent in plain text. A tool for testing the adapters until the TUI exists.

use anyhow::{Context, Result, bail};
use sippy_agents::{bridge::Bridge, *};
use std::{
    collections::VecDeque,
    io::{IsTerminal, Write},
    path::PathBuf,
    process::ExitCode,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
};

pub struct Options {
    pub agent: AgentKind,
    pub model: Option<String>,
    pub dir: PathBuf,
    pub resume: Option<String>,
    pub access: Access,
    pub prompt: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            agent: AgentKind::Claude,
            model: None,
            dir: ".".into(),
            resume: None,
            access: Access::Edit,
            prompt: Vec::new(),
        }
    }
}

/// A folder only this user can reach, also when `/tmp` has to do.
pub fn runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    base.join(format!("sippy-{}", std::process::id()))
}

pub async fn run(o: Options) -> Result<ExitCode> {
    let dir = o.dir.canonicalize().with_context(|| format!("no folder {}", o.dir.display()))?;
    let bridge = Bridge::open(runtime_dir())?;
    let mut spec = Spec::new(o.agent, dir, std::env::current_exe()?);
    spec.program = crate::program(o.agent);
    spec.model = o.model;
    spec.resume = o.resume;
    spec.access = o.access;
    let mut s = spawn(&spec, Some(&bridge))?;

    // Sending fails only when the agent is gone; its last event then says why.
    let mut open_turns = 0;
    if o.prompt.is_empty() {
        if std::io::stdin().is_terminal() {
            eprintln!("Type a prompt. Ctrl+C stops a turn, Ctrl+D ends.");
        }
    } else {
        let _ = s.commands.send(Command::Send(o.prompt.join(" ")));
        open_turns = 1;
    }
    let mut input = stdin_lines();
    let mut input_open = true;
    let mut approvals: VecDeque<String> = VecDeque::new();
    let mut streamed = false;
    let mut code = ExitCode::SUCCESS;
    let mut opened = false;
    let mut stopping = false;
    let mut interrupted = false;
    let mut term = signal(SignalKind::terminate())?;
    let mut hup = signal(SignalKind::hangup())?;
    loop {
        // Everything is done: no more input, no open turn, and the session did open.
        if !input_open && open_turns == 0 && opened && !stopping {
            let _ = s.commands.send(Command::Stop);
            stopping = true;
        }
        tokio::select! {
            line = input.recv(), if input_open => match line {
                Some(line) => match approvals.pop_front() {
                    Some(id) => {
                        let decision = match line.trim() {
                            "y" | "yes" => Decision::Allow,
                            "n" | "no" => Decision::Deny(String::new()),
                            why => Decision::Deny(why.into()),
                        };
                        let _ = s.commands.send(Command::Answer { id, decision });
                    }
                    None if line.trim().is_empty() => {}
                    None => {
                        let _ = s.commands.send(Command::Send(line));
                        open_turns += 1;
                    }
                },
                None => {
                    input_open = false;
                    for id in approvals.drain(..) {
                        let _ = s.commands.send(Command::Answer { id, decision: nobody() });
                    }
                }
            },
            r = tokio::signal::ctrl_c() => {
                r?;
                let stop = open_turns == 0 || interrupted;
                interrupted = true;
                let _ = s.commands.send(if stop { Command::Stop } else { Command::Interrupt });
            }
            _ = term.recv() => drop(s.commands.send(Command::Stop)),
            _ = hup.recv() => drop(s.commands.send(Command::Stop)),
            event = s.events.recv() => {
                let Some(event) = event else { bail!("the session ended without a last event") };
                match event {
                    Event::Ready { session_id, model, version } => {
                        opened = true;
                        let model = model.unwrap_or_default();
                        eprintln!("[{} {} · {model} · session {session_id}]", o.agent, version.unwrap_or_default());
                    }
                    Event::Delta(t) => {
                        streamed = true;
                        print!("{}", clean(&t));
                        std::io::stdout().flush()?;
                    }
                    Event::Message(t) => {
                        if std::mem::take(&mut streamed) {
                            println!();
                        } else {
                            println!("{}", clean(&t));
                        }
                    }
                    Event::ToolStart { name, summary, .. } => eprintln!("● {} {summary}", one_line(&name, 60)),
                    Event::ToolEnd { ok, .. } => {
                        if !ok {
                            eprintln!("  ✗ failed");
                        }
                    }
                    Event::Approval(a) => {
                        eprintln!("? {} wants: {}\n{}", o.agent, a.tool, full(&a));
                        if input_open {
                            eprint!("  y = yes, n = no, or type a reason: ");
                            approvals.push_back(a.id);
                        } else {
                            eprintln!("  refused: nobody is there to answer");
                            let _ = s.commands.send(Command::Answer { id: a.id, decision: nobody() });
                        }
                    }
                    Event::ApprovalGone { id } => {
                        let before = approvals.len();
                        approvals.retain(|a| *a != id);
                        if approvals.len() < before {
                            eprintln!("\n  (the question was withdrawn)");
                        }
                    }
                    // This session was not given any of sippy's tools.
                    Event::ToolCall { id, .. } => {
                        let result = serde_json::json!({"error": "not available here"});
                        let _ = s.commands.send(Command::ToolResult { id, result });
                    }
                    Event::Quota { window, used_percent, blocked, .. } => {
                        if blocked {
                            eprintln!("! {} limit reached ({window})", o.agent);
                        } else if let Some(p) = used_percent {
                            eprintln!("[{window} limit: {p:.0}% used]");
                        }
                    }
                    Event::Warning(w) => eprintln!("! {}", clean(&w)),
                    Event::TurnDone { outcome, usage, .. } => {
                        open_turns = usize::saturating_sub(open_turns, 1);
                        interrupted = false;
                        opened = true;
                        eprintln!("[{} tokens in, {} out]", usage.input_tokens, usage.output_tokens);
                        match outcome {
                            Outcome::Completed => {}
                            Outcome::Interrupted => {
                                eprintln!("[stopped]");
                                code = ExitCode::from(130);
                            }
                            Outcome::Failed { message, .. } => {
                                eprintln!("✗ {}", clean(&message));
                                code = ExitCode::FAILURE;
                            }
                        }
                    }
                    Event::Exited { code: exit, stderr } => {
                        if exit != Some(0) && !stderr.trim().is_empty() {
                            eprintln!("{}", stderr.trim());
                        }
                        return Ok(if opened { code } else { ExitCode::FAILURE });
                    }
                }
            }
        }
    }
}

fn nobody() -> Decision {
    Decision::Deny("Nobody is there to answer.".into())
}

/// The complete request. A summary alone could hide the dangerous part of a command.
fn full(a: &ApprovalRequest) -> String {
    let text = match a.detail["command"].as_str() {
        Some(c) => c.to_owned(),
        None => serde_json::to_string_pretty(&a.detail).unwrap_or_default(),
    };
    clean(&text).lines().map(|l| format!("  | {l}\n")).collect::<String>().trim_end().to_owned()
}

/// A plain thread: tokio's stdin cannot be cancelled and would delay the exit.
fn stdin_lines() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    rx
}
