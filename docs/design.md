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
  network, no `/run` (session bus, sippy's own socket), no key folders. The setup, which brings
  packages, has network and therefore sees nothing of the home folder but the tools in it.
- `config.rs`: `packages()` is a hash of the files that list packages. While it is the one a worktree
  was set up for, nothing is fetched. The first setup runs in an untouched copy of the user's own
  commit, so the yes to the project covers it; every later one runs what an agent has written, so it
  is asked about.
- `store.rs`: a newer version copies the database, then changes it in one transaction.
- `crates/core/src/policy.rs`: what is allowed or refused without asking.
- `crates/tui`: `app.rs` is the state and the keys, `view.rs` draws it, neither does I/O.

## The page for phones

`crates/remote` is a process of its own (`sippy remote serve`, port 7433, TLS 1.3) and a client of the
daemon like the terminal. It is off until the user sets it up.

- A phone needs two things: a token it got once by scanning the laptop's screen (10 minutes, one use,
  5 tries) and a 6-digit code (RFC 6238; each works once). Without the token a code cannot be tried.
  Five wrong codes: 15 minutes of waiting.
- Cookies are `Secure`, `HttpOnly`, `SameSite=Strict`; changes need our own `Origin`; the page shows
  everything as text and its policy forbids foreign scripts.
- Only private addresses are answered (and Tailscale's). `allowed()` in `server.rs` lists what a phone
  may ask for.
- The secrets are in `~/.local/share/sippy/remote/` (0700). Claude gets deny rules for that folder.

Limits: the certificate is our own, so on the first visit somebody in the same network could pretend to
be the laptop; pair at home, not in a café. Someone with the unlocked phone and its Passwords app is you.

## Alerts

`crates/daemon/src/alerts.rs` sees every reply the clients of a project get, `alerts/rules.rs` decides,
`alerts/post.rs` sends. No model is asked. While no news wait there is no timer.

- A question ends with its answer. Any other news end when a client asks for something in that project; a
  connection alone does not count, because an open window is not a reader.
- Each message is one short-lived `curl`. The token (part of Telegram's address), the password and the
  text go through its standard input, so `ps` shows none of them. `~/.curlrc` is not read.
- The error of a failed message comes from our own list and never repeats what curl or the server said.
  Refused token or password: a line in the conversation, once, and no more tries until a new set-up. If
  the connection broke after all was sent, there is no second try there, so nothing comes twice.
- Titles come from agents: one line, no control characters, quoted for curl, base64 in mails. Telegram
  gets no formatting, and an invisible sign breaks everything that could become a link or an @name.
- The receiver is only the private chat that sent the random code from the set-up.
- The secrets are in `~/.local/share/sippy/alerts/` (0700, files 0600), with the same deny rules as the
  phone's.
- Tests lead curl to imitated servers with two variables that exist only in debug builds. Even there the
  server needs a certificate for the real name.

## Protection against an agent that misbehaves

| Risk | Answer |
|---|---|
| Says "done" when it is not | The checks decide |
| Answers its own permission question | The daemon refuses connections from its agents' processes |
| Uses the orchestrator's tools | Each session has its own token and its own tools |
| Hides a program in the worktree's git settings | git runs without hooks and fsmonitor, and does not read the worktree's `.git` file |
| Changes `sippy.toml` | The user's own copy counts, and a change needs a new yes |
| Writes a test that does harm | Sandbox |
| Reads keys and logins | Closed for its file tools, its commands, the checks and the setup |
| Plants a hook in the repository's `.git` | Read-only for its commands |
| Adds a package that does harm | The user sees the change of the list first; no home folder in the setup |

Limits: a process that detaches itself from the agent can get around the check of who connects.
Claude's own sandbox stops that, but needs `socat`; without it sippy asks before every command.

Claude Code also asks about some commands that stay in its sandbox, for example `X=1 make`, `rm` or
what it cannot read well. sippy allows those itself: the sandbox is the wall, and it must start
(`failIfUnavailable`). It still asks when a command wants to leave the sandbox
(`dangerouslyDisableSandbox`), when a settings file of Claude Code has `excludedCommands` or `ask` rules
for Bash, and when an organization manages Claude Code. Root and force-push are always refused.

A user who allows a command allows everything it does.

## After a crash

An agent whose daemon was killed is ended when the daemon starts again (found by process number,
start time and boot). Running tasks become "paused" and go on with `r`. A merge that had already
reached the branch is recognized. A setup that was cut off runs again.

On a full disk no worker starts and nothing is merged. If it fills up in the middle, sippy says that it
cannot save; the worktrees stay.
