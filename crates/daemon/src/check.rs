//! Runs the project's checks in a sandbox: they execute code an agent has just written.
//! Only the worktree and the build folder can be written, and there is no network.

use crate::config::ProjectConfig;
use sippy_core::clean;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

const TAIL: usize = 6000;

#[derive(Debug, Clone, PartialEq)]
pub enum Checked {
    Good,
    /// The command and the end of its output.
    Bad(String),
    /// They could not run at all.
    Unknown(String),
}

/// Folders with keys that no test needs.
const SECRETS: [&str; 6] = [".ssh", ".gnupg", ".aws", ".kube", ".config/gh", ".config/rclone"];

pub fn found(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// The build folder is shared by all tasks of a project, so that dependencies are
/// compiled once.
pub fn build_env(cache: &Path) -> Vec<(String, String)> {
    let dir = |d: &str| cache.join(d).to_string_lossy().into_owned();
    vec![("CARGO_TARGET_DIR".into(), dir("target"))]
}

fn sandboxed(cmd: &str, work: &Path, cache: &Path, hide: &Path, network: bool) -> Command {
    let mut c = Command::new("nice");
    c.args(["-n", "10", "bwrap", "--die-with-parent", "--new-session", "--unshare-all"]);
    if network {
        c.arg("--share-net");
    }
    // Sockets in /run would be a way out: the session bus can start programs.
    c.args([
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--tmpfs",
        "/tmp",
        "--tmpfs",
        "/run",
    ]);
    for d in ["/run/systemd/resolve", "/run/NetworkManager/resolv.conf"] {
        if network {
            c.args(["--ro-bind-try", d, d]);
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for d in SECRETS.map(|d| home.join(d)) {
            if d.is_dir() {
                c.arg("--tmpfs").arg(d);
            }
        }
        let f = home.join(".git-credentials");
        if f.is_file() {
            c.args(["--ro-bind", "/dev/null"]).arg(f);
        }
    }
    // sippy's own database and the other tasks.
    c.arg("--tmpfs").arg(hide);
    for d in [work, cache] {
        c.arg("--bind").arg(d).arg(d);
    }
    c.arg("--chdir").arg(work);
    c.args(["--", "sh", "-c", cmd]);
    c.envs(build_env(cache)).env("XDG_CACHE_HOME", cache.join("xdg")).env("TMPDIR", "/tmp");
    c.env_remove("XDG_RUNTIME_DIR").env_remove("DBUS_SESSION_BUS_ADDRESS").env("CI", "1");
    c
}

pub async fn run(
    config: ProjectConfig,
    work: PathBuf,
    cache: PathBuf,
    hide: PathBuf,
    limit: Duration,
) -> Checked {
    if !found("bwrap") {
        return Checked::Unknown("checks need bwrap (package bubblewrap)".into());
    }
    if let Err(e) = std::fs::create_dir_all(&cache) {
        return Checked::Unknown(format!("cannot create {}: {e}", cache.display()));
    }
    for cmd in &config.checks {
        // Both streams in one pipe keep their order.
        let merged = format!("exec 2>&1\n{cmd}");
        let mut c = sandboxed(&merged, &work, &cache, &hide, config.check_network);
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = match c.spawn() {
            Ok(c) => c,
            Err(e) => return Checked::Unknown(format!("cannot run the checks: {e}")),
        };
        let (Some(mut out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
            return Checked::Unknown("no output pipe".into());
        };
        let mut tail = Vec::new();
        let mut own = String::new();
        let work = async {
            let read = async {
                let mut buf = vec![0; 16 * 1024];
                while let Ok(n @ 1..) = out.read(&mut buf).await {
                    tail.extend_from_slice(&buf[..n]);
                    if tail.len() > 4 * TAIL {
                        tail.drain(..tail.len() - TAIL);
                    }
                }
            };
            // Only bwrap itself writes here.
            tokio::join!(read, err.read_to_string(&mut own)).1.ok();
            child.wait().await
        };
        let status = tokio::time::timeout(limit, work).await;
        if own.starts_with("bwrap:") {
            return Checked::Unknown(format!("the sandbox did not start: {}", own.trim()));
        }
        let start = tail.len().saturating_sub(TAIL);
        let text = clean(&String::from_utf8_lossy(&tail[start..]));
        match status {
            Ok(Ok(s)) if s.success() => {}
            Ok(Ok(_)) => return Checked::Bad(format!("$ {cmd}\n{}", text.trim_end())),
            Ok(Err(e)) => return Checked::Unknown(e.to_string()),
            Err(_) => {
                let min = limit.as_secs() / 60;
                return Checked::Bad(format!(
                    "$ {cmd}\n{}\n(stopped after {min} minutes)",
                    text.trim_end()
                ));
            }
        }
    }
    Checked::Good
}
