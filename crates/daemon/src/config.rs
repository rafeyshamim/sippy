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
    /// Nor while less of the disk is free.
    pub min_disk_gb: f64,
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
            min_disk_gb: 1.0,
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
    /// Commands that bring the project's packages, for example `npm install`. They run in every
    /// new copy of the repository, with network but without the user's home folder.
    // Left out when empty, so that an earlier yes still counts.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<String>,
}

/// The file as the user writes it.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProjectFile {
    checks: Vec<String>,
    allow: Vec<String>,
    check_network: bool,
    /// `None`: what sippy finds out by itself.
    setup: Option<Vec<String>>,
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
    let file: Option<ProjectFile> = read(&root.join("sippy.toml"))?;
    let (setup, checks) = guess(root);
    Ok(match file {
        Some(f) => ProjectConfig {
            checks: f.checks,
            allow: f.allow,
            check_network: f.check_network,
            setup: f.setup.unwrap_or(setup),
        },
        None => ProjectConfig { checks, setup, ..Default::default() },
    })
}

/// How this kind of project gets its packages and runs its tests. Only what is clear from the
/// files; everything else is for `sippy.toml`.
fn guess(root: &Path) -> (Vec<String>, Vec<String>) {
    let has = |f: &str| root.join(f).is_file();
    let text = |f: &str| std::fs::read_to_string(root.join(f)).unwrap_or_default();
    let one = |c: &str| vec![c.to_owned()];
    if has("Cargo.toml") {
        return (one("cargo fetch"), one("cargo test"));
    }
    if has("go.mod") {
        let setup = if has("go.sum") { one("go mod download") } else { Vec::new() };
        return (setup, one("go test ./..."));
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text("package.json")) {
        let (setup, check) = if has("pnpm-lock.yaml") {
            ("pnpm install", "pnpm test")
        } else if has("yarn.lock") {
            ("yarn install", "yarn test")
        } else if has("bun.lock") || has("bun.lockb") {
            ("bun install", "bun run test")
        } else if has("package-lock.json") || has("npm-shrinkwrap.json") {
            ("npm install --no-audit --no-fund", "npm test")
        } else {
            ("npm install --no-audit --no-fund --no-package-lock", "npm test")
        };
        let needs = ["dependencies", "devDependencies", "workspaces"]
            .iter()
            .any(|k| v[k].as_object().is_some_and(|o| !o.is_empty()) || v[k].is_array());
        // What `npm init` writes.
        let real = |t: &str| !t.contains("no test specified");
        let tested = v["scripts"]["test"].as_str().is_some_and(real);
        return (
            if needs { one(setup) } else { Vec::new() },
            if tested { one(check) } else { Vec::new() },
        );
    }
    let pytest = |files: &[&str]| files.iter().any(|f| text(f).contains("pytest"));
    if has("uv.lock") {
        let tested = pytest(&["pyproject.toml", "uv.lock"]);
        let check = if tested { one("uv run --no-sync pytest") } else { Vec::new() };
        return (one("uv sync"), check);
    }
    let lists = ["requirements.txt", "requirements-dev.txt", "requirements-test.txt"];
    if has(lists[0]) {
        let files: Vec<_> = lists.iter().filter(|f| has(f)).map(|f| format!("-r {f}")).collect();
        let setup = vec![
            "test -d .venv || python3 -m venv .venv".into(),
            format!(".venv/bin/pip install -q --disable-pip-version-check {}", files.join(" ")),
        ];
        let check = if pytest(&lists) { one(".venv/bin/python -m pytest") } else { Vec::new() };
        return (setup, check);
    }
    let make = ["GNUmakefile", "makefile", "Makefile"].into_iter().find(|f| has(f));
    if make.is_some_and(|f| text(f).lines().any(|l| l.starts_with("test:"))) {
        return (Vec::new(), one("make test"));
    }
    Default::default()
}

/// The files that say which packages a project needs.
pub const LISTS: [&str; 15] = [
    "Cargo.toml",
    "Cargo.lock",
    "go.mod",
    "go.sum",
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "pyproject.toml",
    "uv.lock",
    "requirements.txt",
    "requirements-dev.txt",
    "requirements-test.txt",
];

/// Changes when the packages of the project in `dir` may have changed. `files`: its lists, in
/// all folders.
pub fn packages(dir: &Path, files: &[String]) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    for f in files {
        f.hash(&mut h);
        let bytes = std::fs::read(dir.join(f)).ok();
        // Its scripts and version change often and bring nothing.
        let json = bytes.as_ref().filter(|_| f.ends_with("package.json"));
        match json.and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok()) {
            Some(serde_json::Value::Object(mut all)) => {
                for k in ["name", "version", "description", "scripts", "keywords", "author"] {
                    all.remove(k);
                }
                serde_json::Value::Object(all).to_string().hash(&mut h);
            }
            _ => bytes.hash(&mut h),
        }
    }
    format!("{:016x}", h.finish())
}

/// The tests cannot pass with other packages than the lists say.
pub fn strict(dir: &Path) -> bool {
    ["Cargo.toml", "go.mod"].iter().any(|f| dir.join(f).is_file())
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

    #[test]
    fn projects_are_recognized() {
        let dir = std::env::temp_dir().join(format!("sippy-guess-{}", std::process::id()));
        let mut n = 0;
        let mut guess = |files: &[(&str, &str)]| {
            n += 1;
            let d = dir.join(n.to_string());
            std::fs::create_dir_all(&d).unwrap();
            for (f, text) in files {
                std::fs::write(d.join(f), text).unwrap();
            }
            let c = project(&d).unwrap();
            (c.setup.join(" && "), c.checks.join(" && "))
        };
        let is = |got: (String, String), setup: &str, check: &str| {
            assert_eq!((got.0.as_str(), got.1.as_str()), (setup, check));
        };
        let node = r#"{"scripts": {"test": "node t.js"}, "devDependencies": {"a": "1"}}"#;
        is(guess(&[]), "", "");
        is(guess(&[("Cargo.toml", "")]), "cargo fetch", "cargo test");
        is(guess(&[("go.mod", "")]), "", "go test ./...");
        is(
            guess(&[("package.json", node), ("package-lock.json", "")]),
            "npm install --no-audit --no-fund",
            "npm test",
        );
        is(guess(&[("package.json", node), ("pnpm-lock.yaml", "")]), "pnpm install", "pnpm test");
        is(guess(&[("package.json", node), ("yarn.lock", "")]), "yarn install", "yarn test");
        is(guess(&[("package.json", r#"{"scripts": {"test": "x"}}"#)]), "", "npm test");
        let fresh = r#"{"scripts": {"test": "echo \"Error: no test specified\" && exit 1"}}"#;
        is(guess(&[("package.json", fresh)]), "", "");
        is(guess(&[("uv.lock", "name = \"pytest\"")]), "uv sync", "uv run --no-sync pytest");
        let (setup, check) = guess(&[("requirements.txt", "flask\npytest\n")]);
        assert!(setup.ends_with("-r requirements.txt") && check.ends_with("pytest"), "{setup}");
        is(guess(&[("Makefile", "all:\n\ntest: all\n\t./t\n")]), "", "make test");
        // The user's file decides; what it does not mention is still found out.
        let own = [("Cargo.toml", ""), ("sippy.toml", "checks = ['x']")];
        is(guess(&own), "cargo fetch", "x");
        is(guess(&[("Cargo.toml", ""), ("sippy.toml", "setup = []")]), "", "");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_earlier_yes_still_counts() {
        let c = ProjectConfig { checks: vec!["x".into()], ..Default::default() };
        let old = r#"{"checks":["x"],"allow":[],"check_network":false}"#;
        assert_eq!(serde_json::to_string(&c).unwrap(), old);
    }
}
