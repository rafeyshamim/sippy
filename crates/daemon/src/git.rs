//! All git work, through the `git` program.
//!
//! Agents can write into their worktree, so nothing there may make *our* git run a
//! program: hooks and fsmonitor are off, and a worktree is opened through the path noted
//! when it was made, not through its `.git` file.

use anyhow::{Context, Result, bail, ensure};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

const LIMIT: Duration = Duration::from_secs(120);
const MAX_OUTPUT: u64 = 4 * 1024 * 1024;

/// The user's checkout, or a task's worktree.
#[derive(Debug, Clone)]
pub struct Repo {
    work: PathBuf,
    git_dir: Option<PathBuf>,
}

impl Repo {
    pub fn main(root: &Path) -> Self {
        Self { work: root.into(), git_dir: None }
    }

    pub fn worktree(path: &Path, git_dir: &Path) -> Self {
        Self { work: path.into(), git_dir: Some(git_dir.into()) }
    }

    /// Runs git and returns what it printed, cut at 4 MB.
    pub async fn run(&self, args: &[&str]) -> Result<String> {
        let mut c = Command::new("git");
        if let Some(d) = &self.git_dir {
            c.arg("--git-dir").arg(d).arg("--work-tree").arg(&self.work);
        }
        for set in [
            "core.hooksPath=/dev/null",
            "core.fsmonitor=false",
            "diff.ignoreSubmodules=all",
            "submodule.recurse=false",
            "core.quotePath=false",
            "gc.auto=0",
        ] {
            c.args(["-c", set]);
        }
        c.args(args).current_dir(&self.work);
        for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_PREFIX"] {
            c.env_remove(var);
        }
        c.env("GIT_TERMINAL_PROMPT", "0").env("GIT_EDITOR", "true").env("LC_ALL", "C");
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = c.spawn().context("cannot start git")?;
        let mut stdout = child.stdout.take().context("no stdout")?.take(MAX_OUTPUT);
        let mut stderr = child.stderr.take().context("no stderr")?.take(MAX_OUTPUT);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let work = async {
            let read = async {
                stdout.read_to_end(&mut out).await?;
                let cut = out.len() as u64 == MAX_OUTPUT;
                if cut {
                    child.start_kill()?;
                }
                std::io::Result::Ok(cut)
            };
            let (cut, _) = tokio::try_join!(read, stderr.read_to_end(&mut err))?;
            let status = child.wait().await?;
            anyhow::Ok(cut || status.success())
        };
        let ok = tokio::time::timeout(LIMIT, work).await;
        let ok = ok.with_context(|| format!("git {} took too long", args[0]))??;
        if !ok {
            let (out, err) = (String::from_utf8_lossy(&out), String::from_utf8_lossy(&err));
            let why = if err.trim().is_empty() { out } else { err };
            bail!("git {}: {}", args[0], why.trim());
        }
        Ok(String::from_utf8_lossy(&out).trim_end().to_owned())
    }

    pub async fn head(&self) -> Result<String> {
        let head = self.run(&["rev-parse", "--verify", "-q", "HEAD^{commit}"]).await;
        head.map_err(|_| anyhow::anyhow!("this repository has no commit yet; make a first one"))
    }

    /// Short id and subject of the last commit.
    pub async fn last(&self) -> Option<String> {
        self.run(&["log", "-1", "--no-show-signature", "--format=%h %s"]).await.ok()
    }

    /// `None` when no branch is checked out.
    pub async fn branch(&self) -> Option<String> {
        self.run(&["symbolic-ref", "--short", "-q", "HEAD"]).await.ok().filter(|b| !b.is_empty())
    }

    /// How many files differ from the last commit.
    pub async fn dirty(&self) -> Result<usize> {
        let status = self.run(&["--no-optional-locks", "status", "--porcelain"]).await?;
        Ok(status.lines().count())
    }

    /// Makes a worktree with a new branch. Returns its git folder.
    pub async fn add_worktree(&self, path: &Path, branch: &str, base: &str) -> Result<PathBuf> {
        let dir = path.to_str().context("the path is not UTF-8")?;
        self.run(&["worktree", "add", "-q", "-b", branch, "--", dir, base]).await?;
        let git_dir = Self::main(path).run(&["rev-parse", "--absolute-git-dir"]).await?;
        Ok(git_dir.into())
    }

    /// Puts everything in the worktree into one commit on top of `base`, under the user's
    /// name, whatever the agent did with git itself. `None` if nothing changed. `without`:
    /// files that are not part of the change.
    pub async fn snapshot(
        &self,
        branch: &str,
        base: &str,
        title: &str,
        without: &[String],
    ) -> Result<Option<String>> {
        // Ends a merge but keeps the files; there may be none.
        let _ = self.run(&["merge", "--quit"]).await;
        self.run(&["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")]).await?;
        let without: Vec<_> =
            without.iter().map(|f| format!(":(top,exclude,literal){f}")).collect();
        let mut add = vec!["add", "-A", "--", ":/"];
        add.extend(without.iter().map(String::as_str));
        self.run(&add).await?;
        let tree = self.run(&["write-tree"]).await?;
        if tree == self.run(&["rev-parse", &format!("{base}^{{tree}}")]).await? {
            self.run(&["update-ref", &format!("refs/heads/{branch}"), base]).await?;
            return Ok(None);
        }
        let commit = self.run(&["commit-tree", &tree, "-p", base, "-m", title]).await?;
        self.run(&["update-ref", &format!("refs/heads/{branch}"), &commit]).await?;
        Ok(Some(commit))
    }

    /// Puts the change of `commit` on top of `to` in the worktree. Returns the files in
    /// conflict; they then hold conflict marks.
    ///
    /// Not a merge: that would also bring back what the user took out of the branch, for
    /// example with an amended commit. It starts from what is noted, not from the files, so it
    /// can be repeated after a crash, and what the checks left behind stays out.
    pub async fn update(&self, to: &str, commit: &str) -> Result<Vec<String>> {
        self.run(&["checkout", "-q", "-f", "--detach", to]).await?;
        self.run(&["clean", "-q", "-f", "-d"]).await?;
        let picked = self.run(&["cherry-pick", "--no-commit", commit]).await;
        let conflicts = self.run(&["diff", "--name-only", "--diff-filter=U"]).await?;
        let files: Vec<_> = conflicts.lines().map(str::to_owned).collect();
        if files.is_empty() {
            picked?;
        }
        Ok(files)
    }

    /// Which of `files` still hold conflict marks. Only for files that had a conflict: a
    /// line of seven `=` is also a normal heading.
    pub async fn marks(&self, base: &str, commit: &str, files: &[String]) -> Vec<String> {
        if files.is_empty() {
            return Vec::new();
        }
        let mut args = vec!["diff", "--check", base, commit, "--"];
        args.extend(files.iter().map(String::as_str));
        // Exits with an error when it finds something, whitespace mistakes included.
        let Err(e) = self.run(&args).await else { return Vec::new() };
        let text = e.to_string();
        let marked = |f: &&String| {
            let line = format!("{f}:");
            text.lines().any(|l| l.contains(&line) && l.ends_with(": leftover conflict marker"))
        };
        files.iter().filter(marked).cloned().collect()
    }

    pub async fn stat(&self, base: &str, commit: &str) -> Result<(u32, u32)> {
        let out = self
            .run(&["diff", "--numstat", "--no-ext-diff", "--no-textconv", base, commit])
            .await?;
        let mut sum = (0, 0);
        for l in out.lines() {
            // Binary files have "-" there.
            let mut n = l.split('\t').map(|n| n.parse().unwrap_or(0));
            sum.0 += n.next().unwrap_or(0);
            sum.1 += n.next().unwrap_or(0);
        }
        Ok(sum)
    }

    pub async fn diff(&self, base: &str, commit: &str) -> Result<String> {
        self.run(&[
            "diff",
            "--stat",
            "--patch",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            base,
            commit,
        ])
        .await
    }

    /// Moves the user's branch forward to `commit`. Git refuses when that would touch a
    /// file with changes that are not committed.
    pub async fn fast_forward(&self, commit: &str) -> Result<()> {
        self.run(&["merge", "-q", "--ff-only", "--no-autostash", commit]).await?;
        ensure!(self.head().await? == commit, "the branch did not move to the new commit");
        Ok(())
    }

    pub async fn contains(&self, commit: &str) -> bool {
        self.run(&["merge-base", "--is-ancestor", commit, "HEAD"]).await.is_ok()
    }

    /// Keeps what the setup commands brought out of the task's changes. `fresh`: nobody else has
    /// changed anything yet, so changes to the project's own files are theirs, too. Returns the
    /// new files that cannot be ignored in place.
    pub async fn settle(&self, fresh: bool) -> Result<Vec<String>> {
        if fresh {
            self.run(&["checkout", "-q", "-f", "--", ":/"]).await?;
        }
        let status = self.run(&["status", "--porcelain", "-z", "--no-renames"]).await?;
        let mut files = Vec::new();
        for path in status.split('\0').filter_map(|l| l.strip_prefix("?? ")) {
            let Some(dir) = path.strip_suffix('/') else {
                if fresh {
                    files.push(path.to_owned());
                }
                continue;
            };
            let name = dir.rsplit('/').next().unwrap_or_default();
            if fresh || matches!(name, "node_modules" | ".venv") {
                let file = self.work.join(dir).join(".gitignore");
                if !file.exists() {
                    std::fs::write(&file, "*\n")
                        .with_context(|| format!("cannot write {}", file.display()))?;
                }
            }
        }
        Ok(files)
    }

    /// The files that name the packages, in all folders, new ones included.
    pub async fn lists(&self) -> Result<Vec<String>> {
        let names = crate::config::LISTS.map(|f| format!(":(top,glob)**/{f}"));
        let mut args = vec!["ls-files", "-z", "-c", "-o", "--exclude-standard", "--"];
        args.extend(names.iter().map(String::as_str));
        let out = self.run(&args).await?;
        let mut files: Vec<_> =
            out.split('\0').filter(|f| !f.is_empty()).map(str::to_owned).collect();
        files.sort();
        files.dedup();
        Ok(files)
    }

    /// What changed in them since `base`.
    pub async fn lists_diff(&self, base: &str) -> Result<String> {
        let files = self.lists().await?;
        // Otherwise the diff leaves out new files.
        let mut add = vec!["--literal-pathspecs", "add", "-N", "--"];
        add.extend(files.iter().map(String::as_str));
        if !files.is_empty() {
            self.run(&add).await?;
        }
        let names = crate::config::LISTS.map(|f| format!(":(top,glob)**/{f}"));
        let mut args = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
        args.extend(["--unified=0", base, "--"]);
        args.extend(names.iter().map(String::as_str));
        let diff = self.run(&args).await?;
        let mut text = String::new();
        for l in diff.lines() {
            if let Some(file) = l.strip_prefix("+++ b/") {
                text += &format!("{file}\n");
            } else if (l.starts_with('+') || l.starts_with('-'))
                && !l.starts_with("---")
                && !l.starts_with("+++")
            {
                text += &format!("  {l}\n");
            }
        }
        if text.lines().count() > 60 {
            let first: Vec<_> = text.lines().take(60).collect();
            text = format!("{}\n  ... (more in the diff of the task)", first.join("\n"));
        }
        Ok(text.trim_end().to_owned())
    }

    /// Also one that was only half made, or whose folder was deleted by hand.
    pub async fn remove_worktree(&self, path: &Path) -> Result<()> {
        let dir = path.to_str().context("the path is not UTF-8")?;
        // The second --force is for the lock that git holds while it makes one.
        let removed = self.run(&["worktree", "remove", "--force", "--force", "--", dir]).await;
        if path.exists() {
            let Err(why) = removed else { bail!("{dir} is still there") };
            std::fs::remove_dir_all(path).with_context(|| format!("{why:#}"))?;
        }
        self.run(&["worktree", "prune"]).await?;
        Ok(())
    }

    /// Only if it is still at `commit`, so that no work gets lost.
    pub async fn delete_branch_at(&self, branch: &str, commit: &str) {
        // To git an empty text means: whatever it is at.
        if !commit.is_empty() {
            let _ = self.run(&["update-ref", "-d", &format!("refs/heads/{branch}"), commit]).await;
        }
    }

    pub async fn delete_branch(&self, branch: &str) -> Result<()> {
        if self.run(&["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")]).await.is_ok()
        {
            self.run(&["branch", "-q", "-D", "--", branch]).await?;
        }
        Ok(())
    }
}

/// The top folder of the repository around `cwd`.
pub async fn root_of(cwd: &Path) -> Result<PathBuf> {
    ensure!(cwd.is_dir(), "no folder {}", cwd.display());
    let root = Repo::main(cwd).run(&["rev-parse", "--show-toplevel"]).await;
    let root = root.map_err(|_| {
        anyhow::anyhow!("{} is not in a git repository; sippy needs one (git init)", cwd.display())
    })?;
    ensure!(!root.is_empty(), "this repository has no files checked out");
    Ok(PathBuf::from(root).canonicalize()?)
}
