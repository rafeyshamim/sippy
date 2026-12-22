//! The terminal interface. It only shows what the daemon knows; closing it stops nothing.

mod app;
mod input;
#[cfg(test)]
mod tests;
mod text;
mod view;

use anyhow::{Context, Result};
use app::{App, External};
use crossterm::{
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        EventStream,
    },
    execute,
};
use futures_util::StreamExt;
use ratatui::DefaultTerminal;
use sippy_core::proto::{Reply, Request};
use std::{
    io::{Write, stdout},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixStream, unix::OwnedWriteHalf},
    signal::unix::{SignalKind, signal},
    sync::mpsc,
};

/// Raw mode, the second screen, mouse and paste. Undone when dropped, also in a panic.
struct Screen(DefaultTerminal);

impl Screen {
    fn open() -> Result<Self> {
        let t = ratatui::try_init().context("cannot use this terminal")?;
        let screen = Self(t);
        execute!(stdout(), EnableMouseCapture, EnableBracketedPaste)?;
        Ok(screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(stdout(), DisableMouseCapture, DisableBracketedPaste);
        ratatui::restore();
    }
}

struct Link {
    w: OwnedWriteHalf,
    rx: mpsc::Receiver<Reply>,
}

impl Link {
    async fn open(stream: UnixStream, hello: &Request) -> Result<Self> {
        let (r, w) = stream.into_split();
        let (tx, rx) = mpsc::channel(256);
        tokio::task::spawn_local(async move {
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                // Something newer than this program is skipped.
                if let Ok(reply) = serde_json::from_str(&l)
                    && tx.send(reply).await.is_err()
                {
                    return;
                }
            }
        });
        let mut link = Self { w, rx };
        link.send(hello).await?;
        Ok(link)
    }

    async fn send(&mut self, r: &Request) -> Result<()> {
        let mut line = serde_json::to_string(r)?;
        line.push('\n');
        Ok(self.w.write_all(line.as_bytes()).await?)
    }
}

/// `connect` is called at the start and when the user wants to connect again.
pub async fn run(connect: impl AsyncFn() -> Result<UnixStream>, hello: Request) -> Result<()> {
    let mut link = Link::open(connect().await?, &hello).await?;
    // The first answer decides whether there is anything to show.
    let mut app = App::default();
    match link.rx.recv().await {
        Some(Reply::Error { text }) => anyhow::bail!("{text}"),
        Some(r) => app.apply(r),
        None => anyhow::bail!("the daemon ended"),
    }
    let mut term = signal(SignalKind::terminate())?;
    let mut hup = signal(SignalKind::hangup())?;
    // While Claude Code runs in this terminal, Ctrl+C is meant for it.
    let mut int = signal(SignalKind::interrupt())?;

    let mut screen = Screen::open()?;
    let mut keys = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(120));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        screen.0.draw(|f| view::draw(f, &mut app))?;
        if std::mem::take(&mut app.bell) {
            stdout().write_all(b"\x07")?;
            stdout().flush()?;
        }
        tokio::select! {
            e = keys.next() => match e {
                Some(e) => {
                    app.event(e?);
                    // A paste without brackets or a fast wheel: many events, one drawing.
                    while let Ok(Some(e)) = tokio::time::timeout(Duration::ZERO, keys.next()).await {
                        app.event(e?);
                    }
                }
                None => return Ok(()),
            },
            r = link.rx.recv(), if !app.offline => match r {
                Some(r) => {
                    app.apply(r);
                    while let Ok(r) = link.rx.try_recv() {
                        app.apply(r);
                    }
                }
                None => app.offline = true,
            },
            _ = tick.tick(), if app.animated() && !app.offline => app.frame += 1,
            _ = term.recv() => return Ok(()),
            _ = hup.recv() => return Ok(()),
            _ = int.recv() => {}
        }
        for r in std::mem::take(&mut app.out) {
            if link.send(&r).await.is_err() {
                app.offline = true;
            }
        }
        if app.quit {
            return Ok(());
        }
        if std::mem::take(&mut app.reconnect) {
            match async { Link::open(connect().await?, &hello).await }.await {
                Ok(l) => {
                    link = l;
                    app.offline = false;
                }
                Err(e) => app.notice = Some(format!("{e:#}")),
            }
        }
        if let Some(x) = app.external.take() {
            // The key reader would steal keys from the other program.
            drop(keys);
            drop(screen);
            let task = x.task;
            if let Err(e) = external(x, &mut app, &mut link, &mut int).await {
                app.notice = Some(format!("{e:#}"));
            }
            screen = Screen::open()?;
            keys = EventStream::new();
            let _ = link.send(&Request::Release { task }).await;
        }
    }
}

async fn external(
    x: External,
    app: &mut App,
    link: &mut Link,
    int: &mut tokio::signal::unix::Signal,
) -> Result<()> {
    let mut c = tokio::process::Command::new(&x.program);
    c.args(&x.args).current_dir(&x.cwd);
    c.env_remove("CLAUDECODE").env_remove("CLAUDE_CODE_ENTRYPOINT");
    let mut child = c.spawn().with_context(|| format!("cannot start {}", x.program.display()))?;
    loop {
        tokio::select! {
            s = child.wait() => {
                let s = s?;
                anyhow::ensure!(s.success(), "{} ended with an error ({s})", x.program.display());
                return Ok(());
            }
            // Keep reading, or the daemon takes us for dead and gives the session away.
            r = link.rx.recv(), if !app.offline => match r {
                Some(r) => app.apply(r),
                None => app.offline = true,
            },
            _ = int.recv() => {}
        }
    }
}
