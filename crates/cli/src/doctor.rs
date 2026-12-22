//! Checks what sippy needs. Sends no prompt, so it uses no quota.

use anyhow::Result;
use sippy_agents::*;
use std::{
    path::PathBuf,
    process::{ExitCode, Stdio},
    time::{Duration, Instant},
};
use tokio::process::Command as Process;

pub async fn doctor() -> Result<ExitCode> {
    // All at once: the slowest one decides how long it takes.
    let (git, claude, codex, agy) = tokio::join!(
        version("git".into()),
        version(crate::program(AgentKind::Claude)),
        agent(AgentKind::Codex),
        agent(AgentKind::Antigravity),
    );
    let mut ok = true;
    match &git {
        Ok(v) => line(true, "git", v),
        Err(e) => {
            ok = false;
            line(false, "git", &format!("{e}; sippy needs it"));
        }
    }
    match &claude {
        Ok(v) => line(true, "claude", &format!("{v} (login not checked)")),
        Err(e) => {
            ok = false;
            line(false, "claude", &format!("{e}; sippy needs it"));
        }
    }
    line(codex.is_ok(), "codex", &codex.unwrap_or_else(|e| format!("{e} (optional)")));
    line(agy.is_ok(), "agy", &agy.unwrap_or_else(|e| format!("{e} (optional)")));
    for (name, why) in [
        ("bwrap", "sippy runs a project's checks in it"),
        ("socat", "without it Claude's sandbox is off and sippy asks before every command"),
        ("curl", "without it sippy cannot send alerts"),
    ] {
        let found = sippy_daemon::found(name);
        line(found, name, if found { "found" } else { why });
    }
    if let Some(gb) = available_gb() {
        let text = format!(
            "{gb:.1} GB free{}",
            if gb < 3.0 { "; little for more than one agent" } else { "" }
        );
        line(gb >= 3.0, "memory", &text);
    }
    if std::env::var_os("ANTHROPIC_API_KEY").is_some() {
        line(
            false,
            "billing",
            "ANTHROPIC_API_KEY is set: Claude may bill the API instead of your plan",
        );
    }
    Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn line(ok: bool, name: &str, text: &str) {
    println!("{} {name:<8} {}", if ok { "✓" } else { "✗" }, one_line(text, 200));
}

async fn version(program: PathBuf) -> Result<String, String> {
    let run =
        Process::new(program).arg("--version").stdin(Stdio::null()).kill_on_drop(true).output();
    match tokio::time::timeout(Duration::from_secs(10), run).await {
        Err(_) => Err("no answer within 10 seconds".into()),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Err("not found".into()),
        Ok(Err(e)) => Err(format!("cannot start: {e}")),
        Ok(Ok(out)) if out.status.success() => {
            Ok(one_line(&String::from_utf8_lossy(&out.stdout), 60))
        }
        Ok(Ok(out)) => {
            Err(format!("failed: {}", one_line(&String::from_utf8_lossy(&out.stderr), 100)))
        }
    }
}

/// Starts the agent, says hello and stops it again.
async fn agent(kind: AgentKind) -> Result<String, String> {
    let mut spec = Spec::new(kind, std::env::temp_dir(), PathBuf::new());
    spec.program = crate::program(kind);
    spec.probe = true;
    let start = Instant::now();
    let mut s = spawn(&spec, None).map_err(|e| one_line(&format!("{e:#}"), 100))?;
    let first = tokio::time::timeout(Duration::from_secs(20), s.events.recv()).await;
    let ms = start.elapsed().as_millis();
    let _ = s.commands.send(Command::Stop);
    let result = match first {
        Err(_) => Err("no answer within 20 seconds".into()),
        Ok(Some(Event::Ready { version, .. })) => {
            Ok(format!("{} (answered in {ms} ms)", version.unwrap_or_else(|| "found".into())))
        }
        Ok(Some(Event::Warning(w))) => Err(w),
        Ok(Some(Event::Exited { stderr, .. })) => {
            Err(format!("ended at once: {}", one_line(&stderr, 100)))
        }
        Ok(other) => Err(format!("unexpected answer: {other:?}")),
    };
    let end = async { while s.events.recv().await.is_some() {} };
    let _ = tokio::time::timeout(Duration::from_secs(10), end).await;
    result
}

fn available_gb() -> Option<f64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = info.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kb: f64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024.0 / 1024.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_broken_program_is_not_called_missing() {
        assert_eq!(version("/no/such/program".into()).await, Err("not found".into()));
        let e = version("false".into()).await.unwrap_err();
        assert!(e.starts_with("failed"), "{e}");
        let e = version(std::env::temp_dir()).await.unwrap_err();
        assert!(e.starts_with("cannot start"), "{e}");
    }
}
