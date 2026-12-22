//! `sippy autostart`: starts sippy when the user logs in. Only files of this user are
//! written, and only after a yes.

use crate::remote::agree;
use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    path::PathBuf,
    process::{Command, ExitCode},
};

const MARK: &str = "# Written by `sippy autostart`. `sippy autostart off` removes it.\n";
const UNITS: [(&str, &str, &str); 2] = [
    ("sippy.service", "sippy daemon", "daemon --stay"),
    ("sippy-remote.service", "sippy page for phones (only if switched on)", "remote serve"),
];

fn folder() -> Result<PathBuf> {
    let config = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|d| d.is_absolute());
    let config = match config {
        Some(d) => d,
        None => PathBuf::from(env::var_os("HOME").context("HOME is not set")?).join(".config"),
    };
    Ok(config.join("systemd/user"))
}

/// One word for systemd, whatever is in it.
fn quote(t: &str) -> String {
    let t = t.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%");
    format!("\"{t}\"")
}

fn unit(about: &str, args: &str, exe: &str, path: &str) -> String {
    // The page may have started the daemon; closing the page must not end that.
    let kill = if args.starts_with("daemon") { "mixed" } else { "process" };
    format!(
        "{MARK}[Unit]\nDescription={about}\nStartLimitIntervalSec=300\nStartLimitBurst=5\n\n\
         [Service]\nExecStart={} {args}\nEnvironment={}\nKillMode={kill}\nTimeoutStopSec=20\n\
         Restart=on-failure\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n",
        quote(exe),
        quote(&format!("PATH={path}"))
    )
}

fn systemctl(args: &[&str]) -> Result<()> {
    let s = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .context("cannot start systemctl")?;
    ensure!(s.success(), "systemctl --user {} failed", args.join(" "));
    Ok(())
}

pub fn run(what: Option<String>) -> Result<ExitCode> {
    let dir = folder()?;
    let files = UNITS.map(|u| dir.join(u.0));
    for f in &files {
        let foreign = fs::read(f).is_ok_and(|t| !t.starts_with(MARK.as_bytes()));
        ensure!(!foreign, "{} was not written by sippy; move it away first", f.display());
    }
    let on = files.iter().any(|f| f.exists());
    match what.as_deref() {
        None => {
            println!(
                "Autostart is {}. Change it with: sippy autostart {}",
                if on { "on" } else { "off" },
                if on { "off" } else { "on" }
            );
        }
        Some("on") => {
            let exe = env::current_exe()?;
            let exe = exe.to_str().context("the path of sippy is not UTF-8")?;
            if exe.contains("/target/") {
                bail!(
                    "this sippy is in a build folder and can disappear; copy it to ~/.local/bin first and run that one"
                );
            }
            ensure!(!exe.contains(['$', '\n']), "systemd cannot start a program at {exe}");
            let path = env::var("PATH").context("PATH is not set")?;
            // Folders that only exist for one Claude Code session.
            let path: Vec<_> = path
                .split(':')
                .filter(|p| p.starts_with('/') && !p.contains("/.claude/"))
                .collect();
            println!(
                "sippy will start when you log in. It writes two files for your user, no system files:\n"
            );
            for f in &files {
                println!("  {}", f.display());
            }
            println!(
                "\nand runs: systemctl --user enable --now sippy.service sippy-remote.service"
            );
            println!("Tasks do not go on by themselves; that would use your plan without you.\n");
            if !agree("Do it?")? {
                println!("Nothing changed.");
                return Ok(ExitCode::SUCCESS);
            }
            fs::create_dir_all(&dir)?;
            let before = files.each_ref().map(|f| fs::read(f).ok());
            for (f, (_, about, args)) in files.iter().zip(UNITS) {
                fs::write(f, unit(about, args, exe, &path.join(":")))?;
            }
            let done = systemctl(&["daemon-reload"])
                .and_then(|()| systemctl(&["enable", "--now", UNITS[0].0, UNITS[1].0]));
            if done.is_err() {
                if !on {
                    let _ = systemctl(&["disable", "--now", UNITS[0].0, UNITS[1].0]);
                }
                for (f, old) in files.iter().zip(before) {
                    match old {
                        Some(old) => fs::write(f, old)?,
                        None => fs::remove_file(f)?,
                    }
                }
                let _ = systemctl(&["daemon-reload"]);
                return done.context("autostart stays as it was").map(|()| ExitCode::FAILURE);
            }
            println!(
                "Autostart is on: sippy starts when you log in after switching the computer on."
            );
        }
        Some("off") => {
            if !on {
                println!("Autostart is off already.");
            } else if agree("Stop starting sippy at login and remove the two files?")? {
                // Without its files nothing starts at login, whatever systemctl says.
                let _ = systemctl(&["disable", UNITS[0].0, UNITS[1].0]);
                let links = UNITS.map(|u| dir.join("default.target.wants").join(u.0));
                for f in files.iter().chain(&links).filter(|f| f.symlink_metadata().is_ok()) {
                    fs::remove_file(f)?;
                }
                let _ = systemctl(&["daemon-reload"]);
                println!("Autostart is off. What runs now goes on until `sippy stop`.");
            } else {
                println!("Nothing changed.");
            }
        }
        Some(other) => bail!("unknown: sippy autostart {other} (use on or off)"),
    }
    Ok(ExitCode::SUCCESS)
}
