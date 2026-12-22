//! `sippy remote`: sets up and controls the page for phones.

use anyhow::{Context, Result, bail};
use sippy_daemon::Paths;
use sippy_remote::Safe;
use std::{
    fs,
    io::{BufRead, IsTerminal, Write},
    net::{Ipv4Addr, UdpSocket},
    process::{ExitCode, Stdio},
    time::Duration,
};

const PORT: u16 = 7433;

/// Anything but a clear yes is a no.
pub fn agree(question: &str) -> Result<bool> {
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "yes" | "han" | "haan"))
}

/// This computer's address in the network it is in. Sends nothing.
fn address() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

async fn start(paths: &Paths) -> Result<()> {
    let file = paths.data.join("remote.log");
    let log = fs::File::create(&file)?;
    let mut child = tokio::process::Command::new(std::env::current_exe()?)
        .args(["remote", "serve"])
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()?;
    for _ in 0..200 {
        if sippy_remote::running(paths).is_some() {
            return Ok(());
        }
        if child.try_wait()?.is_some_and(|s| !s.success()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let log = fs::read_to_string(&file).unwrap_or_default();
    bail!("the page did not start: {}", log.lines().last().unwrap_or("no reason given"))
}

pub async fn run(what: Option<String>) -> Result<ExitCode> {
    let paths = Paths::from_env()?;
    let safe = sippy_remote::safe(&paths.data);
    match what.as_deref() {
        None => set_up(&paths, &safe).await,
        Some("serve") => {
            sippy_remote::serve(paths, safe).await?;
            Ok(ExitCode::SUCCESS)
        }
        Some("on") => {
            if !safe.exists() {
                bail!("no phone is set up yet; run: sippy remote");
            }
            safe.update(|s| s.on = true)?;
            start(&paths).await?;
            println!("The page for phones is on: {}", url(&safe.read()?));
            Ok(ExitCode::SUCCESS)
        }
        Some("off") => {
            if safe.exists() {
                safe.update(|s| s.on = false)?;
            }
            sippy_remote::stop(&paths).await?;
            println!("The page for phones is off. Paired phones are remembered.");
            Ok(ExitCode::SUCCESS)
        }
        Some("reset") => {
            if !agree("Forget all paired phones and their codes?")? {
                println!("Nothing changed.");
                return Ok(ExitCode::SUCCESS);
            }
            sippy_remote::stop(&paths).await?;
            safe.remove()?;
            println!("Done. Delete the old sippy entry in the phone's Passwords app.");
            Ok(ExitCode::SUCCESS)
        }
        Some(other) => bail!("unknown: sippy remote {other} (use on, off or reset)"),
    }
}

fn url(s: &sippy_remote::State) -> String {
    format!("https://{}:{}/", sippy_remote::local_name(), s.port)
}

async fn set_up(paths: &Paths, safe: &Safe) -> Result<ExitCode> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("this shows secrets for your phone, so it needs a terminal");
    }
    sippy_daemon::private_dir(&paths.data)?;
    if !safe.exists() {
        println!(
            "sippy will open port {PORT} on this computer for phones in the same network.\n\
             A phone gets in only after it scanned a code from this screen, and then with a fresh\n\
             6-digit code from its Passwords app. Whoever is in can do what you can do in sippy,\n\
             except trusting new projects.\n"
        );
        if !agree("Switch it on?")? {
            println!("Nothing changed.");
            return Ok(ExitCode::SUCCESS);
        }
        safe.create(Ipv4Addr::UNSPECIFIED, PORT)?;
    }
    safe.update(|s| s.on = true)?;
    let state = safe.read()?;
    start(paths).await?;

    // The first phone has no codes yet.
    if state.devices.is_empty() {
        let link = state.otpauth();
        println!(
            "1. Scan this with the iPhone's camera and save it in Passwords:\n\n{}",
            sippy_remote::qr(&link)?
        );
        let key =
            link.split("secret=").nth(1).and_then(|s| s.split('&').next()).unwrap_or_default();
        println!("   Without a camera, enter this key: {key}\n");
        agree("Saved? The next code follows.")?;
        print!("\x1b[2J\x1b[3J\x1b[H");
        println!("2. Now scan this one. It opens the page:\n");
    } else {
        println!("To pair one more phone, scan this. It opens the page:\n");
    }
    let token = safe.new_pairing()?;
    let (name, page) = (sippy_remote::local_name(), format!("{}#{token}", url(&state)));
    println!("{}\n   {page}", sippy_remote::qr(&page)?);
    if let Some(ip) = address() {
        println!("   If the name is not found, use {ip} in place of {name}.");
    }
    println!(
        "\n   Safari warns because this computer made its own certificate. Choose \"Show Details\",\n   \
         then \"visit this website\". Only do that in a network you trust.\n   \
         The address works once, for ten minutes. Ctrl+C ends the waiting, not the page.\n"
    );
    let before = state.devices.len();
    let until = sippy_remote::now() + 600;
    while sippy_remote::now() < until {
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(500)) => {}
            r = tokio::signal::ctrl_c() => {
                r?;
                break;
            }
        }
        let devices = safe.read()?.devices;
        if devices.len() > before {
            let name = &devices.last().context("no device")?.name;
            println!("Paired: {name}. `sippy remote off` switches the page off.");
            println!("The page's address from now on: {}", url(&state));
            break;
        }
    }
    Ok(ExitCode::SUCCESS)
}
