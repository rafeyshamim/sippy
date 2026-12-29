//! What brings a project's packages, and what it may reach.

use super::*;

const LIST: &str = r#"{"dependencies":{"left-pad":"1"}}"#;

/// Imitates a package manager: copies the list, and its test wants the copy to be up to date.
const COPY: &str = "setup = ['mkdir -p node_modules && cp package.json node_modules/']\n\
                    checks = ['cmp package.json node_modules/package.json']";

fn node() -> World {
    let w = World::new(COPY);
    w.put("package.json", "{}\n");
    w.commit("a list of packages");
    w
}

#[test]
fn packages_come_before_the_work_and_stay_out_of_the_change() {
    let w = World::new(
        "setup = ['mkdir -p node_modules/x && echo 1 > node_modules/x/i', \
         'echo changed >> a.txt; echo x > made.lock']\n\
         checks = ['test -f node_modules/x/i && test -f made.lock']",
    );
    let mut c = w.client();
    assert_eq!(c.hello.setup.len(), 2, "shown before the user agrees");
    c = w.trusted();
    c.create("script sh ls node_modules a.txt ; write b.txt x ; call check");
    let t = c.task(1, TaskState::Ready);
    assert_eq!((t.checks, t.added, t.removed), (Some(true), 1, 0), "{t:?}");
    let log = c.log(1);
    assert!(log.contains("a.txt\n\nnode_modules:\nx"), "{log}");
    c.send(Request::Merge { task: 1, into: "main".into() });
    c.task(1, TaskState::Merged);
    assert_eq!(w.git(&["show", "--name-only", "--format=", "HEAD"]), "b.txt");
    assert_eq!(w.read("a.txt"), "one\n");
    assert!(w.git(&["status", "--porcelain"]).is_empty());
}

#[test]
fn a_setup_has_network_but_sees_no_home_folder() {
    let net = fs::read_link("/proc/self/ns/net").unwrap();
    let net = net.display();
    let w = World::new(&format!(
        "setup = ['''test \"$(readlink /proc/self/ns/net)\" = \"{net}\" && test ! -e ~/notes.txt && \
         test ! -e ~/.ssh/config && test ! -e ~/.npmrc && test -e ~/.cargo/config.toml && \
         test ! -s ~/.cargo/credentials.toml && test -z \"$SOME_API_TOKEN\"''']\n\
         checks = ['''test \"$(readlink /proc/self/ns/net)\" != \"{net}\" && test -s ~/notes.txt && \
         test ! -e ~/.ssh/config && test ! -s ~/.git-credentials''']"
    ));
    for f in ["notes.txt", ".ssh/config", ".git-credentials"] {
        assert!(fs::metadata(w.home.join(f)).unwrap().len() > 0);
    }
    let mut c = w.trusted();
    c.create("write b.txt x");
    let t = c.task(1, TaskState::Ready);
    assert_eq!(t.checks, Some(true), "{t:?}");
}

#[test]
fn a_new_package_needs_a_yes() {
    let w = node();
    let mut c = w.trusted();
    c.create(&format!("script call setup ; write package.json {LIST} ; call setup ; call check"));
    let a = c.approval();
    assert!(a.tool == "Packages" && !a.can_always, "{a:?}");
    assert!(a.detail.contains("left-pad") && a.detail.contains("mkdir -p"), "{}", a.detail);
    c.decide(&a, true, false, "");
    let t = c.task(1, TaskState::Ready);
    assert_eq!(t.checks, Some(true), "{t:?}");
    let log = c.log(1);
    for part in ["Nothing to bring", "The packages are there.", "All checks passed."] {
        assert!(log.contains(part), "{part}: {log}");
    }
    c.send(Request::Merge { task: 1, into: "main".into() });
    c.task(1, TaskState::Merged);
    assert_eq!(w.git(&["show", "--name-only", "--format=", "HEAD"]), "package.json");
}

#[test]
fn a_forgotten_package_is_asked_about_at_the_end() {
    let w = node();
    let mut c = w.trusted();
    c.create(&format!("script onfix write package.json {{}} ; write package.json {LIST}"));
    let a = c.approval();
    c.decide(&a, false, false, "too many already");
    // The worker takes it back, so nothing is left to change or to ask.
    c.task(1, TaskState::Done);
    let log = c.log(1);
    assert!(log.contains("does not want these packages. too many already"), "{log}");

    c.create(&format!("write package.json {LIST}"));
    let a = c.approval();
    // Another client sees the question, too, and the task waits instead of failing.
    let other = w.client().hello;
    assert_eq!((other.approvals.len(), other.tasks[1].state), (1, TaskState::Checking));
    c.decide(&a, true, false, "");
    assert_eq!(c.task(2, TaskState::Ready).checks, Some(true));
}

#[test]
fn a_question_about_packages_ends_with_its_task() {
    let w = node();
    let mut c = w.trusted();
    c.create(&format!("write package.json {LIST}"));
    let a = c.approval();
    c.send(Request::TaskStop { task: 1 });
    c.task(1, TaskState::Paused);
    assert!(w.client().hello.approvals.is_empty());
    c.decide(&a, true, false, "");
    c.send(Request::TaskResume { task: 1 });
    let a = c.approval();
    c.decide(&a, true, false, "");
    c.task(1, TaskState::Ready);
}

#[test]
fn a_failed_setup_says_why_and_can_be_tried_again() {
    let w = World::new(
        "setup = ['test -e \"${CARGO_TARGET_DIR%/*}/go\" || { echo no such package; exit 1; }']",
    );
    let mut c = w.trusted();
    c.create("write b.txt x");
    let t = c.task(1, TaskState::Failed);
    assert!(t.note.contains("no such package") && t.note.contains("r tries again"), "{t:?}");
    let cache = fs::read_dir(w.dir.join("cache/sippy")).unwrap().next().unwrap().unwrap();
    fs::write(cache.path().join("go"), "").unwrap();
    c.send(Request::TaskResume { task: 1 });
    c.task(1, TaskState::Ready);
}

#[test]
fn a_setup_can_be_stopped_and_survives_a_kill() {
    let mut w =
        World::new("setup = ['sleep 0.4; mkdir -p node_modules && echo x > node_modules/x']");
    let mut c = w.trusted();
    c.create("sh cat node_modules/x");
    c.task(1, TaskState::Running);
    c.send(Request::TaskStop { task: 1 });
    c.task(1, TaskState::Paused);
    c.send(Request::TaskResume { task: 1 });
    c.task(1, TaskState::Running);
    w.kill();
    w.healthy();
    w.start();
    let mut c = w.trusted();
    // What is said while the packages come is not lost.
    c.send(Request::TaskResume { task: 1 });
    c.task(1, TaskState::Running);
    c.send(Request::TaskSay { task: 1, text: "and more".into() });
    c.task(1, TaskState::Done);
    let log = c.log(1);
    assert!(log.contains("and more") && log.lines().any(|l| l == "x"), "{log}");
}

#[test]
fn a_package_of_one_part_of_the_project_counts_too() {
    let w = World::new(
        "setup = ['mkdir -p node_modules && cat */package.json > node_modules/all']\n\
         checks = ['cat */package.json | cmp - node_modules/all']",
    );
    w.put("part/package.json", "{}\n");
    w.commit("a part");
    let mut c = w.trusted();
    // One list changes, one is new, and scripts are no packages.
    c.create(&format!(
        "script write part/package.json {LIST} ; write new/package.json {{\"a\":1}} ; call setup"
    ));
    let a = c.approval();
    for part in ["part/package.json", "left-pad", "new/package.json"] {
        assert!(a.detail.contains(part), "{part}: {}", a.detail);
    }
    c.decide(&a, true, false, "");
    let t = c.task(1, TaskState::Ready);
    assert_eq!((t.checks, t.added), (Some(true), 2), "{t:?}");
}
