# sippy

A local orchestration agent for the terminal. You talk to sippy; it splits the work,
runs Claude Code, Codex and Antigravity sessions in the background, checks the results
and reports back.

**Status: phase 1 of 5.** The terminal interface, the daemon, the orchestrator, one Claude worker, the
phone page and the autostart are there. A whole task with the real Claude Code (worker, checks,
merge) works. Codex and Antigravity only work through `sippy run`;
the orchestrator does not use them yet.

- How to use it: [`docs/using.md`](docs/using.md)
- How it works inside: [`docs/design.md`](docs/design.md)
- How the agents are connected, and what is still unproven: [`docs/agents.md`](docs/agents.md)

## Try it

Linux only. Needs `git`, `claude` and `bwrap`; `socat` lets workers run commands without asking.

```
cargo build --release
target/release/sippy doctor     # checks what is there; uses no quota
target/release/sippy            # in a git repository; uses your Claude plan
```

To install it for your user: `install -m755 target/release/sippy ~/.local/bin/`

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

`cargo test --workspace` starts real processes but only imitated agents: no network, no quota.
