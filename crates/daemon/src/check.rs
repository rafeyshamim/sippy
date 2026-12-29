//! Runs the project's commands in a sandbox: checks execute code an agent has just written, and
//! a setup runs whatever the packages bring. Only the worktree and the build folder can be written.
//! What has network does not see the user's files.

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// No network. The home folder can be read, except for keys.
    Offline,
    /// The same with network, for a project that asked for it.
    Network,
    /// Network, and of the home folder only what programs need to run.
    Packages,
}

/// What no agent and no test needs to see, in the home folder.
const SECRETS: [&str; 19] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".password-store",
    ".config/gcloud",
    ".config/gh",
    ".config/rclone",
    ".local/share/keyrings",
    ".git-credentials",
    ".netrc",
    ".pypirc",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".codex/auth.json",
    ".gemini/oauth_creds.json",
    ".claude/.credentials.json",
];

/// Where compilers and package managers live when they are installed for one user. Not their
/// settings, such as `.npmrc`: those often hold a login, and the setup has network.
const TOOLS: [&str; 19] = [
    ".asdf",
    ".bun",
    ".cargo",
    ".deno",
    ".fnm",
    ".local/bin",
    ".local/lib",
    ".local/share/fnm",
    ".local/share/mise",
    ".local/share/pnpm",
    ".local/share/uv/python",
    ".local/share/uv/tools",
    ".npm-global",
    ".nvm",
    ".proto",
    ".pyenv",
    ".rustup",
    ".sdkman",
    ".volta",
];

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute())
}

/// The keys and logins that exist here.
pub fn secrets() -> Vec<PathBuf> {
    let mut all: Vec<_> = home().iter().flat_map(|h| SECRETS.map(|d| h.join(d))).collect();
    if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        all.push(PathBuf::from(d).join(".credentials.json"));
    }
    all.retain(|p| p.exists());
    all
}

pub fn found(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// The build folder is shared by all tasks of a project, so that dependencies are compiled and
/// downloaded once. `setup`: the project brings its own packages, so cargo keeps them there, too.
pub fn build_env(cache: &Path, setup: bool) -> Vec<(String, String)> {
    let mut env = vec![
        ("CARGO_TARGET_DIR", "target"),
        ("GOCACHE", "go-build"),
        ("npm_config_cache", "npm"),
        ("PIP_CACHE_DIR", "pip"),
        ("UV_CACHE_DIR", "uv"),
    ];
    if setup {
        env.extend([
            ("CARGO_HOME", "cargo"),
            ("GOMODCACHE", "go-mod"),
            ("npm_config_store_dir", "pnpm"),
            ("YARN_CACHE_FOLDER", "yarn"),
            ("YARN_GLOBAL_FOLDER", "yarn-global"),
            ("BUN_INSTALL_CACHE_DIR", "bun"),
        ]);
    }
    let full = |d: &str| cache.join(d).to_string_lossy().into_owned();
    env.into_iter().map(|(k, d)| (k.into(), full(d))).collect()
}

/// Gives a project's own cargo folder the packages the user has already, to spare the download.
/// The files are shared until one side changes them, where the disk can do that.
async fn seed_cargo(cache: &Path) {
    let to = cache.join("cargo/registry");
    let from = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    let from = from.or_else(|| home().map(|h| h.join(".cargo"))).map(|d| d.join("registry"));
    let Some(from) = from.filter(|d| d.join("index").is_dir() && !to.exists()) else { return };
    // Under another name first: half a copy must not look like a whole one.
    let half = cache.join("cargo/registry.part");
    let _ = std::fs::remove_dir_all(&half);
    if std::fs::create_dir_all(&half).is_err() {
        return;
    }
    let mut c = Command::new("cp");
    c.args(["-a", "--reflink=auto", "--"])
        .args(["cache", "index"].map(|d| from.join(d)))
        .arg(&half);
    let run = c.stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).status();
    match tokio::time::timeout(Duration::from_secs(120), run).await {
        Ok(Ok(s)) if s.success() => drop(std::fs::rename(&half, &to)),
        _ => drop(std::fs::remove_dir_all(&half)),
    }
}

/// One set of commands, one after the other until one fails.
#[derive(Debug, Clone)]
pub struct Job {
    pub commands: Vec<String>,
    pub reach: Reach,
    /// The project has setup commands; see [`build_env`].
    pub setup: bool,
    pub work: PathBuf,
    pub cache: PathBuf,
    /// sippy's own folder: its database and the other tasks.
    pub hide: PathBuf,
    pub limit: Duration,
}

impl Job {
    fn sandboxed(&self, cmd: &str) -> Command {
        let mut c = Command::new("nice");
        c.args(["-n", "10", "bwrap", "--die-with-parent", "--new-session", "--unshare-all"]);
        let network = self.reach != Reach::Offline;
        if network {
            c.arg("--share-net");
        }
        // Sockets in /run would be a way out: the session bus can start programs.
        c.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
        c.args(["--tmpfs", "/tmp", "--tmpfs", "/run"]);
        for d in ["/run/systemd/resolve", "/run/NetworkManager/resolv.conf"] {
            if network {
                c.args(["--ro-bind-try", d, d]);
            }
        }
        if let Some(home) = home().filter(|_| self.reach == Reach::Packages) {
            c.arg("--tmpfs").arg(&home);
            for d in TOOLS.map(|d| home.join(d)) {
                c.arg("--ro-bind-try").arg(&d).arg(&d);
            }
        }
        for s in secrets() {
            if s.is_dir() {
                c.arg("--tmpfs").arg(s);
            } else {
                c.args(["--ro-bind", "/dev/null"]).arg(s);
            }
        }
        c.arg("--tmpfs").arg(&self.hide);
        for d in [&self.work, &self.cache] {
            c.arg("--bind").arg(d).arg(d);
        }
        c.arg("--chdir").arg(&self.work);
        c.args(["--", "sh", "-c", cmd]);
        c.envs(build_env(&self.cache, self.setup));
        c.env("XDG_CACHE_HOME", self.cache.join("xdg")).env("TMPDIR", "/tmp");
        c.env_remove("XDG_RUNTIME_DIR").env_remove("DBUS_SESSION_BUS_ADDRESS").env("CI", "1");
        if network {
            // A login in a variable must not travel.
            for (k, _) in std::env::vars_os() {
                let name = k.to_string_lossy().to_uppercase();
                if ["TOKEN", "SECRET", "PASSWORD", "API_KEY"].iter().any(|w| name.contains(w)) {
                    c.env_remove(k);
                }
            }
        }
        c
    }

    pub async fn run(self) -> Checked {
        if !found("bwrap") {
            return Checked::Unknown("sippy needs bwrap (package bubblewrap)".into());
        }
        if let Err(e) = std::fs::create_dir_all(&self.cache) {
            return Checked::Unknown(format!("cannot create {}: {e}", self.cache.display()));
        }
        if self.setup && self.work.join("Cargo.toml").is_file() {
            seed_cargo(&self.cache).await;
        }
        for cmd in &self.commands {
            // Both streams in one pipe keep their order.
            let merged = format!("exec 2>&1\n{cmd}");
            let mut c = self.sandboxed(&merged);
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
            let status = tokio::time::timeout(self.limit, work).await;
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
                    let min = self.limit.as_secs() / 60;
                    return Checked::Bad(format!(
                        "$ {cmd}\n{}\n(stopped after {min} minutes)",
                        text.trim_end()
                    ));
                }
            }
        }
        Checked::Good
    }
}

/// Whether the sandbox works on this computer; if not, what it said.
pub async fn works() -> Result<(), String> {
    let dir = std::env::temp_dir();
    let job = Job {
        commands: vec!["true".into()],
        reach: Reach::Offline,
        setup: false,
        work: dir.clone(),
        cache: dir.clone(),
        hide: dir,
        limit: Duration::from_secs(10),
    };
    match job.run().await {
        Checked::Good => Ok(()),
        Checked::Bad(why) | Checked::Unknown(why) => Err(why),
    }
}
