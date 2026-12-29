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
    let claude = crate::program(AgentKind::Claude);
    // All at once: the slowest one decides how long it takes.
    let (git, version_of, login, flags, codex, agy, sandbox) = tokio::join!(
        version("git".into()),
        version(claude.clone()),
        login(claude.clone()),
        missing_flags(claude),
        agent(AgentKind::Codex),
        agent(AgentKind::Antigravity),
        sippy_daemon::sandbox_works(),
    );
    let mut ok = true;
    let mut need = |name: &str, result: &Result<String, String>, fix: &str| match result {
        Ok(v) => line(true, name, v),
        Err(e) => {
            ok = false;
            line(false, name, e);
            repair(fix);
        }
    };
    need("git", &git, &install("git"));
    need("claude", &version_of, "install Claude Code: https://code.claude.com/docs/en/setup");
    if version_of.is_ok() {
        if let Some(login) = login {
            need("login", &login, "claude auth login");
        } else {
            line(true, "login", "not checked: this Claude Code does not tell");
        }
        if let Some(missing) = flags.filter(|m| !m.is_empty()) {
            let why = Err(format!("this Claude Code does not know {}", missing.join(", ")));
            need("options", &why, "claude update; if that does not help, update sippy");
        }
    }
    let (sandbox, fix) = match sandbox {
        Ok(()) => (Ok("works".into()), String::new()),
        Err(_) if !sippy_daemon::found("bwrap") => {
            (Err("no bwrap; packages and checks run in it".into()), install("bubblewrap"))
        }
        Err(e) => (Err(format!("bwrap does not work here: {e}")), sandbox_help()),
    };
    need("sandbox", &sandbox, &fix);
    for (name, why) in [
        ("socat", "without it Claude's sandbox is off and sippy asks before every command"),
        ("curl", "without it sippy cannot send alerts"),
    ] {
        let found = sippy_daemon::found(name);
        line(found, name, if found { "found" } else { why });
        if !found {
            repair(&install(name));
        }
    }
    line(codex.is_ok(), "codex", &codex.unwrap_or_else(|e| format!("{e} (optional)")));
    line(agy.is_ok(), "agy", &agy.unwrap_or_else(|e| format!("{e} (optional)")));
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
        repair("unset ANTHROPIC_API_KEY");
    }
    Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn line(ok: bool, name: &str, text: &str) {
    println!("{} {name:<8} {}", if ok { "✓" } else { "✗" }, one_line(text, 300));
}

/// What to do about the line above.
fn repair(how: &str) {
    println!("           → {how}");
}

fn install(package: &str) -> String {
    let managers = [
        ("pacman", "sudo pacman -S"),
        ("apt-get", "sudo apt install"),
        ("dnf", "sudo dnf install"),
        ("zypper", "sudo zypper install"),
    ];
    match managers.iter().find(|m| sippy_daemon::found(m.0)) {
        Some((_, c)) => format!("{c} {package}"),
        None => format!("install the package {package}"),
    }
}

/// bwrap needs user namespaces, which some systems allow only to programs they know.
fn sandbox_help() -> String {
    let on = |f: &str, v: &str| {
        std::fs::read_to_string(format!("/proc/sys/{f}")).is_ok_and(|t| t.trim() == v)
    };
    if on("kernel/apparmor_restrict_unprivileged_userns", "1") {
        "Ubuntu's AppArmor stops it. Allow bwrap: https://code.claude.com/docs/en/sandbox-troubleshooting"
    } else if on("kernel/unprivileged_userns_clone", "0") {
        "sudo sysctl -w kernel.unprivileged_userns_clone=1"
    } else if on("user/max_user_namespaces", "0") {
        "sudo sysctl -w user.max_user_namespaces=10000"
    } else {
        "see https://code.claude.com/docs/en/sandbox-troubleshooting"
    }
    .into()
}

/// What `program` prints. `None` if it does not answer.
async fn output(program: PathBuf, args: &[&str]) -> Option<String> {
    let run = Process::new(program).args(args).stdin(Stdio::null()).kill_on_drop(true).output();
    let out = tokio::time::timeout(Duration::from_secs(10), run).await.ok()?.ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `None` when Claude Code does not say. Its answer also names the account; that stays here.
async fn login(claude: PathBuf) -> Option<Result<String, String>> {
    let text = output(claude, &["auth", "status"]).await?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(match v["loggedIn"].as_bool()? {
        true => Ok(match v["subscriptionType"].as_str() {
            Some(plan) => format!("yes ({} plan)", one_line(plan, 20)),
            None => "yes".into(),
        }),
        false => Err("Claude Code is not logged in".into()),
    })
}

/// The options sippy needs that this Claude Code does not have. `None` without an answer.
async fn missing_flags(claude: PathBuf) -> Option<Vec<&'static str>> {
    let help = output(claude, &["--help"]).await.filter(|h| h.contains("--model"))?;
    let known: Vec<_> = help.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).collect();
    Some(CLAUDE_FLAGS.into_iter().filter(|f| !known.contains(f)).collect())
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

    /// Needs the real Claude Code, but no login: CI looks every day whether a new version still
    /// fits. Without a login nothing is sent and nothing is used up.
    #[tokio::test]
    #[ignore = "needs Claude Code"]
    async fn the_real_claude_still_fits() {
        let claude = crate::program(AgentKind::Claude);
        assert_eq!(missing_flags(claude.clone()).await, Some(vec![]));
        let dir = std::env::temp_dir().join(format!("sippy-real-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut c = Process::new(claude);
        c.args(["-p", "--output-format", "stream-json", "--verbose", "hi"]);
        for k in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"] {
            c.env_remove(k);
        }
        c.env("CLAUDE_CONFIG_DIR", &dir).current_dir(&dir).stdin(Stdio::null());
        let out = tokio::time::timeout(Duration::from_secs(60), c.output()).await;
        let out = String::from_utf8(out.unwrap().unwrap().stdout).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let init = out.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok());
        let init = init.into_iter().find(|v| v["subtype"] == "init").expect("no init message");
        // With --bare there are only Bash, Edit and Read, and a plan's login does not count.
        // Its documentation says that -p will work like that one day.
        let tools = init["tools"].as_array().unwrap();
        for t in ["Bash", "Edit", "Read", "Write", "WebFetch"] {
            assert!(tools.iter().any(|x| x == t), "no {t}: is --bare the default now? {tools:?}");
        }
    }

    #[tokio::test]
    async fn a_broken_program_is_not_called_missing() {
        assert_eq!(version("/no/such/program".into()).await, Err("not found".into()));
        let e = version("false".into()).await.unwrap_err();
        assert!(e.starts_with("failed"), "{e}");
        let e = version(std::env::temp_dir()).await.unwrap_err();
        assert!(e.starts_with("cannot start"), "{e}");
    }
}
