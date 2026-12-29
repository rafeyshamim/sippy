//! What happens around a task and its conversation when things go slowly or wrong.

use super::*;

impl World {
    /// Starts the daemon again, with a script that runs before each of its git commands.
    pub fn before_git(&mut self, script: &str) {
        self.kill();
        let bin = self.dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        // Another program writes the file, as in `autostart_asks_and_writes_only_two_files`.
        let mut c = Command::new("install");
        c.args(["-m755", "/dev/stdin"]).arg(bin.join("git")).stdin(Stdio::piped());
        let mut c = c.spawn().unwrap();
        // Without its first folder, PATH leads to the real one.
        let text = format!("#!/bin/sh\nPATH=${{PATH#*:}}\n{script}\nexec git \"$@\"\n");
        c.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
        assert!(c.wait().unwrap().success());
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        self.daemon = Some(self.command().env("PATH", path).arg("daemon").spawn().unwrap());
    }
}

#[test]
fn a_slow_git_status_holds_up_nobody() {
    let mut w = World::new("checks = ['true']");
    w.put("new.txt", "x");
    w.before_git("case \" $* \" in *' status '*) sleep 3;; esac");
    let begin = Instant::now();
    let mut c = w.trusted();
    assert_eq!(c.hello.branch, "main");
    c.say("echo hi");
    assert_eq!(c.answer(), "hi");
    c.idle();
    let mut d = w.client();
    d.say("echo again");
    assert_eq!(d.answer(), "again");
    d.idle();
    // The orchestrator hears how many files are not committed; the task does not wait for that.
    let args = json!({"title": "Change a file", "prompt": "write b.txt x"});
    d.say(&format!("call task_create {args}"));
    d.task(1, TaskState::Ready);
    assert!(begin.elapsed() < Duration::from_millis(2800), "{:?}", begin.elapsed());
    assert!(d.answer().contains("1 uncommitted"));
    // The facts follow when they are known.
    c.until(|r| matches!(r, Reply::Info(i) if i.dirty == Some(1) && i.head.ends_with(" first")));
}

#[test]
fn a_signed_commit_is_shown_like_any_other() {
    let w = World::new("");
    let raw = w.git(&["cat-file", "commit", "HEAD"]);
    let (head, text) = raw.split_once("\n\n").unwrap();
    let sign = "gpgsig -----BEGIN PGP SIGNATURE-----\n \n x\n -----END PGP SIGNATURE-----";
    fs::write(w.dir.join("commit"), format!("{head}\n{sign}\n\n{text}\n")).unwrap();
    let file = w.dir.join("commit").display().to_string();
    let id = w.git(&["hash-object", "-t", "commit", "-w", &file]);
    w.git(&["reset", "-q", &id]);
    w.git(&["config", "log.showSignature", "true"]);
    w.git(&["config", "gpg.program", "ls"]);
    let mut c = w.client();
    let Reply::Info(i) = c.until(|r| matches!(r, Reply::Info(_))) else { unreachable!() };
    assert_eq!(i.head, format!("{} first", &id[..7]));
}

fn wait_for(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + LIMIT;
    while !f() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn tree(w: &World) -> String {
    w.git(&["ls-tree", "--name-only", "HEAD"])
}

#[test]
fn a_merge_brings_only_the_change_of_the_task() {
    let w = World::new("checks = ['touch dropped']");
    w.put("secret.txt", "x");
    w.commit("oops");
    let mut c = w.trusted();
    c.create("write b.txt x");
    c.task(1, TaskState::Ready);
    // The user takes the last commit back while the task is ready.
    fs::remove_file(w.repo().join("secret.txt")).unwrap();
    w.put("c.txt", "x");
    w.git(&["add", "-A"]);
    w.git(&["commit", "-q", "--amend", "-m", "better"]);
    c.send(Request::Merge { task: 1, into: "main".into() });
    c.task(1, TaskState::Merged);
    assert_eq!(tree(&w), "a.txt\nb.txt\nc.txt\nsippy.toml");
    assert_eq!(w.git(&["log", "--format=%s"]), "Change a file\nbetter\nfirst");
}

#[test]
fn a_yes_counts_only_for_the_branch_it_was_given_for() {
    let w = World::new("");
    let mut c = w.trusted();
    c.create("write b.txt x");
    c.task(1, TaskState::Ready);
    w.git(&["checkout", "-q", "-b", "other"]);
    c.send(Request::Merge { task: 1, into: "main".into() });
    let e = c.error();
    assert!(e.contains("on other now, not on main"), "{e}");
    assert_eq!(w.git(&["log", "--format=%s", "other"]), "first");
    c.until(|r| matches!(r, Reply::Info(i) if i.branch == "other"));
    // Also when sippy knows about the new branch by now: the user was asked about main.
    c.send(Request::Merge { task: 1, into: "main".into() });
    assert!(c.error().contains("on other now, not on main"));
    // The orchestrator's question names the branch of now, and holds only for that.
    c.say("call task_merge {\"task\":1}");
    let a = c.approval();
    assert!(a.detail.contains("into other?"), "{a:?}");
    w.git(&["checkout", "-q", "main"]);
    // Another window makes sippy look at the branch.
    drop(w.client());
    c.decide(&a, true, false, "");
    let text = c.answer();
    assert!(text.contains("on main now, not on other"), "{text}");
    c.send(Request::Merge { task: 1, into: "main".into() });
    c.task(1, TaskState::Merged);
    assert_eq!(w.git(&["log", "--format=%s", "main"]), "Change a file\nfirst");
}

/// The daemon is killed at the git command that contains `at`, which then never runs.
fn killed_at(w: &mut World, at: &str, act: impl FnOnce(&mut World)) {
    let mark = w.dir.join("reached");
    w.before_git(&format!(
        "case \" $* \" in *' {at} '*) echo x > '{}'; sleep 1; exit 1;; esac",
        mark.display()
    ));
    act(w);
    wait_for(at, || mark.exists());
    w.kill();
    w.start();
}

/// Nothing of a finished task stays in the repository.
fn nothing_left(w: &World) {
    wait_for("a branch or a worktree is left", || {
        // In this order: git fails when a worktree goes while it lists the branches.
        !w.worktree(1).exists()
            && !w.repo().join(".git/worktrees/t1").exists()
            && w.git(&["for-each-ref", "refs/heads/sippy"]).is_empty()
    });
}

#[test]
fn a_kill_while_the_branch_is_brought_in_does_not_block_the_merge() {
    let mut w = World::new("");
    let mut c = w.trusted();
    c.create("write b.txt x");
    c.task(1, TaskState::Ready);
    w.put("c.txt", "x");
    w.commit("second");
    killed_at(&mut w, "write-tree", |w| {
        w.trusted().send(Request::Merge { task: 1, into: "main".into() })
    });
    let mut c = w.client();
    assert_eq!(c.hello.tasks[0].state, TaskState::Ready);
    c.send(Request::Merge { task: 1, into: "main".into() });
    c.task(1, TaskState::Merged);
    assert_eq!(tree(&w), "a.txt\nb.txt\nc.txt\nsippy.toml");
}

#[test]
fn a_kill_while_the_worktree_is_made_costs_nothing() {
    for discard in [true, false] {
        let mut w = World::new("");
        w.trusted();
        // The worktree is there by then, but the daemon does not know its git folder yet.
        killed_at(&mut w, "--absolute-git-dir", |w| {
            let args = json!({"title": "Change a file", "prompt": "write b.txt x"});
            w.trusted().say(&format!("call task_create {args}"));
        });
        assert!(w.worktree(1).exists());
        let mut c = w.client();
        if discard {
            c.send(Request::Discard { task: 1 });
            c.task(1, TaskState::Discarded);
        } else {
            c.send(Request::TaskResume { task: 1 });
            c.task(1, TaskState::Ready);
            c.send(Request::Merge { task: 1, into: "main".into() });
            c.task(1, TaskState::Merged);
            assert_eq!(w.read("b.txt"), "x\n");
        }
        nothing_left(&w);
    }
}

#[test]
fn a_kill_while_cleaning_up_leaves_no_branch() {
    let mut w = World::new("");
    let mut c = w.trusted();
    c.create("write b.txt x");
    c.task(1, TaskState::Ready);
    killed_at(&mut w, "-D", |w| w.trusted().send(Request::Merge { task: 1, into: "main".into() }));
    let c = w.client();
    assert_eq!(c.hello.tasks[0].state, TaskState::Merged);
    nothing_left(&w);
}

#[test]
fn a_branch_that_is_not_ours_stays() {
    let w = World::new("");
    // It has work that is in no other branch.
    w.git(&["checkout", "-q", "-b", "sippy/t1-change-a-file"]);
    w.put("mine.txt", "x");
    w.commit("mine");
    w.git(&["checkout", "-q", "main"]);
    let mut c = w.trusted();
    let args = json!({"title": "Change a file", "prompt": "write b.txt x"});
    c.say(&format!("call task_create {args}"));
    let t = c.task(1, TaskState::Failed);
    assert!(t.note.contains("already exists"), "{t:?}");
    c.send(Request::Discard { task: 1 });
    c.until(|r| matches!(r, Reply::Item(i) if i.text.contains("T1 discarded")));
    assert_eq!(w.git(&["log", "-1", "--format=%s", "sippy/t1-change-a-file"]), "mine");
}

#[test]
fn a_worker_that_never_started_still_gets_its_task() {
    let mut w = World::new("");
    w.kill();
    let broken = w.dir.join("broken");
    fs::write(&broken, "").unwrap();
    let agent = w.dir.join("agent");
    let mut c = Command::new("install");
    c.args(["-m755", "/dev/stdin"]).arg(&agent).stdin(Stdio::piped());
    let mut c = c.spawn().unwrap();
    // Only workers cannot start; they run in a worktree.
    let text = format!(
        "#!/bin/sh\nif [ -e '{}' ] && [ -f .git ]; then echo 'no memory' >&2; exit 1; fi\nexec '{}' \"$@\"\n",
        broken.display(),
        sippy().parent().unwrap().join("examples/fake_agent").display()
    );
    c.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    assert!(c.wait().unwrap().success());
    w.daemon = Some(w.command().env("SIPPY_CLAUDE", &agent).arg("daemon").spawn().unwrap());
    let mut c = w.trusted();
    let args = json!({"title": "Change a file", "prompt": "write b.txt x"});
    c.say(&format!("call task_create {args}"));
    c.task(1, TaskState::Paused);
    fs::remove_file(&broken).unwrap();
    c.send(Request::TaskResume { task: 1 });
    assert_eq!(c.task(1, TaskState::Ready).added, 1);
}

#[test]
fn nothing_said_while_the_old_process_ends_is_lost() {
    let w = World::new("");
    let mut c = w.trusted();
    c.say("linger");
    c.idle();
    c.send(Request::Hold { task: None });
    c.say("echo one");
    c.say("echo two");
    let text = c.answer();
    assert!(text.contains("one") && text.contains("two"), "{text}");
}

#[test]
fn a_limit_or_no_internet_in_the_middle_only_pauses() {
    let w = World::new("checks = ['test -f b.txt']");
    let mut c = w.trusted();
    for (task, word, note) in [(1, "limit", "limit"), (2, "offline", "can be reached")] {
        c.create(&format!("script write b.txt {word} ; {word}"));
        let t = c.task(task, TaskState::Paused);
        assert!(t.note.contains(note) && t.note.contains("r continues"), "{t:?}");
        assert_eq!(fs::read_to_string(w.worktree(task).join("b.txt")).unwrap().trim(), word);
        c.send(Request::TaskResume { task });
        assert_eq!(c.task(task, TaskState::Ready).checks, Some(true));
    }
}

#[test]
fn a_sleeping_laptop_costs_nothing() {
    let w = World::new("checks = ['sleep 0.3; test -f b.txt']");
    let mut c = w.trusted();
    c.create("script sh sleep 0.3 ; write b.txt x");
    c.task(1, TaskState::Running);
    let all = |signal: &str| {
        for p in w.processes() {
            // One may just have ended.
            let _ =
                Command::new("kill").args([signal, &p.to_string()]).stderr(Stdio::null()).status();
        }
    };
    for state in [TaskState::Checking, TaskState::Ready] {
        all("-STOP");
        std::thread::sleep(Duration::from_millis(600));
        all("-CONT");
        c.task(1, state);
    }
}

#[test]
fn a_full_disk_loses_nothing_and_is_told() {
    let mut w = World::new("");
    w.kill();
    let data = w.dir.join("data");
    fs::create_dir_all(&data).unwrap();
    let small = |w: &World, least: &str| {
        let config = format!("min_free_gb = 0\nmin_disk_gb = {least}\n");
        fs::write(w.dir.join("config/sippy/config.toml"), config).unwrap();
        let daemon = w.command();
        // Stays one process, unlike with bwrap, so that it can be killed.
        let mut c = Command::new("unshare");
        c.args([
            "-r",
            "-m",
            "sh",
            "-c",
            "mount -t tmpfs -o size=3m x \"$0\" && exec \"$1\" daemon",
        ]);
        c.arg(&data).arg(daemon.get_program());
        for (k, v) in daemon.get_envs() {
            c.env(k, v.unwrap());
        }
        c.current_dir(w.repo()).stdin(Stdio::null()).spawn().unwrap()
    };
    // With the usual limits it does not even start.
    w.daemon = Some(small(&w, "1"));
    let mut c = w.trusted();
    c.create("write b.txt x");
    // The note may have come before the answer.
    wait_for("no word about the disk", || {
        w.client().hello.tasks[0].note.contains("free on the disk")
    });
    drop(c);
    w.kill();
    // Full in the middle of the work.
    w.daemon = Some(small(&w, "0"));
    let mut c = w.trusted();
    c.create("sh head -c 9000000 /dev/zero > big; echo $?; sleep 0.2");
    assert!(c.error().contains("Is the disk full?"));
    let t = c.until(
        |r| matches!(r, Reply::Task(t) if !t.state.active() && t.state != TaskState::Queued),
    );
    // It answers, and with room again it goes on.
    c.send(Request::Discard { task: 1 });
    c.until(|r| matches!(r, Reply::Task(t) if t.state == TaskState::Discarded));
    c.create("write b.txt x");
    c.task(2, TaskState::Ready);
    c.send(Request::Merge { task: 2, into: "main".into() });
    c.task(2, TaskState::Merged);
    assert_eq!(w.read("b.txt"), "x\n", "{t:?}");
    w.healthy();
}

#[test]
fn another_version_is_told_what_to_do() {
    let mut w = World::new("");
    let mut c = w.trusted();
    c.create("slow");
    c.task(1, TaskState::Running);
    let mut s = w.connect();
    let hello = Request::Hello { version: "99.0.0".into(), cwd: w.repo() };
    writeln!(s, "{}", serde_json::to_string(&hello).unwrap()).unwrap();
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line).unwrap();
    assert!(line.contains("sippy stop"), "{line}");
    // The work goes on, and the stop it asks for keeps it.
    assert_eq!(w.client().hello.tasks[0].state, TaskState::Running);
    c.send(Request::Shutdown);
    assert!(w.daemon.take().unwrap().wait().unwrap().success());
    w.start();
    assert_eq!(w.client().hello.tasks[0].state, TaskState::Paused);
}
