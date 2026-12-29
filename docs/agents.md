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
| Stop a turn | `control_request` with `interrupt` on stdin | `turn/interrupt` | `session/cancel` |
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
- **Claude's sandbox asks nobody about a website** in a session like ours: the command hung until it gave
  up. With `strictAllowlist` it is refused at once (seen live).
- **Without internet Claude says `server_error`**, with no status. That pauses a task; it did not fail.
- **`--bare` "will become the default for `-p`"**, says the documentation. It ignores a plan's login, so
  sippy would stop working. A daily CI job looks for it: without a login the first message already
  lists the tools, and with `--bare` there are only three.
- **SIGINT ends Claude after the turn**, and the next prompt is lost with it (seen live). The
  message on stdin stops the turn and keeps the session. SIGINT is only for a second try.
- **`rate_limit_event` (Claude) reports the plan in `unifiedWindows`**; `utilization` 0.9 means
  90 %. Seen live, not documented, so other values are shown without a percentage.
- **Command arguments are visible to other users** of the computer. The bridge token is
  in a file only you can read, not in the arguments.

## Proven and unproven

| What | How |
|---|---|
| Codex: start, version, missing login | real program, no prompt |
| Antigravity: start, new session, set model, set mode | real program, no prompt |
| Everything else in the first table | imitated agents, built from the official docs |

Tried with the real Claude Code 2.1.355 on 22 December 2026, on a copy of a Rust project: the
orchestrator reads the code and calls `task_create`, the worker changes files in its sandbox, uses
`check` and `report`, the result is merged as one commit with only the user's name. A refused
permission question reaches the agent word for word. Stopping, going on after stopping, and
`--resume` after a restart of the daemon work.

On 29 December 2026 with Claude Code 2.1.358: a real fix in another Rust project, from the talk to the
merge. Commands that Claude Code asks about although they stay in its sandbox run without a question;
from there, writing to the home folder, reading sippy's secrets and a web request all failed.

The same day, with the Haiku model: a small Node, a Python and a Rust project, each with a task that needs a
new package. sippy asked, fetched it, ran the tests and merged; each commit held only the change. A
command could not list `~/.config/gh`, could not read closed files through Python either, and could not
write to `.git`.

**Still to try. This uses a little quota, so it needs a yes first:**

1. Antigravity: a permission question, cancelling, resuming, token counts.
2. Codex: a first turn, after `codex login`.
