use crate::{
    app::{App, Asking, item_lines},
    text::{self, DIM},
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph},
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
    let bottom = match app.asking() {
        Some(asking) => question(app, &asking, area),
        None => input(app, area),
    };
    let listed = app.listed().len();
    let most = if app.list.is_some() { area.height as usize / 3 } else { 4 };
    let tasks = if listed == 0 { 0 } else { listed.min(most.max(1)) as u16 + 1 };
    let [head, body, list, ask, foot] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(tasks),
        Constraint::Length(bottom.lines.len() as u16 + 2),
        Constraint::Length(1),
    ])
    .areas(area);
    header(f, app, head);
    transcript(f, app, body);
    if tasks > 0 {
        task_list(f, app, list);
    }
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(bottom.style)
        .title(Span::styled(bottom.title, bottom.style.add_modifier(Modifier::BOLD)));
    let inner = block.inner(ask);
    f.render_widget(block, ask);
    f.render_widget(Paragraph::new(bottom.lines), inner);
    if let Some((line, column)) = bottom.cursor.filter(|_| app.list.is_none()) {
        let x = (inner.x + column as u16).min(inner.right().saturating_sub(1));
        f.set_cursor_position((x, inner.y + line as u16));
    }
    footer(f, app, foot);
}

fn header(f: &mut Frame, app: &App, area: Rect) {
    let Some(h) = &app.hello else {
        f.render_widget(Line::styled("sippy", BOLD), area);
        return;
    };
    let running = app.tasks.iter().filter(|t| t.state.active()).count();
    let mut right = Vec::new();
    if running > 0 {
        right.push(format!("{running} running"));
    }
    if !app.approvals.is_empty() {
        right.push(format!("{} waiting for you", app.approvals.len()));
    }
    let left = Line::from(vec![
        Span::styled("sippy", BOLD.fg(Color::Cyan)),
        Span::styled(format!(" · {} · {}", h.project, h.branch), DIM),
    ]);
    f.render_widget(left, area);
    f.render_widget(Line::styled(right.join(" · "), fg(Color::Yellow)).right_aligned(), area);
}

fn transcript(f: &mut Frame, app: &mut App, area: Rect) {
    let width = area.width as usize;
    app.lay_out(width);
    let mut last = Vec::new();
    if !app.partial.is_empty() {
        last.push(Line::default());
        text::markdown(&app.partial, width, &mut last);
    }
    if app.busy {
        last.push(Line::default());
        let spin = SPIN[app.frame % SPIN.len()];
        last.push(Line::styled(format!("{spin} working (Esc stops)"), DIM));
    }
    if app.items.is_empty() && app.partial.is_empty() && !app.busy && app.trusted() {
        let hello = Item {
            kind: ItemKind::Assistant,
            text: "Ask something about this repository, or say what should be changed.\n\
                   sippy plans it, a worker does it in its own copy, and you decide about the merge.\n\n/help shows the keys."
                .into(),
        };
        last.push(Line::default());
        item_lines(&hello, width, &mut last);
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
        f.render_widget(Span::styled(hint, fg(Color::Yellow)), at);
    }
}

fn mark(t: &Task, frame: usize) -> Span<'static> {
    match t.state {
        TaskState::Running | TaskState::Checking => {
            Span::styled(SPIN[frame % SPIN.len()], fg(Color::Cyan))
        }
        TaskState::Ready | TaskState::Merged => Span::styled("✓", fg(Color::Green)),
        TaskState::Failed => Span::styled("✗", fg(Color::Red)),
        TaskState::NeedsUser => Span::styled("?", fg(Color::Yellow)),
        TaskState::Paused => Span::styled("‖", fg(Color::Yellow)),
        TaskState::Queued | TaskState::Done | TaskState::Discarded => Span::styled("·", DIM),
    }
}

fn task_list(f: &mut Frame, app: &App, area: Rect) {
    let listed = app.listed();
    let rows = area.height as usize - 1;
    let at = app.list.map(|i| i.min(listed.len().saturating_sub(1)));
    let first = at.map_or(0, |a| a.saturating_sub(rows.saturating_sub(1)));
    let title = if at.is_some() {
        "─ Tasks: Enter log · d diff · m merge · i write · s stop · r go on · x discard · o open · Esc "
    } else {
        "─ Tasks (Ctrl+T) "
    };
    let fill = "─".repeat((area.width as usize).saturating_sub(title.chars().count()));
    let mut lines = vec![Line::styled(format!("{title}{fill}"), DIM)];
    for (i, t) in listed.iter().enumerate().skip(first).take(rows) {
        let mut l = vec![
            Span::raw(if at == Some(i) { "▌" } else { " " }),
            mark(t, app.frame),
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
        let l = Line::from(l);
        lines.push(if at == Some(i) {
            l.style(Style::new().add_modifier(Modifier::REVERSED))
        } else {
            l
        });
    }
    f.render_widget(Paragraph::new(lines), area);
}

struct Bottom {
    title: String,
    style: Style,
    lines: Vec<Line<'static>>,
    cursor: Option<(usize, usize)>,
}

fn input(app: &App, area: Rect) -> Bottom {
    let width = (area.width as usize).saturating_sub(4);
    let (all, (line, column)) = app.input.lines(width);
    let most = (area.height as usize / 3).clamp(1, 10);
    let first = (line + 1).saturating_sub(most);
    let lines = all.into_iter().enumerate().skip(first).take(most).map(|(i, l)| {
        Line::from(vec![
            Span::styled(if i == 0 { "> " } else { "  " }, fg(Color::Cyan)),
            Span::raw(l),
        ])
    });
    let title = match app.to {
        Some(t) => format!(" to the worker of T{t} (Esc: to sippy) "),
        None => String::new(),
    };
    Bottom { title, style: DIM, lines: lines.collect(), cursor: Some((line - first, column + 2)) }
}

fn question(app: &App, asking: &Asking, area: Rect) -> Bottom {
    let width = (area.width as usize).saturating_sub(2);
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
                if !h.allow.is_empty() {
                    add("Commands workers may run WITHOUT asking:", fg(Color::Yellow));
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
    // A long command must not hide its end: say how much is missing.
    let most = (area.height as usize).saturating_sub(8).max(1);
    if lines.len() > most {
        let hidden = lines.len() - most;
        lines.truncate(most);
        lines.push(Line::styled(
            format!("… {hidden} MORE LINES NOT SHOWN. Make the window larger, or answer n."),
            fg(Color::Red),
        ));
    }
    lines.push(Line::styled(choices, DIM));
    let reply = app.reply.chars().rev().take(width.saturating_sub(4)).collect::<Vec<_>>();
    let reply: String = reply.into_iter().rev().collect();
    let column = 2 + Span::raw(&reply).width();
    let cursor = Some((lines.len(), column));
    lines.push(Line::from(vec![Span::styled("> ", fg(Color::Yellow)), Span::raw(reply)]));
    Bottom { title, style: fg(Color::Yellow), lines, cursor }
}

fn list(all: &[String]) -> String {
    all.iter().map(|c| format!("  {c}\n")).collect()
}

fn footer(f: &mut Frame, app: &App, area: Rect) {
    if app.offline {
        let t = "The connection to sippy ended. Enter connects again, Ctrl+C twice closes.";
        f.render_widget(Line::styled(t, fg(Color::Red)), area);
        return;
    }
    if let Some(n) = &app.notice {
        f.render_widget(Line::styled(n.replace('\n', " "), fg(Color::Yellow)), area);
        return;
    }
    let quota = |q: &Quota| {
        let reset = q.resets_at.map(|t| t.saturating_sub(now())).filter(|t| *t > 0);
        let reset = reset.map(|t| format!(", resets in {}", span(t))).unwrap_or_default();
        match q.percent {
            _ if q.blocked => Some(format!("{} {} limit reached{reset}", q.agent, q.window)),
            Some(p) => Some(format!("{} {} {p:.0}%{reset}", q.agent, q.window)),
            None => None,
        }
    };
    let left: Vec<_> = app.quotas.iter().filter_map(quota).collect();
    f.render_widget(Line::styled(left.join(" · "), DIM), area);
    let hint = if app.aside && !app.approvals.is_empty() {
        Line::styled("Tab: a question waits for you", fg(Color::Yellow))
    } else {
        Line::styled("/help", DIM)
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
