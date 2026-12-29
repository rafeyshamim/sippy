use crate::{
    app::{App, Asking},
    view,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use sippy_core::proto::*;

fn hello() -> Welcome {
    Welcome {
        version: "1".into(),
        project: "riff".into(),
        root: "/p/riff".into(),
        branch: "main".into(),
        trusted: true,
        checks: vec!["cargo test".into()],
        allow: vec![],
        check_network: false,
        setup: vec!["cargo fetch".into()],
        problem: None,
        items: vec![],
        tasks: vec![],
        approvals: vec![],
        quotas: vec![],
        busy: false,
        partial: String::new(),
        info: Info {
            branch: "main".into(),
            head: "e31a41c Bump something".into(),
            dirty: Some(3),
            model: "claude-sonnet".into(),
            max_workers: 1,
            input_tokens: 45_120,
            output_tokens: 1_210,
            cached_tokens: 40_000,
            took: Some(8),
            free_gb: Some(10.42),
            accent: "#fa2d48".into(),
            ..Info::default()
        },
    }
}

fn app() -> App {
    let mut a = App::default();
    a.apply(Reply::Welcome(Box::new(hello())));
    a
}

fn task(id: u32, state: TaskState) -> Task {
    Task {
        id,
        title: format!("Title {id}"),
        state,
        note: "note".into(),
        branch: "b".into(),
        added: 34,
        removed: 8,
        checks: Some(true),
        since: 0,
    }
}

fn approval(id: &str, detail: &str) -> Reply {
    Reply::Approval(Approval {
        id: id.into(),
        who: "T1".into(),
        tool: "Bash".into(),
        detail: detail.into(),
        can_always: true,
    })
}

fn screen(a: &mut App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| view::draw(f, a)).unwrap();
    t.backend().to_string()
}

fn press(a: &mut App, k: KeyCode, m: KeyModifiers) {
    a.event(Event::Key(KeyEvent::new(k, m)));
}

fn keys(a: &mut App, text: &str) {
    for c in text.chars() {
        let k = if c == '\n' { KeyCode::Enter } else { KeyCode::Char(c) };
        press(a, k, KeyModifiers::NONE);
    }
}

#[test]
fn shows_the_conversation() {
    let mut a = app();
    for (kind, text) in [
        (ItemKind::User, "fix it"),
        (ItemKind::Tool, "Read src/a.rs"),
        (ItemKind::Assistant, "Now **T1** does it."),
    ] {
        a.apply(Reply::Item(Item { kind, text: text.into() }));
    }
    a.apply(Reply::Task(task(1, TaskState::Ready)));
    a.apply(Reply::Delta { text: "half an ans".into() });
    let s = screen(&mut a, 70, 20);
    for part in [
        "sippy · riff · main",
        "❯ fix it",
        "● Read src/a.rs",
        "Now T1 does it.",
        "half an ans",
        "✓ T1 Title 1  ready +34 −8",
    ] {
        assert!(s.contains(part), "{part}\n{s}");
    }
}

#[test]
fn typing_never_answers_a_question_by_accident() {
    let mut a = app();
    keys(&mut a, "draft");
    a.apply(approval("q1", "rm -rf x"));
    assert!(screen(&mut a, 60, 20).contains("rm -rf x"));
    keys(&mut a, "yaar\n");
    keys(&mut a, "\n");
    a.event(Event::Paste("y\n".into()));
    keys(&mut a, "\n");
    assert!(a.out.is_empty() && a.approvals.len() == 1);
    keys(&mut a, "n use trash\n");
    let want = Request::Answer {
        id: "q1".into(),
        allow: false,
        always: false,
        reason: "use trash".into(),
    };
    assert_eq!(a.out, [want]);
    assert_eq!(a.input.text, "draft");
    // An answer typed for a question that went away must not hit the next one.
    a.out.clear();
    a.apply(approval("q2", "ls"));
    a.apply(approval("q3", "rm y"));
    keys(&mut a, "y");
    a.apply(Reply::ApprovalGone { id: "q2".into() });
    keys(&mut a, "\n");
    assert!(a.out.is_empty() && a.asking() == Some(Asking::Approval("q3".into())));
}

#[test]
fn a_wide_screen_shows_the_facts() {
    let mut a = app();
    a.apply(Reply::Quota(Quota {
        agent: "claude".into(),
        window: "session".into(),
        percent: Some(41.0),
        resets_at: None,
        blocked: false,
    }));
    a.apply(Reply::Task(task(1, TaskState::Merged)));
    a.apply(Reply::Item(Item { kind: ItemKind::Tool, text: "Read /p/riff/src/a.rs".into() }));
    let s = screen(&mut a, 140, 50);
    for part in [
        "● Read src/a.rs",
        "e31a41c Bump",
        "3 not committed",
        "claude-sonnet",
        "took 8s",
        "45.1k in, 1.2k out",
        "88% of what went in",
        "10.4 GB free",
        "41%",
        "✓ T1 Title 1",
        "ready when you are",
        "Ask something",
    ] {
        assert!(s.contains(part), "{part}\n{s}");
    }
    // An older daemon sends none of this, a newer one an odd color.
    a.apply(Reply::Info(Info { accent: "nonsense".into(), ..Info::default() }));
    screen(&mut a, 140, 50);
    let old = serde_json::to_value(hello()).unwrap();
    let mut old = old.as_object().unwrap().clone();
    old.remove("info");
    let old: Welcome = serde_json::from_value(old.into()).unwrap();
    a.apply(Reply::Welcome(Box::new(old)));
    assert!(screen(&mut a, 140, 50).contains("riff · main"));
}

#[test]
fn a_long_command_says_that_it_is_cut() {
    let mut a = app();
    a.apply(approval("q", &format!("{}rm -rf /", "echo\n".repeat(100))));
    let s = screen(&mut a, 60, 20);
    assert!(s.contains("MORE LINES NOT SHOWN") && s.contains("y = yes"), "{s}");
}

/// On any screen: what is missing, that it can be answered, and what is being typed.
#[test]
fn a_question_never_hides_its_end() {
    for (w, h) in [(140, 50), (120, 30), (110, 24), (80, 24), (60, 16), (40, 12), (20, 8)] {
        for tasks in 0..6 {
            let mut a = app();
            for id in 0..tasks {
                a.apply(Reply::Task(task(id, TaskState::Running)));
            }
            a.apply(approval("q", &format!("{}rm -rf /", "echo\n".repeat(100))));
            keys(&mut a, "n why");
            let s = screen(&mut a, w, h);
            assert!(s.contains("MORE") && s.contains("❯ n why"), "{w}x{h} {tasks}\n{s}");
            let choices = ["y = yes", "a = always", "n REASON", "Tab = later"];
            let all = choices.iter().all(|c| s.contains(c));
            assert!(all || w < 40, "{w}x{h} {tasks}\n{s}");
        }
    }
    let mut a = app();
    a.apply(approval("q", "ls"));
    keys(&mut a, &format!("n {}終", "日本".repeat(60)));
    assert!(screen(&mut a, 60, 20).contains('終'));
}

#[test]
fn the_plan_and_the_keys_are_on_every_screen() {
    for (w, h) in [(140, 50), (120, 30), (110, 25), (110, 24), (80, 24), (60, 16)] {
        let mut a = app();
        for (window, percent) in [("five_hour", 83.0), ("seven_day", 41.0), ("other", 12.0)] {
            a.apply(Reply::Quota(Quota {
                agent: "claude".into(),
                window: window.into(),
                percent: Some(percent),
                resets_at: Some(u64::MAX),
                blocked: false,
            }));
        }
        a.apply(Reply::Task(task(1, TaskState::Ready)));
        a.list = Some(0);
        let s = screen(&mut a, w, h);
        assert!(s.contains("83%"), "{w}x{h}\n{s}");
        assert!(s.contains("Enter log · d diff · m merge"), "{w}x{h}\n{s}");
        assert_eq!(s.contains("╭ Project"), w >= 110, "{w}x{h}\n{s}");
        a.list = None;
        keys(&mut a, "typed");
        assert!(screen(&mut a, 20, 6).contains("❯ typed"));
    }
}

#[test]
fn trust_shows_what_would_run() {
    let mut a = App::default();
    let mut h = hello();
    (h.trusted, h.allow) = (false, vec!["make *".into()]);
    a.apply(Reply::Welcome(Box::new(h)));
    let s = screen(&mut a, 80, 24);
    for part in ["/p/riff", "cargo test", "make *", "WITHOUT asking"] {
        assert!(s.contains(part), "{part}\n{s}");
    }
    keys(&mut a, "y\n");
    assert_eq!(a.out, [Request::Trust { yes: true }]);
}

#[test]
fn tasks_and_commands() {
    let mut a = app();
    a.apply(Reply::Task(task(1, TaskState::Merged)));
    a.apply(Reply::Task(task(2, TaskState::Ready)));
    press(&mut a, KeyCode::Char('t'), KeyModifiers::CONTROL);
    keys(&mut a, "d");
    keys(&mut a, "m");
    let s = screen(&mut a, 90, 20);
    assert!(s.contains("Merge T2 into main? Title 2 · +34 −8 · checks passed"), "{s}");
    keys(&mut a, "y\n");
    keys(&mut a, "x");
    keys(&mut a, "n\n");
    assert_eq!(a.out, [Request::Diff { task: 2 }, Request::Merge { task: 2, into: "main".into() }]);
    a.out.clear();
    keys(&mut a, "ihello\n/t 2 more work\n/log T1\n/open\n/new\n/etc/hosts is odd\n/nope\n");
    assert_eq!(
        a.out,
        [
            Request::TaskSay { task: 2, text: "hello".into() },
            Request::TaskSay { task: 2, text: "more work".into() },
            Request::Log { task: 1 },
            Request::Hold { task: None },
            Request::NewChat,
            Request::Say { text: "/etc/hosts is odd".into() },
        ]
    );
    assert!(a.notice.is_some() && a.input.text == "/nope");
}

/// Any keys, any messages, any size: no panic, and nothing allowed that was not typed.
#[test]
fn random_use_never_breaks_it() {
    let mut seed = 11u32;
    let mut a = app();
    let mut n = 0;
    for step in 0..12_000u32 {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        let r = seed >> 16;
        let k = [
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Tab,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Left,
            KeyCode::Backspace,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::End,
            KeyCode::Char('m'),
            KeyCode::Char('/'),
            KeyCode::Char('日'),
            KeyCode::Char('d'),
            KeyCode::Char('q'),
            KeyCode::Char('t'),
        ];
        match r % 24 {
            0 => a.apply(Reply::Item(Item {
                kind: ItemKind::Tool,
                text: "x y\nz".repeat(r as usize % 40),
            })),
            1 => a.apply(Reply::Delta { text: "**ab `c".into() }),
            2 => a.apply(Reply::Task(task(r % 7, TaskState::ALL[r as usize / 32 % 10]))),
            3 => {
                n += 1;
                a.apply(approval(&format!("q{n}"), &"long ".repeat(r as usize % 300)));
            }
            4 => a.apply(Reply::ApprovalGone { id: format!("q{}", n - r % 2) }),
            5 => a.apply(Reply::Busy { on: r.is_multiple_of(2) }),
            6 => {
                a.apply(Reply::Page { title: "t".into(), body: "+a\n-b\n".repeat(30), diff: true })
            }
            7 if r.is_multiple_of(5) => a.apply(Reply::Cleared),
            8 => a.apply(Reply::Info(Info {
                branch: "日本/".repeat(r as usize % 30),
                head: "é x".repeat(r as usize % 30),
                input_tokens: u64::from(r) * 77_777,
                output_tokens: u64::from(r),
                cached_tokens: u64::from(seed),
                since: r.is_multiple_of(2).then_some(5),
                ..Info::default()
            })),
            9 => a.apply(Reply::Quota(Quota {
                agent: "claude".into(),
                window: "週".repeat(r as usize % 40),
                percent: Some(f64::from(r % 300) - 50.0),
                resets_at: Some(u64::MAX),
                blocked: false,
            })),
            _ => {
                let ctrl =
                    if r.is_multiple_of(5) { KeyModifiers::CONTROL } else { KeyModifiers::NONE };
                press(&mut a, k[r as usize / 24 % k.len()], ctrl);
            }
        }
        for o in a.out.drain(..) {
            assert!(
                !matches!(
                    o,
                    Request::Answer { .. } | Request::Merge { .. } | Request::Discard { .. }
                ),
                "{step}: {o:?}"
            );
        }
        if step.is_multiple_of(4) {
            screen(&mut a, (r % 180) as u16 + 1, (seed >> 20) as u16 % 60 + 1);
        }
    }
    assert!(n > 100);
}

#[test]
fn a_merge_names_the_branch_of_now() {
    let mut a = app();
    a.apply(Reply::Task(task(1, TaskState::Ready)));
    let on = |branch: &str| Reply::Info(Info { branch: branch.into(), ..Info::default() });
    a.apply(on("other"));
    keys(&mut a, "/merge 1\n");
    assert!(screen(&mut a, 80, 24).contains("Merge T1 into other?"));
    a.apply(on("other"));
    assert!(a.confirm.is_some());
    // A yes must not count for a branch that the question did not name.
    a.apply(on("third"));
    assert!(a.confirm.is_none() && screen(&mut a, 80, 24).contains("on third now"));
}
