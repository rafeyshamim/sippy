//! What is on the screen, and what a key does to it. No I/O.

use crate::{input::Input, text};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::{
    style::{Color, Modifier, Style},
    text::Line,
};
use sippy_core::proto::*;
use std::path::PathBuf;

pub const HELP: &str = "\
Enter        send              Alt+Enter   new line
Esc          stop the answer   Up/Down     earlier messages
PgUp/PgDn    scroll            Ctrl+T      tasks
Tab          put a question aside, or come back to it
Ctrl+C twice close sippy; the work goes on

In the task list:
Enter log    d diff     m merge    i write to the worker
s stop       r go on    x discard  o open in Claude Code

/new              start a new conversation
/diff N  /log N  /merge N  /stop N  /resume N  /discard N
/t N TEXT         write to the worker of task N
/open [N]         open the conversation, or task N, in Claude Code
/quit             close sippy; `sippy stop` also ends the work

Hold Shift to select text with the mouse.";

pub struct Page {
    pub title: String,
    pub body: String,
    pub diff: bool,
    pub scroll: usize,
    /// The body as lines, for a width.
    pub lines: Option<(usize, Vec<Line<'static>>)>,
}

/// A program to run in this terminal.
pub struct External {
    pub task: Option<u32>,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

/// What the answer line is for.
#[derive(Debug, Clone, PartialEq)]
pub enum Asking {
    Trust,
    Confirm(String, Request),
    Approval(String),
}

#[derive(Default)]
pub struct App {
    pub hello: Option<Box<Welcome>>,
    pub items: Vec<Item>,
    /// The items as lines, for `cached_width`.
    pub cache: Vec<Vec<Line<'static>>>,
    pub cached_width: usize,
    pub tasks: Vec<Task>,
    pub approvals: Vec<Approval>,
    pub quotas: Vec<Quota>,
    pub info: Info,
    pub busy: bool,
    pub partial: String,
    pub input: Input,
    /// The answer to a question. Separate, so that a draft survives.
    pub reply: String,
    pub confirm: Option<(String, Request)>,
    pub aside: bool,
    /// The task a message goes to.
    pub to: Option<u32>,
    pub list: Option<usize>,
    pub page: Option<Page>,
    /// Lines above the end; 0 follows new text.
    pub scroll: usize,
    pub notice: Option<String>,
    pub frame: usize,
    pub offline: bool,
    pub reconnect: bool,
    pub quit: bool,
    pub quitting: bool,
    pub bell: bool,
    pub external: Option<External>,
    pub out: Vec<Request>,
}

impl App {
    pub fn apply(&mut self, r: Reply) {
        match r {
            Reply::Welcome(mut w) => {
                self.items = std::mem::take(&mut w.items);
                self.cache.clear();
                self.tasks = std::mem::take(&mut w.tasks);
                self.approvals = std::mem::take(&mut w.approvals);
                self.quotas = std::mem::take(&mut w.quotas);
                self.partial = std::mem::take(&mut w.partial);
                self.busy = w.busy;
                self.info = std::mem::take(&mut w.info);
                if self.info.branch.is_empty() {
                    self.info.branch.clone_from(&w.branch);
                }
                let accent = &self.info.accent;
                if !accent.is_empty() && accent.parse::<Color>().is_err() {
                    self.notice =
                        Some(format!("accent = {accent:?} in config.toml is not a color"));
                }
                self.hello = Some(w);
                self.offline = false;
            }
            Reply::Item(i) => {
                if i.kind == ItemKind::Assistant {
                    self.partial.clear();
                }
                self.items.push(i);
                // The daemon keeps everything; here the last part is enough.
                if self.items.len() > 2000 {
                    self.items.drain(..500);
                    self.cache.drain(..self.cache.len().min(500));
                }
            }
            Reply::Delta { text } => self.partial.push_str(&text),
            Reply::Busy { on } => {
                self.busy = on;
                if !on {
                    self.partial.clear();
                }
            }
            Reply::Task(t) => {
                if matches!(t.state, TaskState::NeedsUser | TaskState::Ready | TaskState::Failed)
                    && self.tasks.iter().any(|o| o.id == t.id && o.state != t.state)
                {
                    self.bell = true;
                }
                match self.tasks.iter_mut().find(|o| o.id == t.id) {
                    Some(o) => *o = t,
                    None => self.tasks.push(t),
                }
            }
            Reply::Approval(a) => {
                self.bell = true;
                self.aside = false;
                self.approvals.push(a);
            }
            Reply::ApprovalGone { id } => {
                if self.asking() == Some(Asking::Approval(id.clone())) {
                    // What was typed belonged to this question, not to the next one.
                    self.reply.clear();
                }
                self.approvals.retain(|a| a.id != id);
            }
            Reply::Quota(q) => {
                self.quotas.retain(|o| o.window != q.window || o.agent != q.agent);
                self.quotas.push(q);
            }
            Reply::Info(i) => {
                let merge = matches!(self.confirm, Some((_, Request::Merge { .. })));
                if merge && self.info.branch != i.branch {
                    self.confirm = None;
                    self.notice = Some(format!("your folder is on {} now", i.branch));
                }
                self.info = i;
            }
            Reply::Page { title, body, diff } => {
                self.page = Some(Page { title, body, diff, scroll: 0, lines: None });
            }
            Reply::Held { task, program, args, cwd } => {
                self.external = Some(External { task, program, args, cwd });
            }
            Reply::Error { text } => self.notice = Some(text),
            Reply::Projects { .. } => {}
            Reply::Cleared => {
                self.items.clear();
                self.cache.clear();
                self.partial.clear();
                self.scroll = 0;
            }
        }
    }

    /// The color for highlights. The other colors come from the terminal's own theme.
    pub fn accent(&self) -> Color {
        self.info.accent.parse().unwrap_or(Color::Rgb(250, 45, 72))
    }

    pub fn trusted(&self) -> bool {
        self.hello.as_ref().is_some_and(|h| h.trusted)
    }

    pub fn asking(&self) -> Option<Asking> {
        if self.hello.is_some() && !self.trusted() {
            return Some(Asking::Trust);
        }
        if let Some((text, r)) = &self.confirm {
            return Some(Asking::Confirm(text.clone(), r.clone()));
        }
        let first = self.approvals.first().filter(|_| !self.aside);
        first.map(|a| Asking::Approval(a.id.clone()))
    }

    /// Something on the screen moves.
    pub fn animated(&self) -> bool {
        self.busy || self.tasks.iter().any(|t| t.state.active())
    }

    /// Tasks in the list: open ones first come first, then what ended last.
    pub fn listed(&self) -> Vec<&Task> {
        let open = self.tasks.iter().filter(|t| !t.state.closed());
        if self.list.is_none() {
            return open.collect();
        }
        open.chain(self.tasks.iter().rev().filter(|t| t.state.closed())).collect()
    }

    fn selected(&self) -> Option<Task> {
        self.listed().get(self.list?).copied().cloned()
    }

    fn send(&mut self, r: Request) {
        self.out.push(r);
    }

    pub fn event(&mut self, e: Event) {
        match e {
            Event::Key(k) if k.kind != KeyEventKind::Release => self.key(k),
            Event::Paste(t) => {
                // Pasted text never answers a question: it may end in a newline or a "y".
                if self.asking().is_none() && self.page.is_none() {
                    self.list = None;
                    self.input.insert(&t);
                }
            }
            Event::Mouse(m) => match m.kind {
                MouseEventKind::ScrollUp => self.move_by(-3),
                MouseEventKind::ScrollDown => self.move_by(3),
                _ => {}
            },
            _ => {}
        }
    }

    fn move_by(&mut self, n: isize) {
        // The view limits both to what there is.
        match &mut self.page {
            Some(p) => p.scroll = p.scroll.saturating_add_signed(n),
            None => self.scroll = self.scroll.saturating_add_signed(-n),
        }
    }

    fn key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let quitting = std::mem::take(&mut self.quitting);
        self.notice = None;
        match k.code {
            KeyCode::Char('c') if ctrl => {
                if quitting {
                    self.quit = true;
                } else if self.asking().is_none() && !self.input.text.is_empty() {
                    self.input.take();
                } else {
                    self.quitting = true;
                    self.notice = Some("Ctrl+C again closes sippy; the work goes on".into());
                }
                return;
            }
            KeyCode::Enter if self.offline => {
                self.reconnect = true;
                return;
            }
            KeyCode::PageUp => return self.move_by(-10),
            KeyCode::PageDown => return self.move_by(10),
            _ if self.offline => return,
            _ => {}
        }
        if let Some(p) = &mut self.page {
            match k.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => self.page = None,
                KeyCode::Up | KeyCode::Char('k') => p.scroll = p.scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => p.scroll = p.scroll.saturating_add(1),
                KeyCode::Home | KeyCode::Char('g') => p.scroll = 0,
                KeyCode::End | KeyCode::Char('G') => p.scroll = usize::MAX,
                KeyCode::Char(' ') => p.scroll = p.scroll.saturating_add(20),
                _ => {}
            }
            return;
        }
        if let Some(asking) = self.asking() {
            self.answer_key(asking, k.code, ctrl);
            return;
        }
        match k.code {
            KeyCode::Tab => self.aside = false,
            KeyCode::Char('t') if ctrl => {
                self.list =
                    if self.list.is_some() || self.tasks.is_empty() { None } else { Some(0) };
            }
            _ if self.list.is_some() => self.list_key(k.code),
            KeyCode::Esc => {
                if self.to.take().is_none() && self.busy {
                    self.send(Request::Interrupt);
                }
            }
            KeyCode::Enter if alt => self.input.insert("\n"),
            KeyCode::Char('j') if ctrl => self.input.insert("\n"),
            KeyCode::Enter => self.submit(),
            KeyCode::Backspace => self.input.backspace(ctrl || alt),
            KeyCode::Char('w' | 'h') if ctrl => self.input.backspace(true),
            KeyCode::Char('u') if ctrl => self.input.delete_to_start(),
            KeyCode::Char('a') if ctrl => self.input.home(),
            KeyCode::Char('e') if ctrl => self.input.end(),
            KeyCode::Char('d') if ctrl && self.input.text.is_empty() => self.quit = true,
            KeyCode::Delete | KeyCode::Char('d') if k.code == KeyCode::Delete || ctrl => {
                self.input.delete()
            }
            KeyCode::Left => self.input.left(ctrl || alt),
            KeyCode::Right => self.input.right(ctrl || alt),
            KeyCode::Home => self.input.home(),
            KeyCode::End if self.input.text.is_empty() => self.scroll = 0,
            KeyCode::End => self.input.end(),
            KeyCode::Up => self.input.up(),
            KeyCode::Down => self.input.down(),
            KeyCode::Char(c) if !ctrl && !alt => self.input.insert(c.encode_utf8(&mut [0; 4])),
            _ => {}
        }
    }

    /// Questions are answered with a line, never with one key: a question can appear
    /// while the user is typing something else.
    fn answer_key(&mut self, asking: Asking, k: KeyCode, ctrl: bool) {
        match k {
            KeyCode::Char('u' | 'w') if ctrl => self.reply.clear(),
            KeyCode::Char(c) if !ctrl => self.reply.push(c),
            KeyCode::Backspace => drop(self.reply.pop()),
            KeyCode::Tab if matches!(asking, Asking::Approval(_)) => {
                self.reply.clear();
                self.aside = true;
            }
            KeyCode::Esc => {
                self.reply.clear();
                self.confirm = None;
            }
            KeyCode::Enter => {
                let line = std::mem::take(&mut self.reply);
                let line = line.trim();
                let (word, reason) = line.split_once(' ').unwrap_or((line, ""));
                let always = matches!(&asking, Asking::Approval(id)
                    if self.approvals.iter().any(|a| a.id == *id && a.can_always));
                let answer = match word {
                    "y" | "yes" if reason.is_empty() => Some((true, false)),
                    "a" | "always" if always && reason.is_empty() => Some((true, true)),
                    "n" | "no" => Some((false, false)),
                    _ => None,
                };
                let Some((yes, always)) = answer else {
                    if !line.is_empty() {
                        self.notice = Some("Nothing was decided. Answer with y or n, or press Tab to write a message.".into());
                    }
                    return;
                };
                match asking {
                    Asking::Trust => {
                        self.send(Request::Trust { yes });
                        self.quit = !yes;
                    }
                    Asking::Confirm(_, r) => {
                        self.confirm = None;
                        if yes {
                            self.send(r);
                        }
                    }
                    Asking::Approval(id) => {
                        self.approvals.retain(|a| a.id != id);
                        self.send(Request::Answer {
                            id,
                            allow: yes,
                            always,
                            reason: reason.trim().into(),
                        });
                    }
                }
            }
            _ => {}
        }
    }

    fn list_key(&mut self, k: KeyCode) {
        let count = self.listed().len();
        let at = self.list.unwrap_or(0).min(count.saturating_sub(1));
        match k {
            KeyCode::Up | KeyCode::Char('k') => self.list = Some(at.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => {
                self.list = Some((at + 1).min(count.saturating_sub(1)))
            }
            KeyCode::Esc | KeyCode::Char('q') => self.list = None,
            _ => {
                let Some(t) = self.selected() else { return };
                match k {
                    KeyCode::Enter => self.act("log", t.id),
                    KeyCode::Char('d') => self.act("diff", t.id),
                    KeyCode::Char('m') => self.act("merge", t.id),
                    KeyCode::Char('s') => self.act("stop", t.id),
                    KeyCode::Char('r') => self.act("resume", t.id),
                    KeyCode::Char('x') => self.act("discard", t.id),
                    KeyCode::Char('o') => self.act("open", t.id),
                    KeyCode::Char('i') => {
                        self.to = Some(t.id);
                        self.list = None;
                    }
                    _ => {}
                }
            }
        }
    }

    fn act(&mut self, what: &str, task: u32) {
        let Some(t) = self.tasks.iter().find(|t| t.id == task) else {
            self.notice = Some(format!("there is no T{task}"));
            return;
        };
        let branch = &self.info.branch;
        let checks = match t.checks {
            Some(true) => "checks passed",
            Some(false) => "CHECKS FAILED",
            None => "NOT checked",
        };
        match what {
            "log" => self.send(Request::Log { task }),
            "diff" => self.send(Request::Diff { task }),
            "stop" => self.send(Request::TaskStop { task }),
            "resume" => self.send(Request::TaskResume { task }),
            "open" => self.send(Request::Hold { task: Some(task) }),
            "merge" => {
                let text = format!(
                    "Merge T{task} into {branch}? {} · +{} −{} · {checks}",
                    t.title, t.added, t.removed
                );
                self.confirm = Some((text, Request::Merge { task, into: branch.clone() }));
            }
            _ => {
                let text = format!("Discard T{task} and its changes? {}", t.title);
                self.confirm = Some((text, Request::Discard { task }));
            }
        }
    }

    fn submit(&mut self) {
        if self.input.text.trim().is_empty() {
            return;
        }
        if !self.trusted() {
            self.notice = Some("not connected yet".into());
            return;
        }
        let text = self.input.take();
        self.scroll = 0;
        // A path such as /etc/hosts is no command.
        let command = text
            .trim()
            .strip_prefix('/')
            .filter(|c| !c.split(' ').next().is_some_and(|w| w.contains('/')));
        if let Some(c) = command {
            self.command(c, &text);
        } else if let Some(task) = self.to.take() {
            self.send(Request::TaskSay { task, text });
        } else {
            self.send(Request::Say { text });
        }
    }

    fn command(&mut self, c: &str, whole: &str) {
        let (word, rest) = c.split_once(char::is_whitespace).unwrap_or((c, ""));
        let rest = rest.trim();
        let number = |s: &str| s.trim_start_matches(['T', 't']).parse::<u32>().ok();
        match (word, number(rest)) {
            ("help" | "?", _) => {
                self.page = Some(Page {
                    title: "help".into(),
                    body: HELP.into(),
                    diff: false,
                    scroll: 0,
                    lines: None,
                });
            }
            ("new" | "clear", _) => self.send(Request::NewChat),
            ("quit" | "exit", _) => self.quit = true,
            ("tasks", _) if !self.tasks.is_empty() => self.list = Some(0),
            ("tasks", _) => self.notice = Some("there are no tasks yet".into()),
            ("open", None) if rest.is_empty() => self.send(Request::Hold { task: None }),
            ("diff" | "log" | "merge" | "stop" | "resume" | "discard" | "open", Some(n)) => {
                self.act(word, n)
            }
            ("t", _) if rest.split_once(' ').and_then(|(n, _)| number(n)).is_some() => {
                if let Some((n, text)) = rest.split_once(' ')
                    && let Some(task) = number(n)
                {
                    self.send(Request::TaskSay { task, text: text.trim().into() });
                }
            }
            _ => {
                self.notice =
                    Some(format!("/{word} is not known or needs a task number; see /help"));
                self.input.set(whole.into());
            }
        }
    }

    /// Makes sure every item is available as lines of this width.
    pub fn lay_out(&mut self, width: usize) {
        if self.cached_width != width {
            self.cache.clear();
            self.cached_width = width;
        }
        let accent = self.accent();
        let root = self.hello.as_ref().map(|h| format!("{}/", h.root.display()));
        for i in self.cache.len()..self.items.len() {
            let mut out = Vec::new();
            let item = &self.items[i];
            let tool_run =
                item.kind == ItemKind::Tool && i > 0 && self.items[i - 1].kind == ItemKind::Tool;
            if !tool_run {
                out.push(Line::default());
            }
            // Files of the project without the long way to them.
            let short = root.as_ref().filter(|_| item.kind == ItemKind::Tool);
            let short = short.map(|r| Item { kind: item.kind, text: item.text.replace(r, "") });
            item_lines(short.as_ref().unwrap_or(item), accent, width, &mut out);
            self.cache.push(out);
        }
    }
}

pub fn item_lines(item: &Item, accent: Color, width: usize, out: &mut Vec<Line<'static>>) {
    let marked = |mark: &str, style: Style, body: Style, out: &mut Vec<Line<'static>>| {
        for (i, l) in item.text.lines().enumerate() {
            let mark = if i == 0 { mark.to_owned() } else { " ".repeat(mark.chars().count()) };
            text::wrap(&[(mark, style), (l.replace('\t', "    "), body)], width, 2, out);
        }
    };
    let bold = Style::new().add_modifier(Modifier::BOLD);
    match item.kind {
        ItemKind::User => marked("❯ ", Style::new().fg(accent), bold, out),
        ItemKind::Assistant => text::markdown(&item.text, width, out),
        ItemKind::Tool => marked("● ", text::DIM, text::DIM, out),
        ItemKind::Info => marked("· ", Style::new().fg(Color::Yellow), Style::new(), out),
        ItemKind::Error => {
            marked("✗ ", Style::new().fg(Color::Red), Style::new().fg(Color::Red), out)
        }
    }
}
