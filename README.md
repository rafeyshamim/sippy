# sippy

A local orchestration agent for the terminal. You talk to sippy; it splits the work,
runs Claude Code, Codex and Antigravity sessions in the background, checks the results
and reports back.

**Status: phase 0 of 5.** The three agent adapters work against imitated agents. There
is no TUI and no orchestrator yet.

- Plan: [`../plans/sippy.md`](../plans/sippy.md)
- How the agents are connected, and what is still unproven: [`docs/agents.md`](docs/agents.md)

## Try it

```
cargo build --release
target/release/sippy doctor                     # checks the agents; uses no quota
target/release/sippy run -a agy "explain this folder"   # uses that agent's quota
```

## Code

| Folder | What |
|---|---|
| `crates/core` | shared types, text cleaning; no I/O |
| `crates/agents` | one driver per agent, one runner for all, the approval bridge |
| `crates/cli` | the `sippy` program: `doctor`, `run`, `mcp` (started by Claude Code) |
| `crates/cli/examples/fake_agent.rs` | imitates all three agents for the tests |

## Tests

`cargo test --workspace` starts real processes but only imitated agents: no network, no quota.
