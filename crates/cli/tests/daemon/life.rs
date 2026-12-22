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
