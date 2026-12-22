mod alerts;
mod autostart;
mod client;
mod doctor;
mod mcp;
mod remote;
mod run;

use anyhow::{Result, bail};
use lexopt::prelude::*;
use sippy_core::{Access, AgentKind};
use std::{path::PathBuf, process::ExitCode};

const HELP: &str = "\
sippy: a local orchestration agent (early development)
The interface and `run` use your Claude plan; the other commands do not.

  sippy                     open the terminal interface in this repository
  sippy status              show this repository's tasks
  sippy remote              use sippy from a phone in the same network (on, off, reset)
  sippy autostart on|off    start sippy when you log in; asks first
  sippy alerts              messages to you when something waits (telegram, email, test, off)
  sippy stop                end the daemon and all agents; tasks can go on later
  sippy doctor              check the agents on this computer; uses no quota
  sippy run [OPTIONS] TEXT  talk to one agent; USES THAT AGENT'S QUOTA

Options for run:
  -a, --agent NAME    claude (default), codex or agy
  -m, --model NAME    the agent's own model name
  -C, --dir PATH      folder to work in (default: this one)
  -r, --resume ID     continue a session
      --read-only     no edits

  SIPPY_CLAUDE, SIPPY_CODEX, SIPPY_AGY: use another program for that agent
";

fn main() -> ExitCode {
    match start() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("sippy: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn start() -> Result<ExitCode> {
    let mut args = lexopt::Parser::from_env();
    let command = match args.next()? {
        None => return block_on(client::open()),
        Some(Short('h') | Long("help")) => {
            print!("{HELP}");
            return Ok(ExitCode::SUCCESS);
        }
        Some(Short('V') | Long("version")) => {
            println!("sippy {}", env!("CARGO_PKG_VERSION"));
            return Ok(ExitCode::SUCCESS);
        }
        Some(Value(v)) => v.string()?,
        Some(other) => return Err(other.unexpected().into()),
    };
    if command == "alerts" {
        return block_on(alerts::run(args));
    }
    let word = match &*command {
        "remote" | "autostart" => match args.next()? {
            Some(Value(v)) => Some(v.string()?),
            Some(other) => return Err(other.unexpected().into()),
            None => None,
        },
        _ => None,
    };
    let mut stay = false;
    if command == "daemon" {
        match args.next()? {
            Some(Long("stay")) => stay = true,
            Some(other) => return Err(other.unexpected().into()),
            None => {}
        }
    }
    if command != "run"
        && let Some(a) = args.next()?
    {
        return Err(a.unexpected().into());
    }
    match command.as_str() {
        "doctor" => block_on(doctor::doctor()),
        "status" => block_on(client::status()),
        "stop" => block_on(client::stop()),
        "remote" => block_on(remote::run(word)),
        "autostart" => autostart::run(word),
        "daemon" => block_on(async {
            sippy_daemon::serve(sippy_daemon::Paths::from_env()?, program(AgentKind::Claude), stay)
                .await?;
            Ok(ExitCode::SUCCESS)
        }),
        "run" => {
            let mut o = run::Options::default();
            while let Some(a) = args.next()? {
                match a {
                    Short('a') | Long("agent") => o.agent = args.value()?.parse()?,
                    Short('m') | Long("model") => o.model = Some(args.value()?.string()?),
                    Short('C') | Long("dir") => o.dir = args.value()?.into(),
                    Short('r') | Long("resume") => o.resume = Some(args.value()?.string()?),
                    Long("read-only") => o.access = Access::ReadOnly,
                    Value(v) => o.prompt.push(v.string()?),
                    other => return Err(other.unexpected().into()),
                }
            }
            block_on(run::run(o))
        }
        // Started by Claude Code, not by people.
        "mcp" => block_on(mcp::serve()),
        other => bail!("unknown command '{other}' (see sippy --help)"),
    }
}

fn block_on<T>(f: impl Future<Output = Result<T>>) -> Result<T> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let result = tokio::task::LocalSet::new().block_on(&rt, f);
    rt.shutdown_background();
    result
}

fn program(kind: AgentKind) -> PathBuf {
    let var = format!("SIPPY_{}", kind.name().to_uppercase());
    std::env::var_os(var).map_or_else(|| kind.name().into(), PathBuf::from)
}
