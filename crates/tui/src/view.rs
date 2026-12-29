use crate::{
    app::{App, Asking, item_lines},
    text::{self, DIM},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Padding, Paragraph},
};
use sippy_core::proto::*;
use std::time::{SystemTime, UNIX_EPOCH};

const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

fn fg(c: Color) -> Style {
    Style::new().fg(c)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn span(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

/// `12345` as `12.3k`.
fn count(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// Cut to a width, with a sign that something is missing.
fn fit(s: &str, width: usize) -> String {
    if Span::raw(s).width() <= width {
        return s.to_owned();
    }
    let mut out = String::new();
    for c in s.chars() {
        out.push(c);
        if Span::raw(&out).width() >= width {
            out.pop();
            break;
        }
    }
    out.push('…');
    out
}

/// Claude's names for the parts of the plan, in plain words.
fn window(name: &str) -> String {
    match name {
        "five_hour" => "5 hours".into(),
        "seven_day" => "week".into(),
        _ => name.replace('_', " "),
    }
}

fn panel(title: impl Into<Line<'static>>, border: Style) -> Block<'static> {
    Block::bordered().border_type(BorderType::Rounded).border_style(border).title(title)
}

const SIDE: u16 = 38;

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    if area.width < 20 || area.height < 6 {
        f.render_widget("too small", area);
        return;
    }
    if app.page.is_some() {
        page(f, app, area);
        return;
    }
    let [area, foot] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
    let wide = area.width >= 110 && area.height >= 23;
    let mut plan_shown = false;
    let area = if wide {
        let [main, side] =
            Layout::horizontal([Constraint::Min(1), Constraint::Length(SIDE)]).areas(area);
        plan_shown = aside(f, app, side);
        main
    } else {
        area
    };
    let least = if area.height < 15 { 1 } else { 3 };
    let bottom = match app.asking() {
        Some(asking) => question(app, &asking, area, area.height.saturating_sub(least + 2)),
        None => input(app, area),
    };
    let asked = bottom.lines.len() as u16 + 2;
    let listed = app.listed().len();
    let most = if app.list.is_some() { area.height as usize / 3 } else { 4 };
    let tasks = if listed == 0 { 0 } else { listed.min(most.max(1)) as u16 + 2 };
    // The question or the message needs its room more than the list.
    let tasks = match area.height.saturating_sub(least + asked) {
        0..3 => 0,
        free => tasks.min(free),
    };
    let [body, list, ask] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(tasks),
        Constraint::Length(asked),
    ])
    .areas(area);
    transcript(f, app, body, wide);
    if tasks > 0 {
        task_list(f, app, list);
    }
    let title = Span::styled(bottom.title, bottom.style.add_modifier(Modifier::BOLD));
    let block = panel(title, bottom.style).padding(Padding::horizontal(1));
    let inner = block.inner(ask);
    f.render_widget(block, ask);
    f.render_widget(Paragraph::new(bottom.lines), inner);
    if let Some((line, column)) = bottom.cursor.filter(|_| app.list.is_none()) {
        let x = (inner.x + column as u16).min(inner.right().saturating_sub(1));
        f.set_cursor_position((x, inner.y + line as u16));
    }
    footer(f, app, foot, plan_shown);
}

/// What needs attention, for the corner of the conversation.
fn status(app: &App) -> Line<'static> {
    let running = app.tasks.iter().filter(|t| t.state.active()).count();
    let mut out = Vec::new();
    if running > 0 {
        out.push(Span::styled(format!(" {running} running "), DIM));
    }
    if !app.approvals.is_empty() {
        let text = format!(" {} waiting for you ", app.approvals.len());
        out.push(Span::styled(text, BOLD.fg(app.accent())));
    }
    Line::from(out)
}

/// The column on the right: how sippy is doing, the project, the plan and the agent. Returns
/// whether there was room for the plan.
fn aside(f: &mut Frame, app: &App, area: Rect) -> bool {
    let width = area.width as usize - 4;
    let i = &app.info;
    let row = |name: &str, value: String| {
        Line::from(vec![
            Span::styled(format!("{name:<9}"), DIM),
            Span::raw(fit(&value, width.saturating_sub(9))),
        ])
    };
    let mut panels = vec![("sippy", mug(app))];

    let mut project = Vec::new();
    if let Some(h) = &app.hello {
        let root = h.root.to_string_lossy();
        let home = std::env::var("HOME").ok().filter(|home| !home.is_empty());
        let path = match home.and_then(|home| root.strip_prefix(&home).map(str::to_owned)) {
            Some(rest) => format!("~{rest}"),
            None => root.into_owned(),
        };
        // The end of a path says more than its start.
        let room = width.saturating_sub(9);
        let (mut end, size) = (path.as_str(), |t: &str| Span::raw(t).width());
        while size(end) + 1 > room && size(&path) > room {
            let Some(at) = end.char_indices().nth(1).map(|c| c.0) else { break };
            end = &end[at..];
        }
        let cut = if end.len() < path.len() { "…" } else { "" };
        project.push(row("folder", format!("{cut}{end}")));
        project.push(row("branch", i.branch.clone()));
        let head = match (&*i.head, i.dirty) {
            ("", None) => "…",
            ("", _) => "none yet",
            (head, _) => head,
        };
        project.push(row("commit", head.into()));
        project.push(row(
            "files",
            match i.dirty {
                None => "…".into(),
                Some(0) => "all committed".into(),
                Some(1) => "1 not committed".into(),
                Some(n) => format!("{n} not committed"),
            },
        ));
        let checks = if h.checks.is_empty() { "none".into() } else { h.checks.join(", ") };
        project.push(row("checks", checks));
    }
    panels.push(("Project", project));

    let mut agent = vec![row("model", i.model.clone())];
    let worker = i.worker_model.as_deref().unwrap_or("your default");
    // An older daemon does not say it.
    if i.max_workers > 0 {
        agent.push(row("workers", format!("{worker}, {} at once", i.max_workers)));
    }
    if let Some(took) = i.took {
        agent.push(row("answer", format!("took {}", span(took))));
    }
    if i.output_tokens > 0 {
        agent.push(row(
            "tokens",
            format!("{} in, {} out", count(i.input_tokens), count(i.output_tokens)),
        ));
        let cached = i.cached_tokens * 100 / i.input_tokens.max(1);
        agent.push(row("cached", format!("{cached}% of what went in")));
    }
    if let Some(gb) = i.free_gb {
        agent.push(row("memory", format!("{gb:.1} GB free")));
    }
    if let Some(v) = &i.agent {
        agent.push(row("claude", v.clone()));
    }
    panels.push(("Agent", agent));

    let mut plan = Vec::new();
    for q in &app.quotas {
        let name = window(&q.window);
        let value = match q.percent {
            _ if q.blocked => "limit reached".to_owned(),
            Some(p) => format!("{p:.0}%"),
            None => "ok".to_owned(),
        };
        let name = fit(&name, width.saturating_sub(value.len() + 1));
        let gap = width.saturating_sub(Span::raw(&name).width() + value.len());
        let strong = if q.blocked { fg(Color::Red) } else { BOLD };
        plan.push(Line::from(vec![
            Span::raw(name),
            Span::raw(" ".repeat(gap)),
            Span::styled(value, strong),
        ]));
        if let Some(p) = q.percent {
            let full = (p.clamp(0.0, 100.0) / 100.0 * width as f64).round() as usize;
            plan.push(Line::from(vec![
                Span::styled("━".repeat(full), fg(app.accent())),
                Span::styled("─".repeat(width - full), DIM),
            ]));
        }
        if let Some(t) = q.resets_at.map(|t| t.saturating_sub(now())).filter(|t| *t > 0) {
            plan.push(Line::styled(format!("resets in {}", span(t)), DIM));
        }
    }
    if plan.is_empty() {
        plan.push(Line::styled("no numbers from Claude yet", DIM));
    }
    panels.insert(2, ("Plan", plan));

    let closed = app.tasks.iter().rev().filter(|t| t.state.closed()).take(5);
    let closed: Vec<Line> = closed
        .map(|t| {
            let title = fit(&format!("T{} {}", t.id, t.title), width.saturating_sub(2));
            Line::from(vec![mark(t, 0, app.accent()), Span::raw(format!(" {title}"))])
        })
        .collect();
    if !closed.is_empty() {
        panels.push(("Finished", closed));
    }

    // Whole panels only; the last one takes the rest of the column.
    let mut y = area.y;
    let mut shown: Vec<_> = Vec::new();
    for (title, lines) in panels {
        let height = lines.len() as u16 + 2;
        if y + height > area.bottom() {
            break;
        }
        shown.push((title, lines, Rect::new(area.x, y, area.width, height)));
        y += height;
    }
    if let Some((.., last)) = shown.last_mut() {
        last.height = area.bottom() - last.y;
    }
    let plan_shown = shown.iter().any(|s| s.0 == "Plan");
    for (title, lines, at) in shown {
        let block =
            panel(Span::styled(format!(" {title} "), BOLD), DIM).padding(Padding::horizontal(1));
        f.render_widget(Paragraph::new(lines).block(block), at);
    }
    plan_shown
}

/// A cup that steams while sippy works.
fn mug(app: &App) -> Vec<Line<'static>> {
    let accent = app.accent();
    let working = app.animated();
    let (face, words) = if app.offline {
        ("x _ x", "no connection".to_owned())
    } else if app.asking().is_some() || !app.approvals.is_empty() {
        ("• ? •", "waiting for you".to_owned())
    } else if app.busy {
        let since = app.info.since.map(|t| format!(" {}", span(now().saturating_sub(t))));
        ("• o •", format!("thinking{}", since.unwrap_or_default()))
    } else if working {
        ("• ‿ •", "a worker is busy".to_owned())
    } else {
        ("- ‿ -", "ready when you are".to_owned())
    };
    let steam = match app.frame / 4 % 2 {
        _ if !working => ["         ", "         "],
        0 => ["  (  (   ", "   )  )  "],
        _ => ["   )  )  ", "  (  (   "],
    };
    let cup = |s: &str| Line::styled(s.to_owned(), fg(accent)).centered();
    vec![
        Line::styled(steam[0], DIM).centered(),
        Line::styled(steam[1], DIM).centered(),
        cup("╭───────╮  "),
        Line::from(vec![
            Span::styled("│ ", fg(accent)),
            Span::styled(face, BOLD),
            Span::styled(" ├─╮", fg(accent)),
        ])
        .centered(),
        cup("│       ├─╯"),
        cup("╰───────╯  "),
        Line::styled(words, DIM).centered(),
    ]
}

/// Longer lines are hard to read.
const READABLE: u16 = 120;

fn transcript(f: &mut Frame, app: &mut App, area: Rect, wide: bool) {
    let accent = app.accent();
    let mut title = Vec::new();
    match &app.hello {
        Some(h) => {
            if !wide {
                title.push(Span::styled(" sippy ·", BOLD.fg(accent)));
            }
            title.push(Span::styled(format!(" {} ", h.project), BOLD));
            let branch = fit(&app.info.branch, area.width as usize / 2);
            title.push(Span::styled(format!("· {branch} "), DIM));
        }
        None => title.push(Span::styled(" sippy ", BOLD.fg(accent))),
    }
    let block = panel(Line::from(title), DIM)
        .title(status(app).right_aligned())
        .padding(Padding::horizontal(1));
    let mut inner = block.inner(area);
    f.render_widget(block, area);
    inner.width = inner.width.min(READABLE);
    let area = inner;
    if area.is_empty() {
        return;
    }
    let width = area.width as usize;
    app.lay_out(width);
    let mut last = Vec::new();
    if !app.partial.is_empty() {
        last.push(Line::default());
        text::markdown(&app.partial, width, &mut last);
    }
    if app.busy {
        last.push(Line::default());
        let since = app.info.since.map(|t| format!(" {}", span(now().saturating_sub(t))));
        last.push(Line::from(vec![
            Span::styled(SPIN[app.frame % SPIN.len()], fg(accent)),
            Span::styled(format!(" working{} (Esc stops)", since.unwrap_or_default()), DIM),
        ]));
    }
    if app.items.is_empty() && app.partial.is_empty() && !app.busy && app.trusted() {
        let hello = Item {
            kind: ItemKind::Assistant,
            text: "Ask something about this repository, or say what should be changed.\n\
                   sippy plans it, a worker does it in its own copy, and you decide about the merge.\n\n/help shows the keys."
                .into(),
        };
        last.push(Line::default());
        item_lines(&hello, accent, width, &mut last);
    }
    let height = area.height as usize;
    let total = app.cache.iter().map(Vec::len).sum::<usize>() + last.len();
    app.scroll = app.scroll.min(total.saturating_sub(height));
    // Only what is visible is copied, from the end upwards.
    let mut skip = app.scroll;
    let mut lines: Vec<Line> = Vec::with_capacity(height);
    for l in last.iter().rev().chain(app.cache.iter().rev().flat_map(|c| c.iter().rev())) {
        if skip > 0 {
            skip -= 1;
        } else if lines.len() < height {
            lines.push(l.clone());
        } else {
            break;
        }
    }
    lines.reverse();
    f.render_widget(Paragraph::new(lines), area);
    if app.scroll > 0 {
        let hint = format!(" ↓ {} more lines ", app.scroll);
        let w = (hint.chars().count() as u16).min(area.width);
        let at = Rect::new(area.right() - w, area.bottom() - 1, w, 1);
        f.render_widget(Clear, at);
        f.render_widget(Span::styled(hint, fg(accent)), at);
    }
}

fn mark(t: &Task, frame: usize, accent: Color) -> Span<'static> {
    match t.state {
        TaskState::Running | TaskState::Checking => {
            Span::styled(SPIN[frame % SPIN.len()], fg(accent))
        }
        TaskState::Ready | TaskState::Merged => Span::styled("✓", fg(Color::Green)),
        TaskState::Failed => Span::styled("✗", fg(Color::Red)),
        TaskState::NeedsUser => Span::styled("?", BOLD.fg(accent)),
        TaskState::Paused => Span::styled("‖", fg(accent)),
        TaskState::Queued | TaskState::Done | TaskState::Discarded => Span::styled("·", DIM),
    }
}

fn task_list(f: &mut Frame, app: &App, area: Rect) {
    let listed = app.listed();
    let rows = area.height.saturating_sub(2) as usize;
    let at = app.list.map(|i| i.min(listed.len().saturating_sub(1)));
    let first = at.map_or(0, |a| a.saturating_sub(rows.saturating_sub(1)));
    let (border, keys) = if at.is_some() {
        // On the left: a small screen cuts the end.
        let keys = " Enter log · d diff · m merge · i write · s stop · r go on · x discard · o open · Esc ";
        (fg(app.accent()), Line::styled(keys, DIM))
    } else {
        (DIM, Line::styled(" Ctrl+T ", DIM).right_aligned())
    };
    let block = panel(Span::styled(" Tasks ", BOLD), border).title_bottom(keys);
    let mut lines = Vec::new();
    for (i, t) in listed.iter().enumerate().skip(first).take(rows) {
        let mut l = vec![
            Span::raw(" "),
            mark(t, app.frame, app.accent()),
            Span::styled(format!(" T{} {}", t.id, t.title), BOLD),
            Span::styled(format!("  {}", t.state.name()), DIM),
        ];
        if t.added + t.removed > 0 {
            l.push(Span::styled(format!(" +{}", t.added), fg(Color::Green)));
            l.push(Span::styled(format!(" −{}", t.removed), fg(Color::Red)));
        }
        if t.state.active() {
            l.push(Span::styled(format!(" {}", span(now().saturating_sub(t.since))), DIM));
        }
        l.push(Span::styled(format!("  {}", t.note), DIM));
        if at == Some(i) {
            // One bar over the whole row, like the chosen song in a player.
            let used: usize = l.iter().map(Span::width).sum();
            l.push(Span::raw(" ".repeat((area.width as usize).saturating_sub(used + 2))));
            // Reversed, so that it can be read whatever the color is.
            let bar = BOLD.fg(app.accent()).add_modifier(Modifier::REVERSED);
            l = l.into_iter().map(|s| Span::styled(s.content, bar)).collect();
        }
        lines.push(Line::from(l));
    }
    f.render_widget(Paragraph::new(lines).block(block), area);
}

struct Bottom {
    title: String,
    style: Style,
    lines: Vec<Line<'static>>,
    cursor: Option<(usize, usize)>,
}

fn input(app: &App, area: Rect) -> Bottom {
    let width = (area.width as usize).saturating_sub(6);
    let (all, (line, column)) = app.input.lines(width);
    let most = (area.height as usize / 3).clamp(1, 10);
    let first = (line + 1).saturating_sub(most);
    let lines = all.into_iter().enumerate().skip(first).take(most).map(|(i, l)| {
        Line::from(vec![
            Span::styled(if i == 0 { "❯ " } else { "  " }, fg(app.accent())),
            Span::raw(l),
        ])
    });
    let title = match app.to {
        Some(t) => format!(" to the worker of T{t} (Esc: to sippy) "),
        None => " Message ".to_owned(),
    };
    let mut lines: Vec<Line> = lines.collect();
    if let (true, Some(l)) = (app.input.text.is_empty(), lines.first_mut()) {
        let hint = fit("Ask something, or say what to change", width);
        l.push_span(Span::styled(hint, DIM));
    }
    // The part that gets the keys has the bright frame.
    let style = if app.list.is_some() { DIM } else { fg(app.accent()) };
    Bottom { title, style, lines, cursor: Some((line - first, column + 2)) }
}

/// At most `room` lines.
fn question(app: &App, asking: &Asking, area: Rect, room: u16) -> Bottom {
    let width = (area.width as usize).saturating_sub(4);
    let mut lines = Vec::new();
    let mut add = |t: &str, style: Style| {
        for l in t.lines() {
            text::wrap(&[(l.replace('\t', "    "), style)], width, 0, &mut lines);
        }
    };
    let (title, choices) = match asking {
        Asking::Trust => {
            if let Some(h) = &app.hello {
                add(&h.root.to_string_lossy(), BOLD);
                add(
                    "Claude Code will run here with this project's own hooks and settings. Only agree if you trust its files.",
                    Style::new(),
                );
                if let Some(p) = &h.problem {
                    add(p, fg(Color::Red));
                }
                let network = if h.check_network { "with network" } else { "no network" };
                add(&format!("Checks after each task (in a sandbox, {network}):"), DIM);
                add(
                    &if h.checks.is_empty() { "  none".into() } else { list(&h.checks) },
                    text::CODE,
                );
                if h.checks.is_empty() {
                    add(
                        "sippy found no tests here, so it cannot tell whether a change works. Write `checks = [\"...\"]` into sippy.toml to change that.",
                        fg(Color::Yellow),
                    );
                }
                if !h.setup.is_empty() {
                    add(
                        "Before each task, with internet, but without seeing your home folder:",
                        DIM,
                    );
                    add(&list(&h.setup), text::CODE);
                }
                if !h.allow.is_empty() {
                    add("Commands workers may run WITHOUT asking:", BOLD.fg(app.accent()));
                    add(&list(&h.allow), text::CODE);
                }
            }
            (" Do you trust this project? ".to_owned(), "y = yes   n = no, close")
        }
        Asking::Confirm(what, _) => {
            add(what, Style::new());
            (" Sure? ".to_owned(), "y = yes   n = no")
        }
        Asking::Approval(id) => match app.approvals.iter().find(|a| a.id == *id) {
            Some(a) => {
                add(&a.detail, text::CODE);
                let choices = if a.can_always {
                    "y = yes   a = always this exact command   n REASON = no   Tab = later"
                } else {
                    "y = yes   n REASON = no   Tab = later"
                };
                (format!(" {} asks: {} ", a.who, a.tool), choices)
            }
            None => (String::new(), ""),
        },
    };
    let room = room as usize;
    let mut end = vec![String::new()];
    for c in choices.split("   ") {
        match end.last_mut() {
            Some(l) if l.is_empty() => *l = c.to_owned(),
            Some(l) if l.len() + 3 + c.len() <= width => *l += &format!("   {c}"),
            _ => end.push(c.to_owned()),
        }
    }
    if end.len() + 2 > room {
        end.clear();
    }
    // A long command must not hide its end: say how much is missing.
    let most = room.saturating_sub(end.len() + 1).max(1);
    if lines.len() > most {
        let hidden = lines.len() - (most - 1);
        lines.truncate(most - 1);
        lines.push(Line::styled(
            format!("… {hidden} MORE LINES NOT SHOWN. Make the window larger, or answer n."),
            fg(Color::Red),
        ));
    }
    lines.extend(end.into_iter().map(|l| Line::styled(l, DIM)));
    // The end of the answer is what is being typed.
    let mut reply = app.reply.as_str();
    while Span::raw(reply).width() + 4 > width && !reply.is_empty() {
        let next = reply.char_indices().nth(1).map_or(reply.len(), |c| c.0);
        reply = &reply[next..];
    }
    let reply = reply.to_owned();
    let column = 2 + Span::raw(&reply).width();
    let cursor = Some((lines.len(), column));
    lines.push(Line::from(vec![Span::styled("❯ ", fg(app.accent())), Span::raw(reply)]));
    Bottom { title, style: fg(app.accent()), lines, cursor }
}

fn list(all: &[String]) -> String {
    all.iter().map(|c| format!("  {c}\n")).collect()
}

/// The plan, or the keys when the plan is shown elsewhere.
fn footer(f: &mut Frame, app: &App, area: Rect, plan_shown: bool) {
    if app.offline {
        let t = "The connection to sippy ended. Enter connects again, Ctrl+C twice closes.";
        f.render_widget(Line::styled(t, fg(Color::Red)), area);
        return;
    }
    if let Some(n) = &app.notice {
        f.render_widget(Line::styled(n.replace('\n', " "), fg(app.accent())), area);
        return;
    }
    let quota = |q: &Quota| {
        let reset = q.resets_at.map(|t| t.saturating_sub(now())).filter(|t| *t > 0);
        let reset = reset.map(|t| format!(", resets in {}", span(t))).unwrap_or_default();
        match q.percent {
            _ if q.blocked => {
                Some(format!("{} {} limit reached{reset}", q.agent, window(&q.window)))
            }
            Some(p) => Some(format!("{} {} {p:.0}%{reset}", q.agent, window(&q.window))),
            None => None,
        }
    };
    let left: Vec<_> = app.quotas.iter().filter_map(quota).collect();
    let left = if plan_shown {
        " Enter send · Alt+Enter new line · Esc stop · PgUp/PgDn scroll · Ctrl+T tasks · /new"
            .to_owned()
    } else {
        left.join(" · ")
    };
    f.render_widget(Line::styled(left, DIM), area);
    let hint = if app.aside && !app.approvals.is_empty() {
        Line::styled("Tab: a question waits for you ", BOLD.fg(app.accent()))
    } else {
        Line::styled("/help ", DIM)
    };
    f.render_widget(hint.right_aligned(), area);
}

fn page(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(p) = &mut app.page else { return };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(DIM)
        .title(Span::styled(format!(" {} ", p.title), BOLD))
        .title_bottom(Span::styled(" Up/Down · Space · Esc closes ", DIM));
    let inner = block.inner(area);
    let width = inner.width as usize;
    if p.lines.as_ref().is_none_or(|(w, _)| *w != width) {
        let mut lines = Vec::new();
        if p.diff {
            text::diff(&p.body, width, &mut lines);
        } else {
            text::plain(&p.body, Style::new(), width, &mut lines);
        }
        p.lines = Some((width, lines));
    }
    let Some((_, lines)) = &p.lines else { return };
    let height = inner.height as usize;
    p.scroll = p.scroll.min(lines.len().saturating_sub(height));
    let seen: Vec<Line> = lines.iter().skip(p.scroll).take(height).cloned().collect();
    f.render_widget(block, area);
    f.render_widget(Paragraph::new(seen), inner);
}
