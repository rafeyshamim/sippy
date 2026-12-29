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

A worker's commands run in Claude Code's sandbox: they can only write to its copy of the repository
and the build folder, have no internet, and cannot read your keys and logins (`~/.ssh`, `~/.gnupg`,
`~/.aws`, `~/.config/gh` and others). sippy asks you when a command wants to leave the sandbox.

`sippy doctor` starts such a sandbox, looks at the login, and names the command that repairs what is
missing.

Questions are answered with a line (`y`, `a`, `n` or `n` with a reason) and Enter, never with one
key, because a question can appear while you are typing something else.

## From your phone

`sippy remote` on the laptop, then two scans with the iPhone:

1. The first code goes into the Passwords app. From then on it shows a 6-digit code for sippy, a new
   one every 30 seconds.
2. The second one opens the page in Safari. Enter the 6-digit code; the phone is now paired.

Later, open the same address (bookmark it) and enter a new code; sippy starts if it was not running. A
login lasts 12 hours. Use the browser you paired: an icon on the home screen may count as another one. You can chat, answer questions, read diffs and logs, merge, stop and discard.
Trusting a project, "always allow" and opening Claude Code need the laptop.

- Laptop and phone must be in the same network. From elsewhere you need a VPN such as Tailscale;
  never forward the port in your router.
- Safari warns once, because sippy makes its own certificate.
- The page itself sends no notifications. [Alerts](#alerts) do.
- `sippy remote off` closes the page, `on` opens it again, `reset` forgets all phones. Lost phone:
  `sippy remote reset`.

## Alerts

sippy can write to you when something needs you or has finished and nobody is looking. It is off until
you set up one of the two ways, or both. Both are free and need `curl`.

**Telegram** (`sippy alerts telegram` on the laptop, about two minutes):

1. In Telegram, open a chat with **@BotFather** (with the blue check mark) and send `/newbot`.
2. He asks for a name (any, such as "my sippy") and then for a user name, which must be new and end in
   "bot", such as `rosa_sippy_bot`.
3. He answers with a token (numbers, a colon, letters). Copy it and paste it into the terminal. It stays
   invisible.
4. sippy shows a code to scan and a link. Open one of them on the phone and press **START**. The bot
   writes to you at once.

**Email** (`sippy alerts email`), through your own Gmail account, from you to you:

1. Switch on 2-step verification at <https://myaccount.google.com/security>, if it is off.
2. Open <https://myaccount.google.com/apppasswords>, enter the name "sippy" and press **Create**.
3. Google shows 16 letters. In the terminal, enter your address and then these letters. They stay
   invisible. Your normal password does not work. A test mail arrives.

Google has no app passwords for some accounts: those of many companies and schools, with Advanced
Protection, or with only security keys as the second step. When you change your Google password, all app
passwords end; then set it up again.

With both, mail is used only when Telegram fails. `sippy alerts` shows the state, `test` writes to you
over both ways, `off` and `on` switch, `reset` deletes the secrets.

When sippy writes:

- A question or a permission: after 2 minutes without an answer, even if sippy is open somewhere.
- A task that needs you, failed, is paused or is ready to merge, a reached limit of the plan, or an answer
  that took longer than 2 minutes: if nobody did anything in that project for 2 minutes.
- Not when it was answered in the meantime, and never twice. What comes close together is one message.
  At most 10 messages an hour; the rest waits and comes together.
- Without a network it tries four times in about 11 minutes, then writes one line into `daemon.log`.

A message holds the project's name, the task's number and title, and what happened. It holds no commands,
code, changes, file contents or paths. A title is written by the agent, so it can name what the task is
about. Telegram and Google can read what goes through them.

## Start with the computer

`sippy autostart on` shows what it will write and asks first. It adds two files in
`~/.config/systemd/user/`, no system files, so sippy starts when you log in, not before. The page for
phones starts too, but only if you switched it on. No task goes on by itself.
`sippy autostart off` removes both files.

## `sippy.toml` in the project (optional)

```toml
setup = ["cargo fetch"]     # brings the packages, before each task
checks = ["cargo test", "cargo clippy -- -D warnings"]
allow = ["cargo add *"]     # workers may run these without asking
check_network = false       # checks have no network unless this is true
```

What the file does not say, sippy finds out from the project:

| Project has | Packages | Check |
|---|---|---|
| `Cargo.toml` | `cargo fetch` | `cargo test` |
| `go.mod` | `go mod download` | `go test ./...` |
| `package.json` | `npm install`, or pnpm, yarn, bun by the lock file | its `test` script |
| `uv.lock` | `uv sync` | `pytest`, if the project uses it |
| `requirements.txt` | `pip install` into `.venv` | `pytest`, if the project uses it |
| `Makefile` with `test:` | | `make test` |

With a `sippy.toml`, the checks are only what it says. Without any check sippy says so, and you
decide by the diff alone. Every change of these settings needs your yes again, because the file
comes with the repository.

### Packages

A task works in a fresh copy of the repository, without `node_modules` or `.venv`. The setup commands
bring them, with internet but without seeing your home folder or your keys. What they add is not part
of the change.

When a task changes the list of packages, sippy shows you what changed and asks before it fetches
anything: a package may run its own code while it is installed. A private registry that needs a login
does not work yet, because the setup cannot see the login.

## `~/.config/sippy/config.toml` (optional, with the defaults)

```toml
brain_model = "sonnet"
# worker_model = "opus"     # default: whatever Claude Code uses
max_workers = 1             # each one needs a few hundred MB and uses your plan
min_free_gb = 3.0           # no new worker with less free memory
min_disk_gb = 1.0           # nor with less room on the disk
check_minutes = 15
idle_minutes = 5            # then an idle agent process ends; the conversation stays
alert_after_minutes = 2     # sippy writes when nobody reacted for this long; see Alerts
accent = "#fa2d48"          # highlights: `#rrggbb`, or a name such as "cyan" for your theme's one
```

`sippy stop` makes the daemon read it again.

## The column on the right

It shows up when the terminal has at least 110 columns and 24 rows.

| Panel | What it says |
|---|---|
| sippy | the cup steams while something works, and asks (`?`) when it waits for you |
| Project | last commit, files you have not committed, and the checks every task must pass |
| Agent | model, how long the last answer took, tokens of this conversation and its workers, how much of the input came from Claude's cache (cheaper), free memory |
| Plan | how much of your Claude plan is used, as Claude reports it |
| Finished | the last five tasks that ended |

Numbers are refreshed when an answer ends, not all the time, so an idle sippy costs nothing.

## Where things are

| What | Where |
|---|---|
| Conversations and tasks | `~/.local/share/sippy/sippy.db` |
| A copy of them from before an update | `~/.local/share/sippy/sippy.v1.db` (the number is the old version) |
| Copies of the repository | `~/.local/share/sippy/worktrees/` (removed after merge or discard) |
| Shared build output and packages | `~/.cache/sippy/` (can be deleted at any time) |
| Token and app password for alerts | `~/.local/share/sippy/alerts/` (only you can read it) |
| Problems of the daemon | `~/.local/share/sippy/daemon.log` |

## Good to know

- Commits carry your git name and nothing else. Git hooks do not run for them, and they are not
  signed.
- Workers start from the last commit. They do not see uncommitted changes or ignored files such
  as `.env`. Submodules are not checked out.
- Without internet, or at Claude's limit, a task pauses and keeps its changes. `r` goes on.
- If your branch moved on, the task is brought up to date and checked again before the merge.
- A discarded task can be recovered for some weeks with the commit id sippy shows.
