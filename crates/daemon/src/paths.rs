use anyhow::{Context, Result, ensure};
use std::{
    env, fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct Paths {
    /// Sockets. Gone after a reboot.
    pub runtime: PathBuf,
    /// The database and the worktrees.
    pub data: PathBuf,
    /// Build output that may be deleted at any time.
    pub cache: PathBuf,
    pub config: PathBuf,
}

impl Paths {
    pub fn from_env() -> Result<Self> {
        let home = PathBuf::from(env::var_os("HOME").context("HOME is not set")?);
        let dir = |var: &str, fallback: PathBuf| {
            let dir = env::var_os(var).map(PathBuf::from).filter(|d| d.is_absolute());
            dir.unwrap_or(fallback).join("sippy")
        };
        let runtime = match env::var_os("XDG_RUNTIME_DIR") {
            Some(d) => PathBuf::from(d).join("sippy"),
            None => env::temp_dir().join(format!("sippy-{}", nix::unistd::getuid())),
        };
        Ok(Self {
            runtime,
            data: dir("XDG_DATA_HOME", home.join(".local/share")),
            cache: dir("XDG_CACHE_HOME", home.join(".cache")),
            config: dir("XDG_CONFIG_HOME", home.join(".config")),
        })
    }

    pub fn socket(&self) -> PathBuf {
        self.runtime.join("daemon.sock")
    }

    pub fn log(&self) -> PathBuf {
        self.data.join("daemon.log")
    }
}

/// Creates a folder only this user can use. `/tmp` is shared, so somebody else may have
/// put something there under our name.
pub fn private_dir(dir: &Path) -> Result<()> {
    let made = fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
    made.with_context(|| format!("cannot create {}", dir.display()))?;
    let m = fs::symlink_metadata(dir)?;
    ensure!(
        m.is_dir() && m.uid() == nix::unistd::getuid().as_raw() && m.mode() & 0o077 == 0,
        "{} must be a folder that only you can use (chmod 700)",
        dir.display()
    );
    Ok(())
}
