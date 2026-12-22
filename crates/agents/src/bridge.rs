//! The way back from an agent to sippy.
//!
//! Claude Code asks for permission by calling a tool of an MCP server. It starts
//! `sippy mcp` as that server, and `sippy mcp` passes the question on through a Unix
//! socket. Each session has its own random token, so one session cannot speak for
//! another. One connection carries one question; closing it takes the question back.

use crate::{
    lines::{Line, next_line},
    session::Role,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{mpsc, oneshot},
};
use uuid::Uuid;

const MAX_LINE: usize = 16 * 1024 * 1024;

pub const SOCKET_ENV: &str = "SIPPY_SOCKET";
pub const TOKEN_ENV: &str = "SIPPY_TOKEN";
pub const ROLE_ENV: &str = "SIPPY_ROLE";

#[derive(Debug)]
pub enum BridgeMsg {
    Ask { id: String, args: Value, reply: oneshot::Sender<Value> },
    Gone { id: String },
}

type Sessions = Rc<RefCell<HashMap<String, mpsc::UnboundedSender<BridgeMsg>>>>;

/// Listens for questions. Must be created inside a [`tokio::task::LocalSet`].
pub struct Bridge {
    dir: PathBuf,
    sessions: Sessions,
    task: tokio::task::JoinHandle<()>,
}

/// One session's side. Dropping it makes its token useless.
pub struct Registration {
    pub token: String,
    pub rx: mpsc::UnboundedReceiver<BridgeMsg>,
    dir: PathBuf,
    config: PathBuf,
    sessions: Sessions,
}

impl Bridge {
    /// Creates `dir` for this process only and listens in it.
    pub fn open(dir: PathBuf) -> Result<Self> {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .with_context(|| format!("cannot create {}", dir.display()))?;
        let listener = UnixListener::bind(dir.join("bridge.sock"))?;
        fs::set_permissions(dir.join("bridge.sock"), fs::Permissions::from_mode(0o600))?;
        let sessions = Sessions::default();
        let shared = sessions.clone();
        let task = tokio::task::spawn_local(async move {
            let me = nix::unistd::getuid().as_raw();
            let mut n = 0u64;
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    // Out of file descriptors, for example. Do not spin.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                if !stream.peer_cred().is_ok_and(|c| c.uid() == me) {
                    continue;
                }
                n += 1;
                tokio::task::spawn_local(serve(stream, format!("b{n}"), shared.clone()));
            }
        });
        Ok(Self { dir, sessions, task })
    }

    pub fn register(&self) -> Registration {
        let token = Uuid::new_v4().simple().to_string();
        let (tx, rx) = mpsc::unbounded_channel();
        self.sessions.borrow_mut().insert(token.clone(), tx);
        let config = self.dir.join(format!("{}.json", Uuid::new_v4().simple()));
        Registration { token, rx, dir: self.dir.clone(), config, sessions: self.sessions.clone() }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.task.abort();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Registration {
    /// Writes the MCP config for Claude. It is a file, not an argument, because other
    /// users can read a program's arguments and the config holds the token.
    pub fn mcp_config(&self, sippy: &Path, role: Role) -> Result<&Path> {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let config = json!({"mcpServers": {"sippy": {
            "type": "stdio",
            "command": sippy,
            "args": ["mcp"],
            "env": {SOCKET_ENV: self.dir.join("bridge.sock"), TOKEN_ENV: self.token, ROLE_ENV: role.name()},
        }}});
        let mut f =
            fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&self.config)?;
        f.write_all(config.to_string().as_bytes())?;
        Ok(&self.config)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.sessions.borrow_mut().remove(&self.token);
        let _ = fs::remove_file(&self.config);
    }
}

async fn serve(stream: UnixStream, id: String, sessions: Sessions) {
    let (r, mut w) = stream.into_split();
    let mut r = BufReader::new(r);
    let first = tokio::time::timeout(Duration::from_secs(10), next_line(&mut r, MAX_LINE)).await;
    let Ok(Ok(Some(Line::Text(line)))) = first else { return };
    let Ok(mut msg) = serde_json::from_slice::<Value>(&line) else { return };
    if !msg["args"].is_object() {
        return;
    }
    let session = msg["token"].as_str().and_then(|t| sessions.borrow().get(t).cloned());
    let Some(session) = session else { return };
    let (reply, mut answer) = oneshot::channel();
    if session.send(BridgeMsg::Ask { id: id.clone(), args: msg["args"].take(), reply }).is_err() {
        return;
    }
    tokio::select! {
        a = &mut answer => {
            // No answer means the session ended; closing the connection says so.
            if let Ok(a) = a {
                let _ = w.write_all(format!("{a}\n").as_bytes()).await;
            }
        }
        _ = next_line(&mut r, 1) => {
            let _ = session.send(BridgeMsg::Gone { id });
        }
    }
}

/// Asks one question and waits for the answer, however long it takes.
pub async fn ask(socket: &Path, token: &str, tool: &str, args: Value) -> Result<Value> {
    let args = json!({"tool": tool, "args": args});
    let mut stream = UnixStream::connect(socket).await.context("sippy is not running")?;
    stream.write_all(format!("{}\n", json!({"token": token, "args": args})).as_bytes()).await?;
    match next_line(&mut BufReader::new(stream), MAX_LINE).await? {
        Some(Line::Text(line)) => Ok(serde_json::from_slice(&line)?),
        _ => bail!("sippy closed the question"),
    }
}
