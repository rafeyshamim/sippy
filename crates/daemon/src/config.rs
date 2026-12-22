use anyhow::{Context, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::path::Path;

/// `~/.config/sippy/config.toml`: the user's own choices.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserConfig {
    pub brain_model: String,
    /// `None`: whatever Claude Code uses.
    pub worker_model: Option<String>,
    pub max_workers: usize,
    /// No new worker with less free memory than this.
    pub min_free_gb: f64,
    pub check_minutes: u64,
    /// An agent process without work ends after this time, to free its memory. The
    /// conversation goes on with the next message.
    pub idle_minutes: u64,
    /// Highlights in the terminal: a color name (your theme's version of it) or `#rrggbb`.
    pub accent: String,
    /// sippy writes when nobody reacted for this long. See `sippy alerts`.
    pub alert_after_minutes: f64,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            brain_model: "sonnet".into(),
            worker_model: None,
            max_workers: 1,
            min_free_gb: 3.0,
            check_minutes: 15,
            idle_minutes: 5,
            accent: "#fa2d48".into(),
            alert_after_minutes: 2.0,
        }
    }
}

/// `sippy.toml` in the project. It comes with the repository, so nothing in it counts
/// before the user agreed to exactly this content.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectConfig {
    /// Commands that must succeed before a task counts as good.
    pub checks: Vec<String>,
    /// Commands workers may run without asking: exact, or ending in ` *`.
    pub allow: Vec<String>,
    /// Checks get no network unless this is set.
    pub check_network: bool,
}

fn read<T: DeserializeOwned>(file: &Path) -> Result<Option<T>> {
    match std::fs::read_to_string(file) {
        Ok(s) => {
            let parsed = toml::from_str(&s);
            parsed.map(Some).with_context(|| format!("mistake in {}", file.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", file.display())),
    }
}

pub fn user(dir: &Path) -> Result<UserConfig> {
    Ok(read(&dir.join("config.toml"))?.unwrap_or_default())
}

pub fn project(root: &Path) -> Result<ProjectConfig> {
    if let Some(c) = read(&root.join("sippy.toml"))? {
        return Ok(c);
    }
    let mut c = ProjectConfig::default();
    if root.join("Cargo.toml").is_file() {
        c.checks.push("cargo test".into());
    } else if root.join("go.mod").is_file() {
        c.checks.push("go test ./...".into());
    } else if let Ok(s) = std::fs::read_to_string(root.join("package.json"))
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&s)
        && v["scripts"]["test"].as_str().is_some_and(|t| !t.contains("no test specified"))
    {
        c.checks.push("npm test".into());
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typos_are_reported_and_defaults_are_careful() {
        assert!(toml::from_str::<ProjectConfig>("cheks = []").is_err());
        let c: ProjectConfig = toml::from_str("checks = ['make test']").unwrap();
        assert!(c.checks == ["make test"] && c.allow.is_empty() && !c.check_network);
        let u: UserConfig = toml::from_str("max_workers = 2").unwrap();
        assert!(u.max_workers == 2 && u.brain_model == "sonnet");
    }
}
