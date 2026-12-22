# How sippy talks to the agents

Checked on 22 December 2026 with Claude Code 2.1.355, Codex 0.179.0 and Antigravity CLI 1.6.2.

## Design

```
Session ─▶ runner (process, pipes, signals) ─▶ driver (messages ⇄ events, no I/O)
              ▲
              └── bridge ◀── sippy mcp ◀── Claude Code (permission questions)
```

- A **driver** is a plain state machine. It can be tested without a process.
- The **runner** is the same for all agents: line limit (16 MB), slow readers, stopping
  (close stdin → SIGTERM → SIGKILL), no leftover processes.
- The rule every driver keeps: **each prompt ends exactly once**, also when the agent dies.

| | Claude Code | Codex | Antigravity |
|---|---|---|---|
| Command | `claude -p` with stream-json both ways | `codex app-server` | `agy acp --sandbox` |
| Permission question | `--permission-prompt-tool` → `sippy mcp` → Unix socket | JSON-RPC request | JSON-RPC request |
| Add to a running turn | yes | yes (`turn/steer`) | no: becomes the next prompt |
| Reason for a refusal reaches the agent | yes | yes, as an added message | no; sippy warns |
| Stop a turn | SIGINT | `turn/interrupt` | `session/cancel` |
| Resume | `--resume` | `thread/resume` | `session/resume` |

## Things that are easy to get wrong

- **Claude: `subtype: "success"` can be an error.** An API failure sets only `is_error`.
- **Claude answers several prompts in one turn** when they arrive while it works. sippy
  therefore keeps later prompts back itself.
- **Claude starts turns by itself**, for example when a background command ends. Such
  results name no message of ours and must not end our turn.
- **Claude gives up on a silent tool after 30 minutes.** sippy switches that off for its
  own sessions, because a person may answer later.
- **Codex opens a thread without a login.** Only the first turn would fail. sippy asks for
  the account first.
- **"Allow always" is never used.** Such rules may be kept by the agent, where they would
  outlive sippy's control. sippy will remember its own rules.
- **`rate_limit_event.utilization` (Claude) has no documented unit**, so sippy shows no
  percentage from it. The answer to `/usage` has a real one (0-100).
- **Command arguments are visible to other users** of the computer. The bridge token is
  in a file only you can read, not in the arguments.

## Proven and unproven

| What | How |
|---|---|
| Codex: start, version, missing login | real program, no prompt |
| Antigravity: start, new session, set model, set mode | real program, no prompt |
| Everything else in the first table | imitated agents, built from the official docs |

**Still to try with the real programs. This uses a little quota, so it needs a yes first:**

1. Claude: does the process survive SIGINT in stream-json mode, or must sippy resume it?
2. Claude: a real permission question through `sippy mcp`.
3. Claude: the tool names for `--read-only` (`Read,Grep,Glob`).
4. Claude: does `/usage` as a prompt really cost nothing?
5. Antigravity: a permission question, cancelling, resuming, token counts.
6. Codex: a first turn, after `codex login`.
7. The whole interface with the real Claude Code: does the orchestrator call `task_create` well, does
   the worker use `check` and `report`, does `--resume` find a session of an ended process.
8. Claude's sandbox switched on through `--settings` (needs `socat`).
