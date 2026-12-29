# sippy

**Tell it what you want changed. It lets Claude Code do the work in the background, runs your
checks, and merges only when you say yes.** A terminal program for Linux, written in Rust.

[![CI](https://github.com/rafeyshamim/sippy/actions/workflows/ci.yml/badge.svg)](https://github.com/rafeyshamim/sippy/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

![sippy after a finished task: the talk on the left, the project and the agent on the right](docs/images/task.svg)

- **Your branch stays yours.** Each task runs in its own copy of the repository. Uncommitted files
  are never touched.
- **"Done" is not enough.** sippy runs your tests itself, in a sandbox without network. A failed
  check goes back to the worker, at most twice.
- **Your keys stay out of it.** Agents and checks cannot read `~/.ssh`, `~/.aws` and the like, and
  have no internet. A new package is fetched only after your yes.
- **You see the change first:** `Ctrl+T` opens the tasks, `d` the diff, `m` merges.
- **Close it, the work goes on.** Later, look at it from the terminal or from your phone.
- **Small when idle:** nothing is asked and no quota is used while no task runs.

<details>
<summary>The diff of the task above</summary>

![The changes of the task, with added and removed lines](docs/images/diff.svg)
</details>

The pictures show the real program with an imitated agent.

## Status

Early: phase 1 of 5. Expect changes.

| | |
|---|---|
| Talk, tasks, checks and merge with Claude Code | works, tried with the real one (2.1.358) |
| Rust, Node (npm) and Python (pip) projects, also with a new package | works, tried with the real one |
| Go, pnpm, yarn, bun, uv, make | recognized, not tried with a real project yet |
| Phone page, alerts, start at login | there, covered by tests with imitated agents |
| Codex and Antigravity | only as `sippy run`, one agent at a time; not as workers yet |
| macOS, Windows | no |

What is proven and what is not: [`docs/agents.md`](docs/agents.md).

## Install

You need Linux, `git`, `bwrap` (package `bubblewrap`), [Claude Code](https://code.claude.com/docs)
with a login, and Rust 1.89 or newer. `socat` lets workers run commands without asking.

```sh
cargo install --locked --git https://github.com/rafeyshamim/sippy sippy
sippy doctor     # checks what is there; uses no quota
```

There are no ready-made downloads yet.

## Use

```sh
cd your-project      # a git repository
sippy                # uses your Claude plan
```

The first time, sippy asks whether you trust the project and shows the commands it would run. Then
write what you want: a question is answered directly, a change becomes a task.

**Only use it with repositories you trust.** The sandbox protects you from mistakes of an agent. It is
no wall against a repository that wants to do harm: Claude Code runs there with the project's own
hooks and settings, and [its documentation](https://code.claude.com/docs/en/sandboxing) does not call
its sandbox a security boundary either.

Everything else, with all settings: [`docs/using.md`](docs/using.md). How it works inside:
[`docs/design.md`](docs/design.md).

## From a phone, alerts, and at login

```
sippy remote            # a page for your phone, with one-time codes; off until you switch it on
sippy alerts            # Telegram or email when something waits and nobody is looking; free
sippy autostart on      # start sippy when you log in; asks first, changes no system files
```

The page answers only on private networks and Tailscale. Details: [`docs/using.md`](docs/using.md)

## Code

| Folder | What |
|---|---|
| `crates/core` | shared types, text cleaning; no I/O |
| `crates/agents` | one driver per agent, one runner for all, the approval bridge |
| `crates/daemon` | owns sessions, tasks, worktrees, checks and merges |
| `crates/tui` | the terminal interface |
| `crates/remote` | the phone page: one-time codes, TLS, sessions |
| `crates/cli` | the `sippy` program and its small commands; `mcp` is started by Claude Code |
| `crates/cli/examples/fake_agent.rs` | imitates all three agents for the tests |

## Tests

`cargo test --workspace` starts real processes but only imitated agents: no network, no quota. Once a
day CI also looks whether the newest Claude Code still has every option sippy uses.

## License

[MIT](LICENSE). sippy is not a product of Anthropic, OpenAI or Google. More from me:
[riff](https://github.com/rafeyshamim/riff), Apple Music in the terminal, and
[codeblue](https://github.com/rafeyshamim/codeblue), server alerts by email.
