//! Every agent adapter against the fake agent: real processes, real pipes, no quota.

use sippy_agents::{bridge::Bridge, *};
use std::{
    path::{Path, PathBuf},
    process::Command as Process,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

const LIMIT: Duration = Duration::from_secs(20);

fn sippy() -> PathBuf {
    env!("CARGO_BIN_EXE_sippy").into()
}

fn fake() -> PathBuf {
    let p = sippy().parent().unwrap().join("examples/fake_agent");
    assert!(p.exists(), "run `cargo build --examples` first");
    p
}

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("sippy-test-{}-{n}", std::process::id()));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Test {
    s: Session,
    bridge: Bridge,
    dir: Dir,
}

fn start(kind: AgentKind) -> Test {
    start_in(Dir::new(), kind)
}

fn start_in(dir: Dir, kind: AgentKind) -> Test {
    let bridge = Bridge::open(dir.0.join("run")).unwrap();
    let mut spec = Spec::new(kind, dir.0.clone(), sippy());
    spec.program = fake();
    spec.grace = Duration::from_millis(400);
    Test { s: spawn(&spec, Some(&bridge)).unwrap(), bridge, dir }
}

impl Test {
    fn send(&self, c: Command) {
        self.s.commands.send(c).unwrap();
    }

    fn prompt(&self, t: &str) {
        self.send(Command::Send(t.into()));
    }

    async fn event(&mut self) -> Event {
        tokio::time::timeout(LIMIT, self.s.events.recv())
            .await
            .expect("nothing happened")
            .expect("no events left")
    }

    async fn until(&mut self, mut f: impl FnMut(&Event) -> bool) -> Vec<Event> {
        let mut all = Vec::new();
        loop {
            let e = self.event().await;
            let found = f(&e);
            assert!(found || !matches!(e, Event::Exited { .. }), "ended early: {all:#?} {e:?}");
            all.push(e);
            if found {
                return all;
            }
        }
    }

    async fn turn(&mut self) -> (Vec<Event>, Outcome) {
        let all = self.until(|e| matches!(e, Event::TurnDone { .. })).await;
        let Some(Event::TurnDone { outcome, .. }) = all.last() else { unreachable!() };
        let outcome = outcome.clone();
        (all, outcome)
    }

    async fn approval(&mut self) -> ApprovalRequest {
        match self.until(|e| matches!(e, Event::Approval(_))).await.pop() {
            Some(Event::Approval(a)) => a,
            _ => unreachable!(),
        }
    }

    async fn rest(&mut self) -> Vec<Event> {
        let mut all = Vec::new();
        while let Some(e) =
            tokio::time::timeout(LIMIT, self.s.events.recv()).await.expect("did not end")
        {
            all.push(e);
        }
        assert!(matches!(all.last(), Some(Event::Exited { .. })), "{all:?}");
        all
    }
}

fn messages(all: &[Event]) -> Vec<&str> {
    all.iter()
        .filter_map(|e| if let Event::Message(m) = e { Some(m.as_str()) } else { None })
        .collect()
}

fn deltas(all: &[Event]) -> String {
    all.iter()
        .filter_map(|e| if let Event::Delta(m) = e { Some(m.as_str()) } else { None })
        .collect()
}

fn alive(pid: u32) -> bool {
    // A zombie is dead: only its number is left.
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
}

async fn gone(pid: u32) {
    let end = Instant::now() + LIMIT;
    while alive(pid) {
        assert!(Instant::now() < end, "process {pid} is still there");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Runs the same test for all three agents.
macro_rules! all_agents {
    ($($name:ident($kind:ident) $body:block)*) => {$(
        mod $name {
            use super::*;
            async fn go($kind: AgentKind) $body
            fn run(k: AgentKind) {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                tokio::task::LocalSet::new().block_on(&rt, go(k));
            }
            #[test] fn claude() { run(AgentKind::Claude) }
            #[test] fn codex() { run(AgentKind::Codex) }
            #[test] fn agy() { run(AgentKind::Antigravity) }
        }
    )*};
}

all_agents! {
    text_tools_usage_and_a_clean_end(k) {
        let mut t = start(k);
        t.prompt("echo नमस्ते world");
        let (all, outcome) = t.turn().await;
        assert_eq!(outcome, Outcome::Completed);
        assert!(all.iter().any(|e| matches!(e, Event::Ready { session_id, .. } if !session_id.is_empty())));
        assert_eq!(messages(&all), ["नमस्ते world"]);
        assert_eq!(deltas(&all), "नमस्ते world");
        let Some(Event::TurnDone { usage, .. }) = all.last() else { panic!() };
        assert_eq!((usage.input_tokens, usage.output_tokens), (10, 5));

        t.prompt("tool");
        let (all, _) = t.turn().await;
        assert!(all.iter().any(|e| matches!(e, Event::ToolStart { summary, .. } if summary == "ls -la")));
        assert!(all.iter().any(|e| matches!(e, Event::ToolEnd { ok: true, .. })));
        t.send(Command::Stop);
        assert!(matches!(&t.rest().await[..], [Event::Exited { code: Some(0), .. }]));
    }

    permission_allowed_and_denied(k) {
        let mut t = start(k);
        t.prompt("ask rm -rf build");
        let a = t.approval().await;
        assert_eq!(a.summary, "rm -rf build");
        t.send(Command::Answer { id: a.id, decision: Decision::Allow });
        assert_eq!(messages(&t.turn().await.0), ["allowed"]);

        t.prompt("ask sudo reboot");
        let a = t.approval().await;
        t.send(Command::Answer { id: a.id.clone(), decision: Decision::Deny(String::new()) });
        assert!(messages(&t.turn().await.0)[0].starts_with("denied"));
        // Too late, twice or wrong: no effect.
        t.send(Command::Answer { id: a.id, decision: Decision::Allow });
        t.send(Command::Answer { id: "nonsense".into(), decision: Decision::Allow });
        t.prompt("echo still here");
        assert_eq!(messages(&t.turn().await.0), ["still here"]);
    }

    interrupt_ends_the_turn_but_not_the_session(k) {
        let mut t = start(k);
        t.prompt("tool");
        t.turn().await;
        t.prompt("slow");
        tokio::time::sleep(Duration::from_millis(100)).await;
        t.send(Command::Interrupt);
        assert_eq!(t.turn().await.1, Outcome::Interrupted);
        t.prompt("echo next");
        let (all, outcome) = t.turn().await;
        assert_eq!((messages(&all), outcome), (vec!["next"], Outcome::Completed));
    }

    interrupt_while_a_question_is_open(k) {
        let mut t = start(k);
        t.prompt("ask x");
        let a = t.approval().await;
        t.send(Command::Interrupt);
        let mut gone = false;
        let mut done = false;
        while !(gone && done) {
            match t.event().await {
                Event::ApprovalGone { id } => { assert_eq!(id, a.id); gone = true; }
                Event::TurnDone { outcome, .. } => { assert_eq!(outcome, Outcome::Interrupted); done = true; }
                _ => {}
            }
        }
    }

    prompts_wait_for_each_other(k) {
        let mut t = start(k);
        for i in 0..5 {
            t.prompt(&format!("echo {i}"));
        }
        for i in 0..5 {
            assert_eq!(messages(&t.turn().await.0), [i.to_string()]);
        }
    }

    death_in_a_turn_is_reported_once(k) {
        let mut t = start(k);
        t.prompt("die");
        let all = t.rest().await;
        let ends: Vec<_> = all.iter().filter(|e| matches!(e, Event::TurnDone { .. })).collect();
        assert!(matches!(ends[..], [Event::TurnDone { outcome: Outcome::Failed { kind: FailKind::Died, .. }, .. }]), "{ends:?}");
        // The error text is kept, without its escape sequence.
        assert!(matches!(all.last(), Some(Event::Exited { code: Some(3), stderr }) if stderr.contains("crashed") && !stderr.contains('\x1b')));
    }

    strange_output_is_survived(k) {
        let mut t = start(k);
        t.prompt("garbage");
        let (all, outcome) = t.turn().await;
        assert_eq!((messages(&all), outcome), (vec!["survived"], Outcome::Completed));
        assert!(all.iter().any(|e| matches!(e, Event::Warning(w) if w.contains("not JSON"))));
        t.prompt("big");
        let (all, _) = t.turn().await;
        assert_eq!(messages(&all), ["survived"]);
        assert!(all.iter().any(|e| matches!(e, Event::Warning(w) if w.contains("dropped"))));
    }

    a_slow_reader_loses_nothing(k) {
        let mut t = start(k);
        t.prompt("flood");
        tokio::time::sleep(Duration::from_millis(600)).await;
        let (all, outcome) = t.turn().await;
        assert_eq!(outcome, Outcome::Completed);
        assert_eq!(deltas(&all).len(), 500_000);
        assert!(all.len() < 50_000, "small pieces should be joined, got {}", all.len());
    }

    the_last_words_of_an_agent_are_kept(k) {
        let mut t = start(k);
        t.prompt("lastwords");
        t.until(|e| matches!(e, Event::ToolEnd { .. })).await;
        // Read a little, pause, read on: the program is long gone by then.
        for _ in 0..3 {
            for _ in 0..2000 {
                t.event().await;
            }
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
        let all = t.rest().await;
        assert_eq!(deltas(&all), "the end");
    }

    limits_are_failures(k) {
        let mut t = start(k);
        t.prompt("limit");
        let (_, outcome) = t.turn().await;
        let Outcome::Failed { kind: why, message } = outcome else { panic!("{outcome:?}") };
        assert!(message.contains("limit reached"));
        if k != AgentKind::Antigravity {
            assert_eq!(why, FailKind::Quota);
        }
    }

    stop_in_a_turn(k) {
        let mut t = start(k);
        t.prompt("slow");
        tokio::time::sleep(Duration::from_millis(150)).await;
        t.send(Command::Stop);
        let begin = Instant::now();
        let all = t.rest().await;
        assert!(begin.elapsed() < Duration::from_secs(3));
        let ends: Vec<_> = all.iter().filter_map(|e| if let Event::TurnDone { outcome, .. } = e { Some(outcome) } else { None }).collect();
        assert_eq!(ends, [&Outcome::Interrupted]);
        gone(t.s.pid).await;
    }

    an_agent_that_ignores_everything_is_killed(k) {
        let mut t = start(k);
        t.prompt("deaf");
        t.until(|e| matches!(e, Event::Delta(d) if d.contains('f'))).await;
        t.send(Command::Stop);
        t.rest().await;
        gone(t.s.pid).await;
    }

    dropping_the_session_ends_the_agent(k) {
        let mut t = start(k);
        t.prompt("echo hi");
        t.turn().await;
        let pid = t.s.pid;
        let Test { s, bridge, dir } = t;
        drop(s);
        gone(pid).await;
        drop((bridge, dir));
    }

    nothing_the_agent_started_stays_behind(k) {
        let mut t = start(k);
        t.prompt("orphan");
        let begin = Instant::now();
        let all = t.rest().await;
        assert!(begin.elapsed() < Duration::from_secs(5), "waited for the background program");
        let child: u32 = deltas(&all).parse().unwrap();
        gone(child).await;
    }

    resume(k) {
        let mut t = start(k);
        t.prompt("remember blue");
        let (all, _) = t.turn().await;
        let id = all.iter().find_map(|e| if let Event::Ready { session_id, .. } = e { Some(session_id.clone()) } else { None }).unwrap();
        t.send(Command::Stop);
        t.rest().await;

        let mut spec = Spec::new(k, t.dir.0.clone(), sippy());
        spec.program = fake();
        spec.resume = Some(id.clone());
        t.s = spawn(&spec, Some(&t.bridge)).unwrap();
        t.prompt("recall");
        assert_eq!(messages(&t.turn().await.0), ["blue"]);

        spec.resume = Some("no-such-session".into());
        t.s = spawn(&spec, Some(&t.bridge)).unwrap();
        t.prompt("recall");
        let end = loop {
            if let Event::TurnDone { outcome, .. } = t.event().await { break outcome; }
        };
        assert!(matches!(end, Outcome::Failed { .. }), "{end:?}");
    }
}

fn no_login() -> Dir {
    let dir = Dir::new();
    std::fs::write(dir.0.join("no-login.state"), "").unwrap();
    dir
}

fn block_on(f: impl Future<Output = ()>) {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&rt, f);
}

#[test]
fn steering_reaches_the_running_turn() {
    block_on(async {
        for k in [AgentKind::Claude, AgentKind::Codex] {
            let mut t = start(k);
            t.prompt("slow");
            t.until(|e| matches!(e, Event::Ready { .. })).await;
            tokio::time::sleep(Duration::from_millis(150)).await;
            t.send(Command::Steer("use tabs".into()));
            assert_eq!(messages(&t.turn().await.0), ["steered: use tabs"]);
            t.prompt("echo a");
            assert_eq!(messages(&t.turn().await.0), ["a"]);
        }
    });
}

#[test]
fn a_reason_reaches_claude() {
    block_on(async {
        let mut t = start(AgentKind::Claude);
        t.prompt("ask x");
        let a = t.approval().await;
        t.send(Command::Answer { id: a.id, decision: Decision::Deny("use pnpm".into()) });
        assert_eq!(messages(&t.turn().await.0), ["denied: use pnpm"]);
    });
}

#[test]
fn a_wrong_token_is_refused_and_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    block_on(async {
        let dir = Dir::new();
        let run = dir.0.join("run");
        let bridge = Bridge::open(run.clone()).unwrap();
        let mut reg = bridge.register();
        let config = reg.mcp_config(&sippy(), Role::Plain).unwrap().to_owned();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            (mode(&run), mode(&run.join("bridge.sock")), mode(&config)),
            (0o700, 0o600, 0o600)
        );
        let socket = run.join("bridge.sock");
        assert!(
            sippy_agents::bridge::ask(&socket, "wrong", "approve", serde_json::json!({}))
                .await
                .is_err()
        );
        assert!(reg.rx.try_recv().is_err());
        let token = reg.token.clone();
        drop(reg);
        assert!(!config.exists());
        assert!(
            sippy_agents::bridge::ask(&socket, &token, "approve", serde_json::json!({}))
                .await
                .is_err()
        );
        drop(bridge);
        assert!(!run.exists());
    });
}

#[test]
fn the_command_line_program() {
    use std::{io::Write, process::Stdio};
    let dir = Dir::new();
    let agent = fake();
    let run = |args: &[&str], input: &str| {
        let mut c = Process::new(sippy())
            .args(args)
            .envs(["SIPPY_CLAUDE", "SIPPY_CODEX", "SIPPY_AGY"].map(|v| (v, &agent)))
            .current_dir(&dir.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let o = c.wait_with_output().unwrap();
        (
            o.status.code().unwrap(),
            String::from_utf8(o.stdout).unwrap(),
            String::from_utf8(o.stderr).unwrap(),
        )
    };
    for k in AgentKind::ALL {
        let (code, out, err) = run(&["run", "-a", k.name(), "echo", "hello there"], "");
        assert_eq!((code, out.as_str()), (0, "hello there\n"), "{err}");
        // Nobody can answer: refused, not stuck.
        let (code, out, err) = run(&["run", "-a", k.name(), "ask rm x"], "");
        assert!(code == 0 && out.starts_with("denied"), "{out} {err}");
        assert_eq!(err.matches("tokens in").count(), 1, "one prompt must be one turn: {err}");
        assert!(run(&["run", "-a", k.name(), "limit"], "").0 == 1);
        assert!(run(&["run", "-a", k.name(), "die"], "").0 == 1);
    }
    let (code, _, err) = run(&["run", "-r", "no-such-session", "hi"], "");
    assert!(code == 1 && err.contains("No conversation found"), "{err}");
    std::fs::write(dir.0.join("no-login.state"), "").unwrap();
    // No prompt and no input: must end by itself.
    let (code, _, err) = run(&["run", "-a", "codex"], "");
    assert!(code == 1 && err.contains("codex login"), "{code} {err}");
    std::fs::remove_file(dir.0.join("no-login.state")).unwrap();
    let (code, out, _) = run(&["doctor"], "");
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("✓ codex") && out.contains("✓ agy"), "{out}");
    assert!(out.contains("✓ sandbox  works") && !out.contains("person@example.org"), "{out}");
    // Every problem comes with what to do about it.
    for f in ["no-login", "old"] {
        std::fs::write(dir.0.join(format!("{f}.state")), "").unwrap();
    }
    let (code, out, _) = run(&["doctor"], "");
    assert!(code == 1 && out.contains("→ claude auth login"), "{out}");
    assert!(out.contains("--settings") && out.contains("→ claude update"), "{out}");
    let bin = dir.0.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let bwrap = "#!/bin/sh\necho 'bwrap: setting up uid map: Permission denied' >&2; exit 1\n";
    std::fs::write(bin.join("bwrap"), bwrap).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(bin.join("bwrap"), mode).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let mut c = Process::new(sippy());
    c.arg("doctor").env("PATH", path).env("SIPPY_CLAUDE", &agent).current_dir(&dir.0);
    let o = c.output().unwrap();
    let out = String::from_utf8(o.stdout).unwrap();
    assert!(!o.status.success() && out.contains("uid map: Permission denied"), "{out}");
    assert!(out.contains("sandbox-troubleshooting"), "{out}");
    assert_eq!(run(&["nonsense"], "").0, 1);
    assert_eq!(run(&["--version"], "").0, 0);
}

#[test]
fn codex_without_a_login_says_so() {
    block_on(async {
        let mut t = start_in(no_login(), AgentKind::Codex);
        t.prompt("echo a");
        let (all, outcome) = t.turn().await;
        assert!(matches!(outcome, Outcome::Failed { kind: FailKind::Login, .. }));
        assert!(all.iter().any(|e| matches!(e, Event::Warning(w) if w.contains("codex login"))));
        // Ends by itself, and a prompt that comes meanwhile still gets an answer.
        let _ = t.s.commands.send(Command::Send("echo b".into()));
        assert!(t.rest().await.len() <= 2);
    });
}
