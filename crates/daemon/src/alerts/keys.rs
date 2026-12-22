//! The bot's token and the app password: in one private folder, closed to agents and checks.

use crate::paths::private_dir;
use anyhow::{Context, Result, anyhow};
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use std::{
    fmt, fs,
    io::{ErrorKind, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const FILES: [&str; 3] = ["state.json", "state.json.new", "lock"];

/// Cannot be printed by accident.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(secret)")
    }
}

impl Secret {
    /// A bot's token, such as `110201543:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw`. It becomes a
    /// part of an address, so nothing else may be in it.
    pub fn token(text: &str) -> Option<Self> {
        let (id, key) = text.trim().split_once(':')?;
        let good = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        let id_good = (5..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
        let key_good = (30..=100).contains(&key.len()) && key.bytes().all(good);
        (id_good && key_good).then(|| Self(format!("{id}:{key}")))
    }

    /// Google shows its 16 letters in groups of four.
    pub fn app_password(text: &str) -> Option<Self> {
        let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        (text.len() == 16 && text.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(Self(text))
    }

    pub(super) fn get(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub on: bool,
    pub telegram: Option<Telegram>,
    pub email: Option<Email>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Telegram {
    pub token: Secret,
    /// The bot's user name.
    pub bot: String,
    /// The only chat it writes to.
    pub chat: i64,
    /// Telegram said no. Not used again before a new set-up or a test that works.
    pub refused: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Email {
    /// Sender and receiver.
    pub address: String,
    pub password: Secret,
    pub refused: bool,
}

/// Whether this can stand in a mail header and in curl's `user` as it is.
pub fn good_address(a: &str) -> bool {
    let good = |b: u8| b.is_ascii_alphanumeric() || b"._%+-".contains(&b);
    a.len() < 100
        && a.split_once('@').is_some_and(|(name, host)| {
            !name.is_empty()
                && name.bytes().all(good)
                && host.contains('.')
                && host.split('.').all(|p| !p.is_empty())
                && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        })
}

/// The folder with the [`Settings`].
#[derive(Debug, Clone)]
pub struct Keys(PathBuf);

impl Keys {
    pub fn new(data: &Path) -> Self {
        Self(data.join("alerts"))
    }

    pub fn read(&self) -> Result<Settings> {
        match fs::read(self.0.join(FILES[0])) {
            // Without the parser's own words: they can repeat a piece of the file.
            Ok(s) => serde_json::from_slice(&s).map_err(|_| {
                anyhow!("the settings for alerts are damaged; run: sippy alerts reset")
            }),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(e).context("cannot read the settings for alerts"),
        }
    }

    /// Whether there is any way to send something.
    pub fn ready(&self) -> bool {
        self.read().is_ok_and(|s| {
            s.on && (s.telegram.is_some_and(|t| !t.refused) || s.email.is_some_and(|e| !e.refused))
        })
    }

    /// Changes the settings: whole or not at all, and for this user only.
    pub fn update(&self, change: impl FnOnce(&mut Settings)) -> Result<()> {
        private_dir(&self.0)?;
        let [file, new, lock] = FILES.map(|f| self.0.join(f));
        let mut open = fs::OpenOptions::new();
        open.create(true).write(true).mode(0o600);
        // The daemon and the command line may both come here.
        let _lock = Flock::lock(open.open(lock)?, FlockArg::LockExclusive).map_err(|e| e.1)?;
        let mut s = self.read()?;
        change(&mut s);
        let mut f = open.truncate(true).open(&new)?;
        f.write_all(&serde_json::to_vec(&s)?)?;
        f.sync_all()?;
        Ok(fs::rename(new, file)?)
    }

    pub fn remove(&self) -> Result<()> {
        for f in FILES {
            match fs::remove_file(self.0.join(f)) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const TOKEN: &str = "110201543:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw";

    #[test]
    fn only_real_secrets_and_addresses_are_taken() {
        assert_eq!(Secret::token(&format!(" {TOKEN}\n")).unwrap().get(), TOKEN);
        let evil = [TOKEN.replace("AAH", "A/H"), format!("{TOKEN}\"\nx"), format!("1{TOKEN}?x")];
        for bad in ["", "x", "110201543:short"].into_iter().chain(evil.iter().map(|e| &**e)) {
            assert!(Secret::token(bad).is_none(), "{bad}");
        }
        assert_eq!(Secret::app_password("abcd efgh\u{a0}ijkl mnop").unwrap().get().len(), 16);
        assert!(Secret::app_password("my usual password!").is_none());
        assert!(good_address("a.b+c@example.org"));
        for bad in ["a", "a@b", "@b.c", "a@b..c", "a:b@c.d", "a@b.c>\r\nBcc: x", "a b@c.d"] {
            assert!(!good_address(bad), "{bad}");
        }
    }

    #[test]
    fn kept_private_and_never_shown() {
        let dir = std::env::temp_dir().join(format!("sippy-keys-{}", std::process::id()));
        let keys = Keys::new(&dir);
        assert!(!keys.ready() && keys.read().unwrap() == Settings::default());
        let t = Telegram {
            token: Secret::token(TOKEN).unwrap(),
            bot: "x_bot".into(),
            chat: 5,
            refused: false,
        };
        assert!(!format!("{t:?}").contains("AAH"));
        keys.update(|s| *s = Settings { on: true, telegram: Some(t), email: None }).unwrap();
        assert!(keys.ready());
        let mode = |p: &str| {
            fs::metadata(dir.join("alerts").join(p)).unwrap().permissions().mode() & 0o777
        };
        assert_eq!((mode(""), mode("state.json"), mode("lock")), (0o700, 0o600, 0o600));
        keys.update(|s| s.telegram.as_mut().unwrap().refused = true).unwrap();
        assert!(!keys.ready());
        // The secret in the wrong place of a damaged file.
        fs::write(dir.join("alerts/state.json"), format!("{{\"on\":\"{TOKEN}\"}}")).unwrap();
        let e = format!("{:#}", keys.read().unwrap_err());
        assert!(e.contains("damaged") && !e.contains("AAH"), "{e}");
        keys.remove().unwrap();
        assert_eq!(fs::read_dir(dir.join("alerts")).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }
}
