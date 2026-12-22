//! The commands that talk to the daemon.

use anyhow::{Context, Result, bail};
use sippy_agents::{Line, next_line};
use sippy_core::proto::{Reply, Request};
use sippy_daemon::Paths;
use std::{io::IsTerminal, process::ExitCode, time::Duration};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::UnixStream,
};

fn hello() -> Result<Request> {
    let cwd = std::env::current_dir().context("this folder is gone")?;
    Ok(Request::Hello { version: env!("CARGO_PKG_VERSION").into(), cwd })
}

pub async fn open() -> Result<ExitCode> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("the interface needs a terminal (see sippy --help)");
    }
    let paths = Paths::from_env()?;
    sippy_tui::run(async || sippy_daemon::connect(&paths).await, hello()?).await?;
    Ok(ExitCode::SUCCESS)
}

pub async fn status() -> Result<ExitCode> {
    let Ok(mut s) = UnixStream::connect(Paths::from_env()?.socket()).await else {
        println!("sippy is not running");
        return Ok(ExitCode::SUCCESS);
    };
    s.write_all(format!("{}\n", serde_json::to_string(&hello()?)?).as_bytes()).await?;
    let line = next_line(&mut BufReader::new(s), 64 * 1024 * 1024).await?;
    let Some(Line::Text(line)) = line else { bail!("no answer from the daemon") };
    match serde_json::from_slice(&line)? {
        Reply::Welcome(w) => {
            println!("{} ({}){}", w.project, w.branch, if w.busy { ", answering" } else { "" });
            for t in &w.tasks {
                println!(
                    "T{} [{}] {} +{} −{}  {}",
                    t.id,
                    t.state.name(),
                    t.title,
                    t.added,
                    t.removed,
                    t.note
                );
            }
            for a in &w.approvals {
                println!("? {} waits for your answer: {}", a.who, a.tool);
            }
            Ok(ExitCode::SUCCESS)
        }
        Reply::Error { text } => bail!("{text}"),
        _ => bail!("unexpected answer from the daemon"),
    }
}

pub async fn stop() -> Result<ExitCode> {
    let paths = Paths::from_env()?;
    // First, because an open page would start the daemon again.
    if sippy_remote::stop(&paths).await? {
        println!("the page for phones is closed; `sippy remote on` opens it again");
    }
    let socket = paths.socket();
    let Ok(mut s) = UnixStream::connect(&socket).await else {
        println!("sippy is not running");
        return Ok(ExitCode::SUCCESS);
    };
    s.write_all(format!("{}\n", serde_json::to_string(&Request::Shutdown)?).as_bytes()).await?;
    // The lock is free once every agent has ended.
    let lock = socket.with_file_name("daemon.lock");
    for _ in 0..300 {
        if sippy_daemon::unlocked(&lock) {
            println!("stopped");
            return Ok(ExitCode::SUCCESS);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("the daemon is still ending its agents")
}
