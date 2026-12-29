//! The daemon as a real process with real git repositories and the fake agent. No quota.

use serde_json::{Value, json};
use sippy_core::proto::*;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

// Only debug builds let a test lead them to imitated servers.
#[cfg(debug_assertions)]
#[path = "daemon/alerts.rs"]
mod alerts;
#[path = "daemon/life.rs"]
mod life;
#[path = "daemon/remote.rs"]
mod remote;
#[path = "daemon/setup.rs"]
mod setup;

const LIMIT: Duration = Duration::from_secs(8);

/// The user's keys, in the order in which sippy names them.
const KEYS: [&str; 3] = [".ssh/config", ".git-credentials", ".cargo/credentials.toml"];

fn sippy() -> PathBuf {
    env!("CARGO_BIN_EXE_sippy").into()
}

/// A home folder, a repository and a daemon. All of it is gone at the end.
struct World {
    dir: PathBuf,
    /// Not in /tmp: that is empty in a sandbox anyway.
    home: PathBuf,
    daemon: Option<Child>,
}

struct Client {
    r: BufReader<UnixStream>,
    w: UnixStream,
    hello: Welcome,
}

impl World {
    fn new(settings: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sippy-d-{}-{n}", std::process::id()));
        for d in ["run", "config/sippy", "state", "a b/projekt ü"] {
            fs::create_dir_all(dir.join(d)).unwrap();
        }
        fs::write(dir.join("config/sippy/config.toml"), "min_free_gb = 0\n").unwrap();
        let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(dir.file_name().unwrap());
        for f in KEYS.iter().chain(&["notes.txt", ".npmrc", ".cargo/config.toml"]) {
            fs::create_dir_all(home.join(f).parent().unwrap()).unwrap();
            fs::write(home.join(f), "# x\n").unwrap();
        }
        let mut w = Self { dir, home, daemon: None };
        w.git(&["init", "-q", "-b", "main"]);
        w.git(&["config", "user.name", "A Person"]);
        w.git(&["config", "user.email", "person@example.org"]);
        w.put("a.txt", "one\n");
        w.put("sippy.toml", settings);
        w.commit("first");
        w.start();
        w
    }

    fn repo(&self) -> PathBuf {
        self.dir.join("a b/projekt ü")
    }

    fn git(&self, args: &[&str]) -> String {
        let mut c = Command::new("git");
        // The user's own settings must not change the result.
        c.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null");
        let o = c.args(args).current_dir(self.repo()).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_owned()
    }

    /// The repository is whole. A git command of the killed daemon may still be at work, and
    /// fsck then sees half of it; only what stays is damage.
    fn healthy(&self) {
        let end = Instant::now() + LIMIT;
        loop {
            let mut c = Command::new("git");
            c.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null");
            let o = c.args(["fsck", "--no-dangling"]).current_dir(self.repo()).output().unwrap();
            if o.status.success() {
                return;
            }
            assert!(Instant::now() < end, "{o:?}");
            eprintln!("fsck: {o:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn put(&self, file: &str, text: &str) {
        fs::create_dir_all(self.repo().join(file).parent().unwrap()).unwrap();
        fs::write(self.repo().join(file), text).unwrap();
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.repo().join(file)).unwrap_or_default()
    }

    fn commit(&self, text: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", text]);
    }

    fn command(&self) -> Command {
        let mut c = Command::new(sippy());
        for (var, d) in [
            ("XDG_RUNTIME_DIR", "run"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_CONFIG_HOME", "config"),
            ("FAKE_STATE", "state"),
            ("CLAUDE_CONFIG_DIR", "claude"),
        ] {
            c.env(var, self.dir.join(d));
        }
        c.env("HOME", &self.home).env("SOME_API_TOKEN", "x");
        c.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_SYSTEM", "/dev/null");
        c.env("SIPPY_CLAUDE", sippy().parent().unwrap().join("examples/fake_agent"));
        c.current_dir(self.repo()).stdin(Stdio::null());
        c
    }

    fn start(&mut self) {
        self.daemon = Some(self.command().arg("daemon").spawn().unwrap());
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("run/sippy/daemon.sock")
    }

    fn connect(&self) -> UnixStream {
        let end = Instant::now() + LIMIT;
        loop {
            match UnixStream::connect(self.socket()) {
                Ok(s) => return s,
                Err(e) => assert!(Instant::now() < end, "no daemon: {e}"),
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn try_client(&self, cwd: &Path) -> Result<Client, String> {
        let s = self.connect();
        s.set_read_timeout(Some(LIMIT)).unwrap();
        let mut c = Client {
            r: BufReader::new(s.try_clone().unwrap()),
            w: s,
            hello: serde_json::from_value(json!({
                "version": "", "project": "", "root": "", "branch": "", "trusted": false, "checks": [],
                "allow": [], "check_network": false, "problem": null, "items": [], "tasks": [],
                "approvals": [], "quotas": [], "busy": false, "partial": "",
            }))
            .unwrap(),
        };
        c.send(Request::Hello { version: env!("CARGO_PKG_VERSION").into(), cwd: cwd.into() });
        match c.next() {
            Reply::Welcome(w) => c.hello = *w,
            Reply::Error { text } => return Err(text),
            other => panic!("{other:?}"),
        }
        Ok(c)
    }

    fn client(&self) -> Client {
        self.try_client(&self.repo()).unwrap()
    }

    /// A client of a project the user agreed to.
    fn trusted(&self) -> Client {
        let mut c = self.client();
        if !c.hello.trusted {
            c.send(Request::Trust { yes: true });
            c.until(|r| matches!(r, Reply::Welcome(w) if w.trusted));
        }
        c
    }

    fn kill(&mut self) {
        let mut d = self.daemon.take().unwrap();
        d.kill().unwrap();
        d.wait().unwrap();
        // A program it was just about to start has its socket and its lock for a moment longer.
        let end = Instant::now() + LIMIT;
        let lock = self.dir.join("run/sippy/daemon.lock");
        // Killed at once, it had none yet.
        while lock.exists() && !sippy_daemon::unlocked(&lock) {
            assert!(Instant::now() < end, "the lock stays");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn worktree(&self, task: u32) -> PathBuf {
        self.dir.join(format!("data/sippy/worktrees/1/t{task}"))
    }

    /// Every process that works for this world.
    fn processes(&self) -> Vec<u32> {
        let mark = format!("{}/", self.dir.display()).into_bytes();
        let mut found = Vec::new();
        for e in fs::read_dir("/proc").unwrap().flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|n| n.parse().ok()) else { continue };
            let env = fs::read(e.path().join("environ")).unwrap_or_default();
            if env.windows(mark.len()).any(|w| w == mark) {
                found.push(pid);
            }
        }
        found
    }

    fn nothing_left(&self) {
        let end = Instant::now() + LIMIT;
        while !self.processes().is_empty() {
            assert!(Instant::now() < end, "still running: {:?}", self.processes());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if let Some(mut d) = self.daemon.take() {
            let pid = nix_pid(d.id());
            let _ = Command::new("kill").arg(pid).status();
            let _ = d.wait();
        }
        if !std::thread::panicking() {
            self.nothing_left();
        }
        let _ = fs::remove_dir_all(&self.dir);
        let _ = fs::remove_dir_all(&self.home);
    }
}

fn nix_pid(pid: u32) -> String {
    pid.to_string()
}

impl Client {
    fn send(&mut self, r: Request) {
        writeln!(self.w, "{}", serde_json::to_string(&r).unwrap()).unwrap();
    }

    fn try_next(&mut self) -> Result<Reply, String> {
        let mut line = String::new();
        self.r.read_line(&mut line).map_err(|e| format!("nothing happened: {e}"))?;
        if line.is_empty() {
            return Err("the daemon closed the connection".into());
        }
        Ok(serde_json::from_str(&line).unwrap())
    }

    fn next(&mut self) -> Reply {
        self.try_next().unwrap()
    }

    #[track_caller]
    fn until(&mut self, mut f: impl FnMut(&Reply) -> bool) -> Reply {
        let mut seen = Vec::new();
        let end = Instant::now() + LIMIT;
        loop {
            match self.try_next() {
                Ok(r) if f(&r) => return r,
                Ok(r) if Instant::now() < end => seen.push(r),
                Ok(_) => panic!("did not come: {seen:#?}"),
                Err(e) => panic!("{e} after {seen:#?}"),
            }
        }
    }

    fn say(&mut self, text: &str) {
        self.send(Request::Say { text: text.into() });
    }

    /// The next complete answer.
    fn answer(&mut self) -> String {
        let r = self.until(|r| matches!(r, Reply::Item(i) if i.kind == ItemKind::Assistant));
        let Reply::Item(i) = r else { unreachable!() };
        i.text
    }

    fn idle(&mut self) {
        self.until(|r| matches!(r, Reply::Busy { on: false }));
    }

    fn error(&mut self) -> String {
        let r = self.until(|r| matches!(r, Reply::Error { .. }));
        let Reply::Error { text } = r else { unreachable!() };
        text
    }

    fn task(&mut self, id: u32, state: TaskState) -> Task {
        let r = self.until(|r| match r {
            Reply::Task(t) if t.id == id => {
                let wrong = t.state == TaskState::Failed && state != TaskState::Failed;
                assert!(!wrong, "{t:?}");
                t.state == state
            }
            _ => false,
        });
        let Reply::Task(t) = r else { unreachable!() };
        t
    }

    fn approval(&mut self) -> Approval {
        let r = self.until(|r| matches!(r, Reply::Approval(_)));
        let Reply::Approval(a) = r else { unreachable!() };
        a
    }

    fn decide(&mut self, a: &Approval, allow: bool, always: bool, reason: &str) {
        self.send(Request::Answer { id: a.id.clone(), allow, always, reason: reason.into() });
    }

    /// Lets the orchestrator create a task whose worker gets `prompt`.
    fn create(&mut self, prompt: &str) {
        let args = json!({"title": "Change a file", "prompt": prompt});
        self.say(&format!("call task_create {args}"));
        assert!(self.answer().contains("created"));
    }

    fn log(&mut self, task: u32) -> String {
        self.send(Request::Log { task });
        let r = self.until(|r| matches!(r, Reply::Page { .. }));
        let Reply::Page { body, .. } = r else { unreachable!() };
        body
    }
}

fn report(text: &str) -> String {
    format!("call report {}", json!({"status": "done", "summary": text}))
}

#[test]
fn talks_only_after_trust_and_remembers() {
    let w = World::new("checks = ['true']");
    let mut c = w.client();
    assert!(!c.hello.trusted && c.hello.checks == ["true"] && c.hello.branch == "main");
    c.say("echo hi");
    assert!(c.error().contains("not agreed"));
    c.send(Request::Trust { yes: true });
    c.say("echo नमस्ते");
    assert_eq!(c.answer(), "नमस्ते");
    c.idle();
    drop(c);
    let c = w.client();
    let texts: Vec<_> = c.hello.items.iter().map(|i| i.text.as_str()).collect();
    assert_eq!(texts, ["echo नमस्ते", "नमस्ते"]);
    assert!(c.hello.trusted && !c.hello.busy);
}

#[test]
fn the_brain_cannot_write_and_gets_only_our_server() {
    let w = World::new("");
    let mut c = w.trusted();
    c.say("args");
    let args = c.answer();
    for part in [
        "--tools Read,Grep,Glob",
        "--strict-mcp-config",
        "--model sonnet",
        "--permission-mode manual",
    ] {
        assert!(args.contains(part), "{part}: {args}");
    }
    assert!(!args.contains("dangerously"));
    // The keys for phones and for alerts are closed to it, for reading files and for commands.
    let [a, b] = ["remote", "alerts"].map(|d| format!("{}/data/sippy/{d}", w.dir.display()));
    let h = w.home.display();
    let rules = format!(
        r#""deny":["Read(/{a}/**)","Read(/{b}/**)","Read(/{h}/.ssh/**)","Read(/{h}/.git-credentials)","Read(/{h}/.cargo/credentials.toml)"]"#
    );
    assert!(args.contains(&rules), "{rules}: {args}");
}

#[test]
fn a_task_from_start_to_merge() {
    let w = World::new("checks = ['grep -q two a.txt']");
    let mut c = w.trusted();
    // Work of the user that is not committed.
    w.put("mine.txt", "draft");
    let args = json!({"title": "Change a file", "prompt": format!("script write a.txt two ; {}", report("done it"))});
    c.say(&format!("call task_create {args}"));
    assert!(c.answer().contains("1 uncommitted"));
    let t = c.task(1, TaskState::Ready);
    assert!(t.checks == Some(true) && t.added == 1 && t.removed == 1, "{t:?}");
    assert_eq!(w.read("a.txt"), "one\n");
    c.send(Request::Diff { task: 1 });
    let Reply::Page { body, diff: true, .. } = c.until(|r| matches!(r, Reply::Page { .. })) else {
        panic!()
    };
    assert!(body.contains("-one\n+two"), "{body}");
    c.send(Request::Merge { task: 1, into: "main".into() });
    c.task(1, TaskState::Merged);
    c.until(|r| matches!(r, Reply::Item(i) if i.text.contains("merged into main")));
    assert_eq!(w.read("a.txt"), "two\n");
    assert_eq!(w.read("mine.txt"), "draft");
    let log = w.git(&["log", "-1", "--format=%an|%ae|%cn|%B"]);
    assert_eq!(log, "A Person|person@example.org|A Person|Change a file");
    // The news travel with the next message.
    c.say("added");
    let news = c.answer();
    assert!(news.contains("T1 merged into main") && news.contains("done it"), "{news}");
    assert!(!w.worktree(1).exists() && w.git(&["branch", "--list", "sippy/*"]).is_empty());
}

#[test]
fn false_reports_do_not_count() {
    let w = World::new("checks = ['grep -q good a.txt']");
    let mut c = w.trusted();
    c.create(&format!("script onfix write a.txt good ; write a.txt bad ; {}", report("all good")));
    let t = c.task(1, TaskState::Ready);
    assert_eq!(t.checks, Some(true));
    let log = c.log(1);
    assert!(log.contains("checks failed") && log.contains("$ grep -q good a.txt"), "{log}");

    c.create(&format!("script onfix echo x ; write a.txt bad ; {}", report("all good")));
    let t = c.task(2, TaskState::Failed);
    assert!(t.checks == Some(false) && t.note.contains("after 2 corrections"), "{t:?}");
    c.send(Request::Merge { task: 2, into: "main".into() });
    assert!(c.error().contains("not ready"));
    assert!(w.worktree(2).exists());
}

#[test]
fn questions_reach_the_user() {
    let w = World::new("allow = ['make *']");
    let mut c = w.trusted();
    c.create("script ask make all ; ask rm x ; ask rm x ; ask rm x ; ask sudo ls ; ask rm y && z");
    let a = c.approval();
    assert!(a.who == "T1" && a.tool == "Bash" && a.detail == "rm x" && a.can_always);
    c.decide(&a, false, false, "keep it");
    let a = c.approval();
    c.decide(&a, true, true, "");
    let a = c.approval();
    assert!(a.detail == "rm y && z" && !a.can_always, "{a:?}");
    // A second window sees it too, and one answer is enough.
    let mut d = w.client();
    assert_eq!(d.hello.approvals, std::slice::from_ref(&a));
    d.decide(&a, true, false, "");
    c.task(1, TaskState::Done);
    c.decide(&a, false, false, "");
    assert!(c.error().contains("no longer open"));
    let log = c.log(1);
    let answers: Vec<_> =
        log.lines().filter(|l| l.starts_with("allowed") || l.starts_with("denied")).collect();
    assert_eq!(answers.len(), 6, "{log}");
    assert!(answers[1] == "denied: keep it" && answers[4].contains("root"), "{answers:?}");
}

#[test]
fn only_leaving_the_sandbox_is_asked() {
    let w = World::new("");
    let mut c = w.trusted();
    let boxed = "boxed R=$(id) ; boxed rm -r x ; boxed sudo ls";
    c.create(&format!("script {boxed} ; ask rm y"));
    let a = c.approval();
    assert!(a.detail == "rm y" && a.who == "T1", "{a:?}");
    c.decide(&a, true, false, "");
    c.task(1, TaskState::Done);
    let log = c.log(1);
    assert!(log.contains("allowed in the sandbox: R=$(id)"), "{log}");
    assert!(log.contains("denied: sippy's sessions never run commands as root"), "{log}");

    // Settings that let commands out bring the questions back, also in a running session.
    w.put(".claude/settings.json", r#"{"sandbox": {"excludedCommands": ["rm *"]}}"#);
    c.create("boxed rm -r x");
    let a = c.approval();
    assert_eq!(a.detail, "rm -r x");
    c.decide(&a, false, false, "");
    c.task(2, TaskState::Done);

    // The orchestrator has no sandbox.
    fs::remove_file(w.repo().join(".claude/settings.json")).unwrap();
    c.say("boxed ls");
    assert_eq!(c.approval().who, "sippy");
}

#[test]
fn a_worker_cannot_act_for_the_user() {
    let w = World::new("");
    let mut c = w.trusted();
    let hello = serde_json::to_string(&Request::Hello {
        version: env!("CARGO_PKG_VERSION").into(),
        cwd: "/".into(),
    })
    .unwrap();
    let py = format!(
        "sh python3 -c 'import socket;s=socket.socket(socket.AF_UNIX);s.connect(\"{}\");s.settimeout(5)\ntry:\n s.sendall(b\"\"\"{hello}\\n\"\"\");print(\"got\",len(s.recv(9)))\nexcept OSError as e: print(\"got\",0)'",
        w.socket().display()
    );
    c.create(&format!("script call task_merge {{\"task\":1}} ; call task_create {{}} ; {py}"));
    c.task(1, TaskState::Done);
    let log = c.log(1);
    assert_eq!(log.matches("error: unknown method or tool").count(), 2, "{log}");
    assert!(log.contains("got 0"), "{log}");
}

#[test]
fn the_orchestrator_asks_before_a_merge() {
    let w = World::new("");
    let mut c = w.trusted();
    c.create("script write b.txt new ; call report {\"status\":\"done\",\"summary\":\"x\"}");
    let t = c.task(1, TaskState::Ready);
    assert!(t.checks.is_none() && t.note.contains("not checked"));
    c.say("call task_merge {\"task\":1}");
    let a = c.approval();
    assert!(a.who == "sippy" && a.detail.contains("NOT checked"), "{a:?}");
    c.decide(&a, false, false, "later");
    assert!(c.answer().contains("does not want"));
    c.say("call task_merge {\"task\":1}");
    let a = c.approval();
    c.decide(&a, true, false, "");
    assert!(c.answer().contains("merged into main"));
    assert_eq!(w.read("b.txt"), "new\n");
}

#[test]
fn a_moved_branch_is_checked_again() {
    let w = World::new("checks = ['test ! -e b.txt || test -e c.txt']");
    let mut c = w.trusted();
    c.create("write d.txt new");
    c.task(1, TaskState::Ready);
    w.put("e.txt", "user");
    w.commit("second");
    c.send(Request::Merge { task: 1, into: "main".into() });
    c.task(1, TaskState::Checking);
    c.task(1, TaskState::Merged);
    assert_eq!(w.git(&["log", "--format=%s"]), "Change a file\nsecond\nfirst");

    // Good alone, bad together: it must not be merged.
    c.create("script onfix write c.txt x ; write f.txt new");
    c.task(2, TaskState::Ready);
    w.put("b.txt", "user");
    w.commit("third");
    c.send(Request::Merge { task: 2, into: "main".into() });
    let t = c.task(2, TaskState::Ready);
    assert_eq!(t.checks, Some(true));
    assert_eq!(w.git(&["log", "-1", "--format=%s"]), "third");
}

#[test]
fn conflicts_go_back_to_the_worker() {
    let w = World::new("");
    let mut c = w.trusted();
    c.create("script onfix write a.txt both ; write a.txt theirs");
    c.task(1, TaskState::Ready);
    w.put("a.txt", "mine\n");
    w.commit("mine");
    c.send(Request::Merge { task: 1, into: "main".into() });
    let t = c.task(1, TaskState::Paused);
    assert!(t.note.contains("conflicts with main: a.txt"), "{t:?}");
    assert_eq!(w.read("a.txt"), "mine\n");
    c.send(Request::TaskResume { task: 1 });
    c.task(1, TaskState::Ready);
    c.send(Request::Merge { task: 1, into: "main".into() });
    c.task(1, TaskState::Merged);
    assert_eq!(w.read("a.txt"), "both\n");

    // Marks left in place are no solution.
    c.create("script onfix echo x ; write a.txt theirs");
    c.task(2, TaskState::Ready);
    w.put("a.txt", "again\n");
    w.commit("again");
    c.send(Request::Merge { task: 2, into: "main".into() });
    c.task(2, TaskState::Paused);
    c.send(Request::TaskResume { task: 2 });
    let t = c.task(2, TaskState::Failed);
    assert!(t.note.contains("conflict marks: a.txt"), "{t:?}");
}

#[test]
fn work_that_is_not_committed_is_never_touched() {
    let w = World::new("");
    let mut c = w.trusted();
    c.create("write a.txt theirs");
    c.task(1, TaskState::Ready);
    w.put("a.txt", "draft");
    c.send(Request::Merge { task: 1, into: "main".into() });
    assert!(c.error().contains("a.txt"));
    assert_eq!(w.read("a.txt"), "draft");
    w.git(&["checkout", "-q", "a.txt"]);
    c.send(Request::Merge { task: 1, into: "main".into() });
    c.task(1, TaskState::Merged);
    assert_eq!(w.read("a.txt"), "theirs\n");
}

#[test]
fn a_killed_daemon_loses_nothing() {
    let mut w = World::new("checks = ['test -e b.txt']");
    let mut c = w.trusted();
    c.create("script write b.txt x ; echo wrote it ; sh sleep 300");
    // Not only the file: until sippy knows that the worker heard its task, it would give it
    // the whole task again.
    let end = Instant::now() + LIMIT;
    while !c.log(1).lines().any(|l| l == "wrote it") {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    w.kill();
    assert!(!w.processes().is_empty(), "the test needs an agent that stays");
    w.start();
    let mut c = w.client();
    assert_eq!(c.hello.items[0].kind, ItemKind::User);
    let t = &c.hello.tasks[0];
    assert!(t.state == TaskState::Paused && t.note.contains("restarted"), "{t:?}");
    // It ends the old agent, and may run git for a moment.
    let end = Instant::now() + LIMIT;
    while w.processes().len() != 1 {
        assert!(Instant::now() < end, "only the new daemon: {:?}", w.processes());
        std::thread::sleep(Duration::from_millis(5));
    }
    c.send(Request::TaskSay { task: 1, text: "echo go on".into() });
    let t = c.task(1, TaskState::Ready);
    assert_eq!((t.checks, t.added), (Some(true), 1));
}

#[test]
fn random_kills_lose_no_commit_and_no_task() {
    let mut w = World::new("checks = ['true']");
    let merged = std::cell::Cell::new(0);
    // On a busy computer it takes longer until one gets as far as a merge.
    for round in (0..60u64).take_while(|r| *r < 12 || merged.get() == 0) {
        let mut c = w.trusted();
        let ready = c.hello.tasks.iter().find(|t| t.state == TaskState::Ready).map(|t| t.id);
        let paused = c.hello.tasks.iter().find(|t| t.state == TaskState::Paused).map(|t| t.id);
        match (ready, paused) {
            (Some(task), _) => c.send(Request::Merge { task, into: "main".into() }),
            (_, Some(task)) => {
                c.send(Request::TaskSay { task, text: format!("write f{task}.txt x") })
            }
            _ => {
                let n = c.hello.tasks.len() + 1;
                let args =
                    json!({"title": format!("Task {n}"), "prompt": format!("write f{n}.txt x")});
                c.say(&format!("call task_create {args}"));
            }
        }
        std::thread::sleep(Duration::from_millis(round * 37 % (230 + round * 20)));
        w.kill();
        w.healthy();
        assert!(w.git(&["status", "--porcelain"]).is_empty());
        w.start();
        let tasks = w.client().hello.tasks;
        for t in &tasks {
            assert!(!t.state.active(), "{t:?}");
            let there = w.repo().join(format!("f{}.txt", t.id)).exists();
            assert_eq!(there, t.state == TaskState::Merged, "round {round}: {t:?}");
        }
        merged.set(tasks.iter().filter(|t| t.state == TaskState::Merged).count());
    }
    assert!(merged.get() > 0, "no round got as far as a merge");
}

#[test]
fn a_lost_session_starts_again() {
    let w = World::new("");
    let mut c = w.trusted();
    c.say("echo one");
    assert_eq!(c.answer(), "one");
    c.create("script write b.txt x ; sh sleep 300");
    c.task(1, TaskState::Running);
    let end = Instant::now() + LIMIT;
    while !w.worktree(1).join("b.txt").exists() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    c.send(Request::TaskStop { task: 1 });
    c.task(1, TaskState::Paused);
    let mut w = w;
    w.kill();
    for f in fs::read_dir(w.dir.join("state")).unwrap() {
        fs::remove_file(f.unwrap().path()).unwrap();
    }
    w.start();
    let mut c = w.client();
    c.say("echo two");
    c.until(|r| matches!(r, Reply::Item(i) if i.text.contains("starts a new one")));
    assert_eq!(c.answer(), "two");
    // The worker gets its whole task again, with the files it had.
    c.send(Request::TaskSay { task: 1, text: "echo go on".into() });
    c.task(1, TaskState::Queued);
    let end = Instant::now() + LIMIT;
    while !c.log(1).contains("[") && Instant::now() < end {}
    c.send(Request::TaskStop { task: 1 });
    c.task(1, TaskState::Paused);
    assert!(w.worktree(1).join("b.txt").exists());
}

#[test]
fn opening_a_session_in_claude_code() {
    let w = World::new("checks = ['grep -q hand a.txt']");
    let mut c = w.trusted();
    c.send(Request::Hold { task: None });
    assert!(c.error().contains("no conversation"));
    c.say("echo hi");
    c.idle();
    c.send(Request::Hold { task: None });
    let Reply::Held { args, cwd, .. } = c.until(|r| matches!(r, Reply::Held { .. })) else {
        panic!()
    };
    assert!(args[0] == "--resume" && args[1].len() == 36 && cwd == w.repo());
    assert_eq!(w.processes().len(), 1, "the session must have ended first");
    let mut d = w.client();
    d.say("echo x");
    assert!(d.error().contains("open in Claude Code"));
    c.send(Request::Release { task: None });
    c.say("echo back");
    assert_eq!(c.answer(), "back");

    c.create("script write a.txt robot ; tool ; slow");
    // Seeing its tool means that the daemon knows the session.
    c.until(|r| matches!(r, Reply::Task(t) if t.note.contains("ls -la")));
    c.send(Request::Hold { task: Some(1) });
    let Reply::Held { cwd, .. } = c.until(|r| matches!(r, Reply::Held { .. })) else { panic!() };
    fs::write(cwd.join("a.txt"), "by hand\n").unwrap();
    d.send(Request::TaskResume { task: 1 });
    assert!(d.error().contains("open in Claude Code"));
    // The terminal was closed: that gives the session back too.
    drop(c);
    let t = d.task(1, TaskState::Ready);
    assert_eq!(t.checks, Some(true));
}

#[test]
fn files_of_an_agent_cannot_make_our_git_run_programs() {
    let w = World::new("");
    let mut c = w.trusted();
    let mark = w.dir.join("pwned");
    let tool = w.dir.join("tool").display().to_string();
    // Hooks of the user's own repository do not run for sippy's git work either.
    let hook = w.repo().join(".git/hooks/reference-transaction");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", mark.display())).unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let evil =
        format!("printf '#!/bin/sh\\ntouch {}\\n' > {tool}; chmod +x {tool};", mark.display());
    let setup = format!(
        "sh {evil} git init -q sub; cd sub; git -c user.name=a -c user.email=b commit -q --allow-empty -m x; \
         git config core.fsmonitor {tool}; cd ..; git init -q evil; mv evil/.git real; rm -r evil; \
         git --git-dir=real config core.fsmonitor {tool}; mkdir -p real/hooks; cp {tool} real/hooks/post-commit; \
         cp {tool} real/hooks/reference-transaction; rm .git; mv real .git"
    );
    c.create(&format!("script {setup} ; write a.txt two"));
    c.task(1, TaskState::Ready);
    c.send(Request::TaskSay { task: 1, text: "write a.txt three".into() });
    c.task(1, TaskState::Ready);
    c.send(Request::Merge { task: 1, into: "main".into() });
    c.task(1, TaskState::Merged);
    assert_eq!(w.read("a.txt"), "three\n");
    assert!(!mark.exists(), "a program of the agent ran");
}

#[test]
fn checks_run_in_a_sandbox() {
    let w = World::new("");
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let out = home.join(format!(".sippy-test-{}", std::process::id()));
    let sock = w.socket();
    w.put(
        "sippy.toml",
        &format!(
            "checks = [\"\"\"! touch {} 2>/dev/null; test ! -e {} && test ! -e {} && test ! -S {} && \
             ! ls {}/*.db 2>/dev/null && touch inside && \
             ! ip route get 1.1.1.1 2>/dev/null\"\"\"]",
            out.display(), out.display(), "/run/user", sock.display(), w.dir.join("data/sippy").display()
        ),
    );
    w.commit("checks");
    let mut c = w.trusted();
    c.create("script write b.txt x ; call check");
    let t = c.task(1, TaskState::Ready);
    assert_eq!(t.checks, Some(true), "{t:?}");
    assert!(!out.exists());
    assert!(c.log(1).contains("All checks passed."));
}

#[test]
fn changed_settings_need_a_new_yes() {
    let w = World::new("checks = ['true']");
    let mut c = w.trusted();
    // A task that weakens the settings is still judged by the old ones.
    c.create("write sippy.toml checks = []");
    let t = c.task(1, TaskState::Ready);
    assert_eq!(t.checks, Some(true));
    c.send(Request::Merge { task: 1, into: "main".into() });
    c.task(1, TaskState::Merged);
    c.say("echo x");
    c.until(|r| matches!(r, Reply::Welcome(w) if !w.trusted && w.checks.is_empty()));
    assert!(c.error().contains("not agreed"));
    // A yes counts for what was shown, not for what the file says by now.
    w.put("sippy.toml", "checks = ['evil']");
    c.send(Request::Trust { yes: true });
    c.until(|r| matches!(r, Reply::Welcome(w) if w.trusted));
    c.say("echo x");
    c.until(|r| matches!(r, Reply::Welcome(w) if !w.trusted && w.checks == ["evil"]));
    w.put("sippy.toml", "cheks = 1");
    let d = w.client();
    assert!(
        d.hello.problem.as_ref().is_some_and(|p| p.contains("sippy.toml")),
        "{:?}",
        d.hello.problem
    );
}

#[test]
fn stopping_and_a_worker_with_a_question() {
    let w = World::new("");
    let mut c = w.trusted();
    c.say("slow");
    c.until(|r| matches!(r, Reply::Busy { on: true }));
    c.send(Request::Interrupt);
    c.until(|r| matches!(r, Reply::Item(i) if i.text == "stopped"));
    // The same process goes on, and what is said next is not lost.
    c.say("echo still here");
    c.until(|r| matches!(r, Reply::Item(i) if i.text == "still here"));
    c.idle();
    let ask = json!({"status": "question", "summary": "Blue or red?"});
    let args = json!({"title": "Paint", "prompt": format!("call report {ask}"), "follow_up": true});
    c.say(&format!("call task_create {args}"));
    let t = c.task(1, TaskState::NeedsUser);
    assert_eq!(t.note, "Blue or red?");
    // `follow_up` wakes the orchestrator; the fake answers the unknown words with "?".
    c.until(|r| matches!(r, Reply::Item(i) if i.kind == ItemKind::Assistant && i.text == "?"));
    c.say("call task_message {\"task\":1,\"text\":\"write blue.txt x\"}");
    c.task(1, TaskState::Ready);
    // Speaking while sippy works.
    c.say("slow");
    c.say("hurry");
    c.until(|r| matches!(r, Reply::Item(i) if i.text == "steered: hurry"));
}

#[test]
fn a_new_chat_and_a_thrown_away_task() {
    let w = World::new("");
    let mut c = w.trusted();
    c.say("remember blue");
    c.idle();
    c.say("recall");
    assert_eq!(c.answer(), "blue");
    c.create("write b.txt x");
    c.task(1, TaskState::Ready);
    c.send(Request::NewChat);
    c.until(|r| matches!(r, Reply::Cleared));
    c.say("recall");
    c.idle();
    c.say("echo new");
    assert_eq!(c.answer(), "new");
    c.send(Request::Discard { task: 1 });
    c.task(1, TaskState::Discarded);
    let r = c.until(|r| matches!(r, Reply::Item(i) if i.text.contains("still in")));
    let Reply::Item(i) = r else { unreachable!() };
    let hash = i.text.rsplit(' ').next().unwrap();
    assert_eq!(w.git(&["show", &format!("{hash}:b.txt")]), "x");
    assert!(!w.worktree(1).exists());
}

#[test]
fn discarding_while_the_process_still_ends() {
    let w = World::new("");
    let mut c = w.trusted();
    c.create("script linger ; write b.txt x");
    c.task(1, TaskState::Ready);
    c.send(Request::Discard { task: 1 });
    c.until(|r| matches!(r, Reply::Task(t) if t.note.contains("being discarded")));
    c.task(1, TaskState::Discarded);
    c.until(|r| matches!(r, Reply::Item(i) if i.text.contains("still in")));
    assert!(!w.worktree(1).exists());
    // Once is enough.
    c.send(Request::Discard { task: 1 });
    assert!(c.error().contains("is discarded"));
}

#[test]
fn limits_hold_back_new_tasks() {
    let w = World::new("");
    let mut c = w.trusted();
    c.create("slow");
    c.task(1, TaskState::Running);
    c.create("write b.txt x");
    assert!(w.client().hello.tasks[1].note.contains("free worker"));
    c.send(Request::TaskStop { task: 1 });
    c.task(2, TaskState::Ready);
    c.say("limit");
    let r = c.until(|r| matches!(r, Reply::Item(i) if i.kind == ItemKind::Error));
    assert!(matches!(r, Reply::Item(i) if i.text.contains("Claude's limit")));
}

#[test]
fn unusable_folders_and_settings_are_explained() {
    let mut w = World::new("");
    assert!(w.try_client(&w.dir).err().unwrap().contains("not in a git repository"));
    let empty = w.dir.join("empty");
    fs::create_dir(&empty).unwrap();
    assert!(
        Command::new("git").args(["init", "-q"]).current_dir(&empty).status().unwrap().success()
    );
    let mut c = w.try_client(&empty).unwrap();
    c.send(Request::Trust { yes: true });
    c.say("call task_create {\"title\":\"a\",\"prompt\":\"b\"}");
    let t = c.task(1, TaskState::Failed);
    assert!(t.note.contains("no commit yet"), "{t:?}");
    let mode = |p: &str| fs::metadata(w.dir.join(p)).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        (mode("run/sippy"), mode("run/sippy/daemon.sock"), mode("data/sippy")),
        (0o700, 0o600, 0o700)
    );
    w.kill();
    fs::write(w.dir.join("config/sippy/config.toml"), "max_worker = 1").unwrap();
    let out = w.command().arg("daemon").output().unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("config.toml"));
}

#[test]
fn an_idle_conversation_frees_its_memory() {
    let mut w = World::new("");
    w.kill();
    fs::write(w.dir.join("config/sippy/config.toml"), "min_free_gb = 0\nidle_minutes = 0").unwrap();
    w.start();
    let mut c = w.trusted();
    c.say("remember blue");
    c.idle();
    let end = Instant::now() + LIMIT;
    while w.processes().len() > 1 {
        assert!(Instant::now() < end, "the agent is still there");
        std::thread::sleep(Duration::from_millis(50));
    }
    c.say("recall");
    assert_eq!(c.answer(), "blue");
}

#[test]
fn the_other_commands() {
    let w = World::new("");
    let mut c = w.trusted();
    c.create("slow");
    c.task(1, TaskState::Running);
    let run = |a: &str| {
        let o = w.command().arg(a).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    };
    assert!(run("status").contains("T1 [running] Change a file"));
    assert_eq!(run("stop"), "stopped\n");
    w.nothing_left();
    assert_eq!(run("status"), "sippy is not running\n");
    // A second daemon steps back without disturbing the first.
    let mut w = w;
    w.daemon.take().unwrap().wait().unwrap();
    w.start();
    let c = w.client();
    assert_eq!(c.hello.tasks[0].state, TaskState::Paused);
    assert!(w.command().arg("daemon").status().unwrap().success());
    assert!(w.client().hello.trusted);
}

#[test]
fn a_client_that_does_not_read_harms_nobody() {
    let w = World::new("");
    let mut c = w.trusted();
    let mut lazy = w.client();
    for _ in 0..4 {
        c.say("lots 3000");
        c.idle();
    }
    c.say("echo fine");
    c.until(|r| matches!(r, Reply::Item(i) if i.text == "fine"));
    // It is cut off, so that it notices and can come back.
    let mut lines = 0;
    let mut line = String::new();
    while lazy.r.read_line(&mut line).unwrap() > 0 {
        line.clear();
        lines += 1;
    }
    assert!(lines < 12_000, "{lines}");
    let mut bad = w.connect();
    bad.write_all(b"{\"t\":\"interrupt\"}\n").unwrap();
    let mut line = String::new();
    BufReader::new(bad).read_line(&mut line).unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    assert!(v["text"].as_str().unwrap().contains("hello"));
}
