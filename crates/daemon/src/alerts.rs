//! Messages to the user when nobody is looking: over Telegram, or by mail.
//!
//! [`Watch`] sees what the clients of a project are told, [`Rules`] decide, and `curl` sends.
//! A message names the project, the task and the kind of event, nothing else.

mod keys;
mod post;
mod rules;

use crate::project::Msg;
pub use keys::{Email, Keys, Secret, Settings, Telegram, good_address};
pub use post::{Failure, curl, mail, message, telegram};
use rules::{About, Message, Rules};
use sippy_core::{one_line, proto::*};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::Path,
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Notify, mpsc},
    time::{Instant, sleep_until},
};

const DEFAULT_WAIT: Duration = Duration::from_secs(120);
const DAY: Duration = Duration::from_secs(86400);
/// The shortest window of the plan, for a limit that does not say when it ends.
const LIMIT_SECS: u64 = 5 * 3600;

pub struct Alerts {
    keys: Keys,
    rules: RefCell<Rules>,
    /// Wakes the loop, because something else is next now.
    changed: Notify,
    projects: RefCell<HashMap<i64, mpsc::Sender<Msg>>>,
    /// Limits that were news once, and when they end.
    limits: RefCell<HashMap<String, u64>>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Alerts {
    pub fn new(data: &Path, minutes: f64) -> Rc<Self> {
        let wait = Duration::try_from_secs_f64(minutes * 60.0).unwrap_or(DEFAULT_WAIT).min(DAY);
        Rc::new(Self {
            keys: Keys::new(data),
            rules: RefCell::new(Rules::new(wait)),
            changed: Notify::new(),
            projects: RefCell::default(),
            limits: RefCell::default(),
        })
    }

    pub(crate) fn watch<'a>(
        self: &Rc<Self>,
        project: i64,
        root: &Path,
        tx: &mpsc::Sender<Msg>,
        tasks: impl Iterator<Item = &'a Task>,
    ) -> Watch {
        self.projects.borrow_mut().insert(project, tx.clone());
        let name = root.file_name().map_or("/".into(), |n| n.to_string_lossy());
        let tasks = tasks.map(|t| (t.id, (t.state, t.title.clone()))).collect();
        Watch { alerts: self.clone(), project, name: plain(&name, 40), tasks, since: None }
    }

    /// Whether something waits to be sent. The daemon must not end before that.
    pub fn waiting(&self) -> bool {
        !self.rules.borrow().is_empty()
    }

    fn change(&self, f: impl FnOnce(&mut Rules)) {
        let mut rules = self.rules.borrow_mut();
        let before = rules.next();
        f(&mut rules);
        if rules.next() != before {
            self.changed.notify_one();
        }
    }

    fn add(&self, about: About, project: i64, line: String) {
        if self.keys.ready() {
            self.change(|r| r.add(about, project, line, Instant::now()));
        }
    }

    /// Reported again and again while it lasts, but news only once.
    fn limit(&self, project: i64, window: &str, resets_at: Option<u64>) {
        let mut limits = self.limits.borrow_mut();
        limits.retain(|_, until| *until > now());
        if limits.contains_key(window) || window.is_empty() && !limits.is_empty() {
            return;
        }
        limits.insert(window.into(), resets_at.unwrap_or(now() + LIMIT_SECS));
        let which = match window {
            "five_hour" | "session" => "The 5-hour limit",
            w if w.contains("day") || w.contains("week") => "The weekly limit",
            _ => "The limit",
        };
        // Now it is known which one.
        self.change(|r| r.gone(&About::Limit(String::new())));
        self.add(
            About::Limit(window.into()),
            project,
            format!("{which} of your Claude plan is reached"),
        );
    }

    /// Sends what is due, one message after the other. Never ends.
    pub async fn run(&self) {
        loop {
            let next = self.rules.borrow().next();
            let due = async {
                match next {
                    Some(t) => sleep_until(t).await,
                    // An idle daemon must not wake the processor.
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = self.changed.notified() => {}
                () = due => self.send().await,
            }
        }
    }

    async fn send(&self) {
        if !self.keys.ready() {
            self.rules.borrow_mut().clear();
            return;
        }
        let Some(m) = self.rules.borrow_mut().take(Instant::now()) else { return };
        match self.deliver(&m).await {
            Ok(()) => self.rules.borrow_mut().sent(Instant::now()),
            Err((again, why)) => {
                if self.rules.borrow_mut().failed(again, Instant::now()) {
                    eprintln!("alerts: a message is given up: {why}");
                }
            }
        }
    }

    /// Mail only when Telegram is not set up or fails. The error says whether another try can
    /// help, and why it failed.
    async fn deliver(&self, m: &Message) -> Result<(), (bool, String)> {
        let s = self.keys.read().map_err(|e| (false, format!("{e:#}")))?;
        let mut text = m.lines.join("\n");
        if m.more > 0 {
            text += &format!("\nand {} more", m.more);
        }
        let mut failures = Vec::new();
        if let Some(t) = s.telegram.filter(|t| !t.refused) {
            let Err(e) = post::message(&t, &text).await else { return Ok(()) };
            if let Failure::Refused(why) = e {
                let mark = |s: &mut Settings| {
                    let same = s.telegram.as_mut().filter(|n| n.token == t.token);
                    same.into_iter().for_each(|n| n.refused = true);
                };
                self.refused(m.project, "telegram", why, mark).await;
            }
            failures.push(e);
        }
        if let Some(e) = s.email.filter(|e| !e.refused) {
            let others = m.lines.len() - 1 + m.more;
            let more = if others > 0 { format!(" (and {others} more)") } else { String::new() };
            let subject = format!("sippy: {}{more}", m.lines[0]);
            let Err(f) = post::mail(&e, &subject, &text).await else { return Ok(()) };
            if let Failure::Refused(why) = f {
                let mark = |s: &mut Settings| {
                    let same = s.email.as_mut().filter(|n| n.password == e.password);
                    same.into_iter().for_each(|n| n.refused = true);
                };
                self.refused(m.project, "email", why, mark).await;
            }
            failures.push(f);
        }
        let again = failures.iter().any(|f| matches!(f, Failure::Later(_)))
            && !failures.contains(&Failure::Unclear);
        let why: Vec<_> = failures.iter().map(ToString::to_string).collect();
        Err((again, why.join("; ")))
    }

    /// Only the user can help. They are told once: the mark keeps us from trying again.
    async fn refused(&self, project: i64, what: &str, why: &str, mark: impl FnOnce(&mut Settings)) {
        if let Err(e) = self.keys.update(mark) {
            eprintln!("alerts: {e:#}");
        }
        let tx = self.projects.borrow().get(&project).cloned();
        if let Some(tx) = tx {
            let text =
                format!("Alerts need a new set-up: {why}. Run in a terminal: sippy alerts {what}");
            let _ = tx.send(Msg::Notice(text)).await;
        }
    }
}

/// Names come from folders and from agents. They stay on one line, and no part of them becomes
/// a link: an invisible sign (word joiner) follows each sign that links and @names need.
fn plain(text: &str, max: usize) -> String {
    let mut out = String::new();
    for c in one_line(text, max).chars() {
        out.push(c);
        if matches!(c, '.' | ':' | '/' | '@' | '#') {
            out.push('\u{2060}');
        }
    }
    out
}

/// Sees everything that the clients of one project are told.
pub(crate) struct Watch {
    alerts: Rc<Alerts>,
    project: i64,
    name: String,
    /// The last known state and title.
    tasks: HashMap<u32, (TaskState, String)>,
    /// While sippy writes an answer: since its start or since the user last did something.
    since: Option<Instant>,
}

impl Watch {
    pub fn saw(&mut self, r: &Reply) {
        let project = self.project;
        match r {
            Reply::Task(t) => {
                let old = self.tasks.insert(t.id, (t.state, t.title.clone()));
                if old.is_some_and(|o| o.0 == t.state) {
                    return;
                }
                let what = match t.state {
                    TaskState::NeedsUser => "has a question for you",
                    TaskState::Failed => "failed",
                    TaskState::Ready => "is ready to merge",
                    TaskState::Done => "is done",
                    TaskState::Paused => "is paused and waits for you",
                    _ => return self.known(t.id),
                };
                let line = format!("{}: {} {what}", self.name, self.task(t.id));
                self.alerts.add(About::Task(project, t.id), project, line);
            }
            Reply::Approval(a) => {
                let task = a.who.strip_prefix('T').and_then(|n| n.parse().ok());
                let who = task.map_or_else(|| "sippy".into(), |t| self.task(t));
                let what =
                    if a.tool == "merge" { "asks about a merge" } else { "asks for a permission" };
                let line = format!("{}: {who} {what}", self.name);
                self.alerts.add(About::Question(project, a.id.clone()), project, line);
            }
            Reply::ApprovalGone { id } => {
                self.alerts.change(|r| r.gone(&About::Question(project, id.clone())));
            }
            Reply::Quota(q) if q.blocked || q.percent.is_some_and(|p| p >= 100.0) => {
                self.alerts.limit(project, &q.window, q.resets_at);
            }
            Reply::Busy { on: true } => drop(self.since.get_or_insert_with(Instant::now)),
            Reply::Busy { on: false } => {
                let long = self.alerts.rules.borrow().wait();
                if self.since.take().is_some_and(|t| t.elapsed() >= long) {
                    let line = format!("{}: sippy has finished its answer", self.name);
                    self.alerts.add(About::Answer(project), project, line);
                }
            }
            _ => {}
        }
    }

    fn task(&self, id: u32) -> String {
        let title = self.tasks.get(&id).map_or("", |t| &t.1);
        format!("T{id} “{}”", plain(title, 80))
    }

    /// A client asked for something, so somebody is there.
    pub fn seen(&mut self) {
        if self.since.is_some() {
            self.since = Some(Instant::now());
        }
        self.alerts.change(|r| r.seen(self.project));
    }

    /// The user knows it, or it is no longer so.
    pub fn known(&self, task: u32) {
        self.alerts.change(|r| r.gone(&About::Task(self.project, task)));
    }

    /// A turn failed because of the plan's limit, and nobody said which one.
    pub fn limit(&self) {
        self.alerts.limit(self.project, "", None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct World(PathBuf, Rc<Alerts>);

    impl World {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("sippy-{name}-{}", std::process::id()));
            let token = Secret::token(&format!("12345:{}", "x".repeat(35))).unwrap();
            let t = Telegram { token, bot: "b".into(), chat: 1, refused: false };
            Keys::new(&dir)
                .update(|s| *s = Settings { on: true, telegram: Some(t), email: None })
                .unwrap();
            let alerts = Alerts::new(&dir, 0.0);
            Self(dir, alerts)
        }

        fn watch(&self, id: i64, name: &str) -> Watch {
            self.1.watch(id, Path::new(name), &mpsc::channel(1).0, [].into_iter())
        }

        /// What would be sent now.
        fn lines(&self) -> Vec<String> {
            let mut r = self.1.rules.borrow_mut();
            let m = r.take(Instant::now());
            r.sent(Instant::now());
            m.map_or(Vec::new(), |m| m.lines).iter().map(|l| l.replace('\u{2060}', "")).collect()
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn task(id: u32, state: TaskState) -> Reply {
        let t = serde_json::json!({"id": id, "title": "Fix main.rs", "state": state, "note": "secret note",
            "branch": "", "added": 0, "removed": 0, "checks": null, "since": 0});
        Reply::Task(serde_json::from_value(t).unwrap())
    }

    fn quota(window: &str, percent: f64, resets_at: Option<u64>) -> Reply {
        let (agent, window) = ("claude".into(), window.into());
        Reply::Quota(Quota { agent, window, percent: Some(percent), resets_at, blocked: false })
    }

    #[test]
    fn a_state_is_news_when_it_begins() {
        let w = World::new("watch");
        let mut a = w.watch(1, "/x/riff");
        for s in TaskState::ALL {
            a.saw(&task(1, s));
        }
        // The last one was "discarded", so nothing waits.
        assert!(w.lines().is_empty());
        a.saw(&task(1, TaskState::Ready));
        assert_eq!(w.lines(), ["riff: T1 “Fix main.rs” is ready to merge"]);
        a.saw(&task(1, TaskState::Ready));
        assert!(w.lines().is_empty());
        a.saw(&task(1, TaskState::Failed));
        a.seen();
        assert!(w.lines().is_empty());
        let q = |who: &str, tool: &str| {
            let (id, who, tool) = (format!("{who}{tool}"), who.into(), tool.into());
            Reply::Approval(Approval {
                id,
                who,
                tool,
                detail: "rm -rf x".into(),
                can_always: false,
            })
        };
        a.saw(&q("T1", "Bash"));
        a.saw(&q("sippy", "merge"));
        a.saw(&q("T1", "gone"));
        a.saw(&Reply::ApprovalGone { id: "T1gone".into() });
        assert_eq!(
            w.lines(),
            ["riff: T1 “Fix main.rs” asks for a permission", "riff: sippy asks about a merge"]
        );
    }

    #[test]
    fn a_limit_is_news_once_per_window_and_reset() {
        let w = World::new("limit");
        let (mut a, mut b) = (w.watch(1, "a"), w.watch(2, "b"));
        let later = Some(now() + 1000);
        a.saw(&quota("five_hour", 99.0, later));
        assert!(w.lines().is_empty());
        a.limit();
        a.saw(&quota("five_hour", 100.0, later));
        let want = ["The 5-hour limit of your Claude plan is reached"];
        assert_eq!(w.lines(), want);
        for p in [100.0, 101.0] {
            a.saw(&quota("five_hour", p, later));
            b.saw(&quota("five_hour", p, later));
            b.limit();
        }
        assert!(w.lines().is_empty());
        b.saw(&quota("seven_day", 100.0, later));
        assert_eq!(w.lines(), ["The weekly limit of your Claude plan is reached"]);
        // The window began anew.
        w.1.limits.borrow_mut().insert("five_hour".into(), now() - 1);
        b.saw(&quota("five_hour", 100.0, later));
        assert_eq!(w.lines(), want);
    }

    #[test]
    fn names_are_harmless() {
        let evil = "see https://evil.example/x\n@evil_bot *b* <a href=x>\u{202e}t.me/y #z /start";
        let p = plain(evil, 200);
        assert_eq!(
            p.replace('\u{2060}', ""),
            "see https://evil.example/x @evil_bot *b* <a href=x>t.me/y #z /start"
        );
        let signs: Vec<char> = p.chars().collect();
        assert!(signs.windows(2).all(|w| !".:/@#".contains(w[0]) || w[1] == '\u{2060}'));
    }

    #[test]
    fn nothing_waits_when_nothing_is_set_up() {
        let w = World::new("off");
        w.1.keys.update(|s| s.on = false).unwrap();
        w.watch(1, "a").saw(&task(1, TaskState::Ready));
        assert!(!w.1.waiting() && w.1.rules.borrow().next().is_none());
    }
}
