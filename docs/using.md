# Using sippy

```
cd ~/Projects/riff
sippy
```

The first time, sippy asks whether you trust the project and shows the commands it would run.
Then write what you want, as in Claude Code.

- A question is answered directly.
- For a change, sippy creates a task. A worker (its own Claude Code session) does it in a copy of
  the repository. sippy then runs your checks. A failed check goes back to the worker at most twice.
- `Ctrl+T` opens the task list: `d` shows the changes, `m` merges, `o` opens the session in the
  real Claude Code. Closing that brings you back.
- Nothing reaches your branch without your yes. Uncommitted files are never touched.
- Closing sippy does not stop the work. `sippy stop` does; tasks can go on later with `r`.

Questions are answered with a line (`y`, `a`, `n` or `n` with a reason) and Enter, never with one
key, because a question can appear while you are typing something else.

## `sippy.toml` in the project (optional)

```toml
checks = ["cargo test", "cargo clippy -- -D warnings"]
allow = ["cargo add *"]     # workers may run these without asking
check_network = false       # checks have no network unless this is true
```

Without the file sippy uses `cargo test`, `go test ./...` or `npm test` if it finds such a project.
Every change of these settings needs your yes again, because the file comes with the repository.

## `~/.config/sippy/config.toml` (optional, with the defaults)

```toml
brain_model = "sonnet"
# worker_model = "opus"     # default: whatever Claude Code uses
max_workers = 1             # each one needs a few hundred MB and uses your plan
min_free_gb = 3.0           # no new worker below this
check_minutes = 15
idle_minutes = 5            # then an idle agent process ends; the conversation stays
```

`sippy stop` makes the daemon read it again.

## Where things are

| What | Where |
|---|---|
| Conversations and tasks | `~/.local/share/sippy/sippy.db` |
| Copies of the repository | `~/.local/share/sippy/worktrees/` (removed after merge or discard) |
| Shared build output | `~/.cache/sippy/` (can be deleted at any time) |
| Problems of the daemon | `~/.local/share/sippy/daemon.log` |

## Good to know

- Commits carry your git name and nothing else. Git hooks do not run for them, and they are not
  signed.
- Workers start from the last commit. They do not see uncommitted changes or ignored files such
  as `.env`. Submodules are not checked out.
- If your branch moved on, the task is brought up to date and checked again before the merge.
- A discarded task can be recovered for some weeks with the commit id sippy shows.
