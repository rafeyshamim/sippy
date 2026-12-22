# How it works inside

```
sippy (terminal) --unix socket--> daemon --pipes--> claude (orchestrator, read-only)
                                     |  \--pipes--> claude (worker, in its worktree)
                                     '<--unix socket-- sippy mcp (one per session)
```

- `crates/daemon/src/project.rs`: one loop per project owns its state and handles one message at a
  time. Agents only ask; this loop decides. State is saved before it is shown.
- `git.rs`: a finished task is always one commit on top of a known base, built with
  `commit-tree`, whatever the agent did with git. Merging is a fast-forward; git itself refuses
  it when it would touch uncommitted files.
- `check.rs`: checks run in `bwrap`: only the worktree and the build folder are writable; no
  network, no `/run` (session bus, sippy's own socket), no key folders.
- `crates/core/src/policy.rs`: what is allowed or refused without asking.
- `crates/tui`: `app.rs` is the state and the keys, `view.rs` draws it, neither does I/O.

## Protection against an agent that misbehaves

| Risk | Answer |
|---|---|
| Says "done" when it is not | The checks decide |
| Answers its own permission question | The daemon refuses connections from its agents' processes |
| Uses the orchestrator's tools | Each session has its own token and its own tools |
| Hides a program in the worktree's git settings | git runs without hooks and fsmonitor, and does not read the worktree's `.git` file |
| Changes `sippy.toml` | The user's own copy counts, and a change needs a new yes |
| Writes a test that does harm | Sandbox |

Limits: a process that detaches itself from the agent can get around the check of who connects.
Claude's own sandbox stops that, but needs `socat`; without it sippy asks before every command.
A user who allows a command allows everything it does.

## After a crash

An agent whose daemon was killed is ended when the daemon starts again (found by process number,
start time and boot). Running tasks become "paused" and go on with `r`. A merge that had already
reached the branch is recognized.
