//! Who may use sippy from outside. One private folder; agents cannot read it.

use crate::code;
use anyhow::{Context, Result, bail, ensure};
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const PAIRING: u64 = 600;
const TRIES: u32 = 5;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub bind: std::net::Ipv4Addr,
    pub port: u16,
    /// Should run: at login too, if autostart is on.
    pub on: bool,
    secret: Vec<u8>,
    /// The last code that was used.
    last: u64,
    pub devices: Vec<Device>,
    pairing: Option<Pairing>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub name: String,
    pub added: u64,
    hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Pairing {
    hash: String,
    until: u64,
    tries: u32,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The folder with [`State`], the certificate and its key.
#[derive(Debug, Clone)]
pub struct Safe(pub PathBuf);

impl Safe {
    pub fn exists(&self) -> bool {
        self.0.join("state.json").exists()
    }

    /// Makes a new secret. Phones that were paired before are forgotten.
    pub fn create(&self, bind: std::net::Ipv4Addr, port: u16) -> Result<()> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.0)?;
        let state = State {
            bind,
            port,
            on: false,
            secret: code::random::<20>()?.into(),
            last: 0,
            devices: Vec::new(),
            pairing: None,
        };
        self.write("state.json", &serde_json::to_vec(&state)?)?;
        self.certificate()
    }

    pub fn remove(&self) -> Result<()> {
        for f in ["state.json", "cert.der", "key.der", "lock"] {
            match fs::remove_file(self.0.join(f)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    fn certificate(&self) -> Result<()> {
        let mut p = rcgen::CertificateParams::new(vec![local_name(), "localhost".into()])?;
        // iPhones want this usage to be named, and at most 825 days.
        p.extended_key_usages.push(rcgen::ExtendedKeyUsagePurpose::ServerAuth);
        let year = first_year(now());
        p.not_before = rcgen::date_time_ymd(year, 1, 1);
        p.not_after = rcgen::date_time_ymd(year + 2, 1, 1);
        p.distinguished_name.push(rcgen::DnType::CommonName, "sippy");
        let key = rcgen::KeyPair::generate()?;
        let cert = p.self_signed(&key)?;
        self.write("key.der", &key.serialize_der())?;
        self.write("cert.der", cert.der())
    }

    /// The certificate and its key. Makes new ones in the last year of the old.
    pub fn tls(&self) -> Result<(Vec<u8>, Vec<u8>)> {
        let file = self.0.join("cert.der");
        let age = fs::metadata(&file)?.modified()?.elapsed().unwrap_or_default();
        if age.as_secs() > 360 * 86400 {
            self.certificate()?;
        }
        Ok((fs::read(file)?, fs::read(self.0.join("key.der"))?))
    }

    /// Whole or not at all, and for this user only.
    fn write(&self, name: &str, bytes: &[u8]) -> Result<()> {
        let new = self.0.join(format!("{name}.new"));
        let mut f = fs::OpenOptions::new();
        let mut f = f.write(true).create(true).truncate(true).mode(0o600).open(&new)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(fs::rename(new, self.0.join(name))?)
    }

    pub fn read(&self) -> Result<State> {
        let s = fs::read(self.0.join("state.json")).context("not set up yet; run: sippy remote")?;
        serde_json::from_slice(&s)
            .context("the settings for phones are damaged; run: sippy remote reset")
    }

    /// Changes the state. The server and the command line may both do that.
    pub fn update<T>(&self, change: impl FnOnce(&mut State) -> T) -> Result<T> {
        let lock = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.0.join("lock"))?;
        let _lock = Flock::lock(lock, FlockArg::LockExclusive).map_err(|e| e.1)?;
        let mut s = self.read()?;
        let before = s.clone();
        let result = change(&mut s);
        if s != before {
            self.write("state.json", &serde_json::to_vec(&s)?)?;
        }
        Ok(result)
    }

    /// Allows one new phone for ten minutes. Returns the secret part of the address.
    pub fn new_pairing(&self) -> Result<String> {
        let token = code::token()?;
        let p = Pairing { hash: code::hash(&token), until: now() + PAIRING, tries: 0 };
        self.update(|s| s.pairing = Some(p))?;
        Ok(token)
    }

    /// Needs the address from the laptop's screen and a code. Returns the device's token.
    pub fn pair(&self, token: &str, given: &str, name: &str) -> Result<String> {
        let device = code::token()?;
        let hash = code::hash(&device);
        self.update(|s| {
            let Some(p) = &mut s.pairing else {
                bail!("this pairing address was used or replaced")
            };
            ensure!(
                code::same(&p.hash, &code::hash(token)),
                "this pairing address was used or replaced"
            );
            if p.until < now() || p.tries >= TRIES {
                s.pairing = None;
                bail!("this pairing address is no longer valid; run `sippy remote` again");
            }
            p.tries += 1;
            s.use_code(given)?;
            s.pairing = None;
            s.devices.push(Device { name: sippy_core::one_line(name, 40), added: now(), hash });
            Ok(())
        })??;
        Ok(device)
    }

    pub fn use_code(&self, given: &str) -> Result<()> {
        self.update(|s| s.use_code(given))?
    }
}

impl Device {
    pub fn is(&self, hash: &str) -> bool {
        code::same(&self.hash, hash)
    }
}

impl State {
    fn use_code(&mut self, given: &str) -> Result<()> {
        let step = code::check(&self.secret, given, now(), self.last);
        self.last = step.context("wrong code, or used already; wait for the next one")?;
        Ok(())
    }

    pub fn device(&self, token: &str) -> Option<&Device> {
        let hash = code::hash(token);
        self.devices.iter().find(|d| code::same(&d.hash, &hash))
    }

    /// What the QR code for the authenticator app says.
    pub fn otpauth(&self) -> String {
        let secret = code::base32(&self.secret);
        format!("otpauth://totp/sippy:{}?secret={secret}&issuer=sippy", host_name())
    }

    /// For tests: what the phone would show.
    pub fn code_at(&self, time: u64) -> String {
        code::code(&self.secret, time / code::STEP)
    }
}

/// The year a new certificate is valid from.
fn first_year(now: u64) -> i32 {
    // Two days back: an average year runs up to a day ahead of the calendar, and a certificate
    // from tomorrow is not valid.
    1970 + (now.saturating_sub(2 * 86400) / 31_556_952) as i32
}

pub fn host_name() -> String {
    let name = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let name: String =
        name.trim().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    if name.is_empty() { "localhost".into() } else { name }
}

/// The name under which phones find this computer (mDNS).
pub fn local_name() -> String {
    format!("{}.local", host_name())
}

pub fn safe(data: &Path) -> Safe {
    Safe(data.join("remote"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iphones_get_the_certificate_they_want() {
        let dir = std::env::temp_dir().join(format!("sippy-cert-{}", std::process::id()));
        let safe = Safe(dir.clone());
        safe.create(std::net::Ipv4Addr::LOCALHOST, 1).unwrap();
        let cert = safe.tls().unwrap().0;
        fs::remove_dir_all(dir).unwrap();
        // The number of "serverAuth" (1.3.6.1.5.5.7.3.1).
        let server = [0x2b, 6, 1, 5, 5, 7, 3, 1];
        assert!(cert.windows(8).any(|w| w == server));
        // 31 December 2026 at 20:00 UTC and 1 January 2027 at 12:00.
        assert_eq!(first_year(1_798_747_200), 2026);
        assert!(first_year(1_798_804_800) <= 2027);
    }
}
