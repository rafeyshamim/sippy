//! `sippy alerts`: where sippy writes to you when something waits and nobody is looking.
//!
//! The token and the password are only typed into the terminal. What was typed in a wrong
//! place is not repeated, because it could be one of them.

use crate::remote::agree;
use anyhow::{Context, Result, bail, ensure};
use lexopt::prelude::*;
use nix::sys::termios::{LocalFlags, SetArg, Termios, tcgetattr, tcsetattr};
use serde_json::json;
use sippy_core::one_line;
use sippy_daemon::{
    Paths,
    alerts::{self, Email, Failure, Keys, Secret, Telegram, good_address},
};
use std::{
    fs,
    io::{BufRead, IsTerminal, Read, Write, stdin, stdout},
    process::ExitCode,
    time::{Duration, Instant},
};
use tokio::signal::unix::{Signal, SignalKind, signal};

const WORDS: &str = "use telegram, email, test, status, on, off or reset";
const HELLO: &str = "sippy can write to you here now.";

pub async fn run(mut args: lexopt::Parser) -> Result<ExitCode> {
    let word = match args.next() {
        Ok(None) => String::new(),
        Ok(Some(Value(v))) => v.string().unwrap_or_else(|_| "?".into()),
        _ => "?".into(),
    };
    if !matches!(args.next(), Ok(None)) {
        bail!(
            "sippy alerts takes one word ({WORDS}). A token or a password never belongs there: \
             other programs can see it. sippy asks for it"
        );
    }
    let keys = Keys::new(&Paths::from_env()?.data);
    match &*word {
        "" | "status" => status(&keys)?,
        "telegram" => telegram(&keys).await?,
        "email" => email(&keys).await?,
        "test" => return test(&keys).await,
        "on" => {
            let s = keys.read()?;
            ensure!(s.telegram.is_some() || s.email.is_some(), "run first: sippy alerts telegram");
            keys.update(|s| s.on = true)?;
            println!("Alerts are on.");
        }
        "off" => {
            if keys.read()?.on {
                keys.update(|s| s.on = false)?;
            }
            println!("Alerts are off. The settings are kept; `sippy alerts reset` deletes them.");
        }
        "reset" => {
            if agree("Delete the bot's token and the app password from this computer?")? {
                keys.remove()?;
                println!(
                    "Deleted. The bot itself goes with /deletebot at @BotFather, the app password at\n\
                     https://myaccount.google.com/apppasswords"
                );
            } else {
                println!("Nothing changed.");
            }
        }
        _ => bail!("sippy alerts does not know this word ({WORDS})"),
    }
    Ok(ExitCode::SUCCESS)
}

fn status(keys: &Keys) -> Result<()> {
    let s = keys.read()?;
    if s.telegram.is_none() && s.email.is_none() {
        println!(
            "Alerts are not set up. sippy can write to you when something waits and nobody is looking:\n\n  \
             sippy alerts telegram   through a Telegram bot of your own, free\n  \
             sippy alerts email      through your own Gmail account, free; also if Telegram fails"
        );
        return Ok(());
    }
    println!("Alerts are {}.", if s.on { "on" } else { "off" });
    let state = |refused: bool, what: &str| match refused {
        true => format!(" DOES NOT WORK, set it up again: sippy alerts {what}"),
        false => String::new(),
    };
    if let Some(t) = &s.telegram {
        println!("  Telegram  @{}{}", t.bot, state(t.refused, "telegram"));
    }
    if let Some(e) = &s.email {
        let when = if s.telegram.is_some() { " (if Telegram fails)" } else { "" };
        println!("  Email     {}{when}{}", e.address, state(e.refused, "email"));
    }
    if alerts::curl().is_none() {
        println!("  curl is missing; nothing can be sent without it");
    }
    println!("Change it with: sippy alerts telegram, email, test, on, off or reset");
    Ok(())
}

/// The echo of the terminal, off until this is dropped.
struct Hidden(Termios);

impl Hidden {
    fn new() -> Result<Self> {
        let old = tcgetattr(stdin()).context("cannot switch off the echo of this terminal")?;
        let mut new = old.clone();
        new.local_flags.remove(LocalFlags::ECHO);
        tcsetattr(stdin(), SetArg::TCSAFLUSH, &new)?;
        Ok(Self(old))
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        // The rest of a paste with several lines is thrown away and never shown.
        let _ = tcsetattr(stdin(), SetArg::TCSAFLUSH, &self.0);
    }
}

/// Ctrl+C must not leave the terminal without its echo.
async fn or_stop<T>(int: &mut Signal, f: impl Future<Output = T>) -> Result<T> {
    tokio::select! {
        t = f => Ok(t),
        _ = int.recv() => {
            println!();
            bail!("stopped; nothing changed")
        }
    }
}

async fn ask(int: &mut Signal, question: &str, secret: bool) -> Result<String> {
    let hidden = secret.then(Hidden::new).transpose()?;
    print!("{question}");
    stdout().flush()?;
    let read = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        stdin().lock().read_line(&mut line).map(|_| line)
    });
    let line = or_stop(int, read).await???;
    drop(hidden);
    if secret {
        println!();
    }
    Ok(line.trim().to_owned())
}

fn begin() -> Result<Signal> {
    ensure!(
        stdin().is_terminal() && stdout().is_terminal(),
        "this asks for a secret, so it needs a terminal"
    );
    ensure!(alerts::curl().is_some(), "alerts are sent with curl; install it first");
    Ok(signal(SignalKind::interrupt())?)
}

fn random() -> Result<String> {
    let mut b = [0; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

async fn telegram(keys: &Keys) -> Result<()> {
    let int = &mut begin()?;
    println!(
        "sippy writes to you through a Telegram bot that belongs to you. It is free.\n\n\
         1. In Telegram, open a chat with @BotFather and send: /newbot\n\
         2. He asks for a name (any) and a user name (must end in \"bot\").\n\
         3. He answers with a token such as 110201543:AAHdqTcvCH1v... Copy it and paste it here.\n"
    );
    let text = ask(int, "Token (stays invisible), then Enter: ", true).await?;
    let token = Secret::token(&text).context("this is not a bot's token; nothing changed")?;
    let me = or_stop(int, alerts::telegram(&token, "getMe", &json!({}), 0)).await?;
    let me = me.map_err(|e| anyhow::anyhow!("{e}; nothing changed"))?;
    let bot = me["username"].as_str().unwrap_or_default().to_owned();
    let good = |c: char| c.is_ascii_alphanumeric() || c == '_';
    ensure!(!bot.is_empty() && bot.chars().all(good), "unexpected answer from Telegram");

    let code = random()?;
    let link = format!("https://t.me/{bot}?start={code}");
    println!(
        "Found @{bot}. Now scan this with your phone, or open the link there, and press START:\n\n\
         {}\n   {link}\n\n\
         Whoever opens it first gets the alerts, so show it to nobody. sippy waits ten minutes;\n\
         Ctrl+C ends the waiting.",
        sippy_remote::qr(&link)?
    );
    let chat = or_stop(int, find_chat(&token, &format!("/start {code}"))).await??;
    let t = Telegram { token, bot, chat, refused: false };
    let sent = or_stop(int, alerts::message(&t, HELLO)).await?;
    sent.map_err(|e| anyhow::anyhow!("the test message failed: {e}; nothing changed"))?;
    keys.update(|s| (s.on, s.telegram) = (true, Some(t)))?;
    println!("\nDone: the bot has just written to you. Alerts are on.");
    Ok(())
}

/// Anybody can write to a bot. Only the chat that sends our code is the user's.
async fn find_chat(token: &Secret, want: &str) -> Result<i64> {
    let end = Instant::now() + Duration::from_secs(600);
    let mut offset = 0;
    while Instant::now() < end {
        let args =
            json!({"offset": offset, "timeout": 25, "limit": 20, "allowed_updates": ["message"]});
        let all = match alerts::telegram(token, "getUpdates", &args, 25).await {
            Ok(v) => v,
            Err(Failure::Refused(why)) => bail!("{why}; make a new bot with /newbot"),
            Err(_) => {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        for u in all.as_array().into_iter().flatten() {
            offset = offset.max(u["update_id"].as_i64().unwrap_or(0) + 1);
            let (m, chat) = (&u["message"], &u["message"]["chat"]);
            if m["text"] == want
                && chat["type"] == "private"
                && let Some(id) = chat["id"].as_i64()
            {
                return Ok(id);
            }
        }
    }
    bail!("nobody pressed START; nothing changed")
}

async fn email(keys: &Keys) -> Result<()> {
    let int = &mut begin()?;
    println!(
        "sippy sends mail through your own Gmail account, from you to you. It is free.\n\n\
         1. Google wants 2-step verification for this: https://myaccount.google.com/security\n\
         2. Open https://myaccount.google.com/apppasswords, enter the name \"sippy\", press Create.\n\
         3. Google shows 16 letters. That is the app password; your normal one does not work.\n"
    );
    let address = ask(int, "Your Gmail address: ", false).await?;
    ensure!(good_address(&address), "this is not a mail address; nothing changed");
    let text = ask(int, "App password (stays invisible), then Enter: ", true).await?;
    let password =
        Secret::app_password(&text).context("an app password has 16 letters; nothing changed")?;
    let e = Email { address, password, refused: false };
    let sent = or_stop(int, alerts::mail(&e, "sippy: test", HELLO)).await?;
    sent.map_err(|e| anyhow::anyhow!("the test mail failed: {e}; nothing changed"))?;
    let to = e.address.clone();
    keys.update(|s| (s.on, s.email) = (true, Some(e)))?;
    println!("Done: a test mail is on its way to {to}. Alerts are on.");
    Ok(())
}

/// Both ways, although sippy itself takes the mail only when Telegram fails.
async fn test(keys: &Keys) -> Result<ExitCode> {
    let s = keys.read()?;
    ensure!(s.telegram.is_some() || s.email.is_some(), "run first: sippy alerts telegram");
    let mut good = true;
    let mut show = |name: &str, r: &Result<(), Failure>| {
        good &= r.is_ok();
        let text = r.as_ref().map_or_else(ToString::to_string, |()| "sent".into());
        println!("{} {name:<9} {}", if r.is_ok() { "✓" } else { "✗" }, one_line(&text, 200));
    };
    if let Some(t) = &s.telegram {
        let r = alerts::message(t, "Test: sippy can write to you.").await;
        show("Telegram", &r);
        if r.is_ok() && t.refused {
            keys.update(|s| s.telegram.iter_mut().for_each(|t| t.refused = false))?;
        }
    }
    if let Some(e) = &s.email {
        let r = alerts::mail(e, "sippy: test", "Test: sippy can write to you.").await;
        show("Email", &r);
        if r.is_ok() && e.refused {
            keys.update(|s| s.email.iter_mut().for_each(|e| e.refused = false))?;
        }
    }
    if !s.on {
        println!("Alerts are switched off; `sippy alerts on` switches them on.");
    }
    Ok(if good { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}
