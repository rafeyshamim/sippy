//! The daemon: owns every agent, task and worktree. It has no intelligence of its own.
//! Clients connect through a private Unix socket and may come and go.

pub mod alerts;
mod check;
mod config;
mod git;
mod paths;
mod project;
mod store;

use anyhow::{Context, Result, bail};
use nix::{
    fcntl::{Flock, FlockArg},
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use project::{ClientId, Msg, Project};
use sippy_agents::{Line, bridge::Bridge, next_line};
use sippy_core::proto::{ProjectInfo, Reply, Request};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    rc::Rc,
    time::Duration,
};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    sync::{Notify, mpsc},
    time::Instant,
};

pub use check::{found, works as sandbox_works};
pub use paths::{Paths, private_dir};

const MAX_REQUEST: usize = 4 * 1024 * 1024;
/// Without clients and work the daemon ends after this time.
const LONELY: Duration = Duration::from_secs(600);

pub struct Shared {
    paths: Paths,
    config: config::UserConfig,
    store: store::Store,
    bridge: Bridge,
    claude: PathBuf,
    /// Our own program, found before an update can replace it.
    sippy: PathBuf,
    /// Per project: at work, and how many questions are open.
    status: RefCell<HashMap<i64, (bool, usize)>>,
    /// Workers per project; the limit counts all of them.
    running: RefCell<HashMap<i64, usize>>,
    alerts: Rc<alerts::Alerts>,
}

/// A loaded project: where its messages go, and its loop.
type Running = (mpsc::Sender<Msg>, tokio::task::JoinHandle<()>);

struct Server {
    shared: Rc<Shared>,
    projects: tokio::sync::Mutex<HashMap<PathBuf, Running>>,
    clients: Cell<usize>,
    next: Cell<ClientId>,
    stop: Notify,
}

/// Runs until it is told to stop. Returns at once if another daemon runs already.
///
/// `stay`: also without clients and work.
pub async fn serve(paths: Paths, claude: PathBuf, stay: bool) -> Result<()> {
    // Leaves the terminal it was started from. Fails harmlessly when it has none.
    let _ = nix::unistd::setsid();
    for d in [&paths.runtime, &paths.data, &paths.cache] {
        paths::private_dir(d)?;
    }
    let lock = fs::File::create(paths.runtime.join("daemon.lock"))?;
    let Ok(_lock) = Flock::lock(lock, FlockArg::LockExclusiveNonblock) else {
        return Ok(());
    };
    let store = store::Store::open(&paths.data.join("sippy.db"))?;
    for pid in store.take_procs()? {
        eprintln!("ending agent {pid} of a crashed daemon");
        let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGKILL);
    }
    let bridge_dir = paths.runtime.join("bridge");
    if bridge_dir.exists() {
        fs::remove_dir_all(&bridge_dir)?;
    }
    let socket = paths.socket();
    if socket.exists() {
        fs::remove_file(&socket)?;
    }
    let config = config::user(&paths.config)?;
    let shared = Rc::new(Shared {
        alerts: alerts::Alerts::new(&paths.data, config.alert_after_minutes),
        config,
        store,
        bridge: Bridge::open(bridge_dir)?,
        claude,
        sippy: std::env::current_exe()?,
        status: RefCell::default(),
        running: RefCell::default(),
        paths,
    });
    let alerts = shared.alerts.clone();
    tokio::task::spawn_local(async move { alerts.run().await });
    let listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    let server = Rc::new(Server {
        shared,
        projects: Default::default(),
        clients: Cell::new(0),
        next: Cell::new(1),
        stop: Notify::new(),
    });

    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    // Closing the terminal that started the daemon must not end it.
    let mut hup = signal(SignalKind::hangup())?;
    let mut quiet = tokio::time::interval(Duration::from_secs(60));
    let mut since = Instant::now();
    let me = nix::unistd::getuid().as_raw();
    loop {
        tokio::select! {
            c = listener.accept() => match c {
                Ok((stream, _)) => {
                    let cred = stream.peer_cred();
                    let friend = cred.is_ok_and(|c| {
                        c.uid() == me && !c.pid().is_some_and(|p| started_by_us(p as u32))
                    });
                    if friend {
                        tokio::task::spawn_local(server.clone().client(stream));
                    }
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
            () = server.stop.notified() => break,
            _ = term.recv() => break,
            _ = int.recv() => break,
            _ = hup.recv() => {}
            _ = quiet.tick() => {
                let busy = server.shared.status.borrow().values().any(|s| s.0)
                    || server.shared.alerts.waiting();
                if server.clients.get() > 0 || busy {
                    since = Instant::now();
                } else if !stay && since.elapsed() > LONELY {
                    break;
                }
            }
        }
    }
    // No new clients while the agents end.
    drop(listener);
    let _ = fs::remove_file(&socket);
    let projects = std::mem::take(&mut *server.projects.lock().await);
    for (tx, _) in projects.values() {
        let _ = tx.send(Msg::Shutdown).await;
    }
    for (_, (_, task)) in projects {
        let _ = task.await;
    }
    Ok(())
}

/// Whether one of our agents started this process. An agent must not answer its own
/// permission questions. This stops accidents and simple tricks; the sandbox does the rest.
fn started_by_us(mut pid: u32) -> bool {
    let me = std::process::id();
    for _ in 0..64 {
        if pid == me {
            return true;
        }
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let parent =
            stat.rsplit_once(')').and_then(|s| s.1.split_whitespace().nth(1)?.parse().ok());
        match parent {
            Some(p) if p > 1 => pid = p,
            _ => return false,
        }
    }
    false
}

impl Server {
    async fn client(self: Rc<Self>, stream: UnixStream) {
        self.clients.set(self.clients.get() + 1);
        let id = self.next.replace(self.next.get() + 1);
        let (r, mut w) = stream.into_split();
        let (tx, mut rx) = mpsc::channel::<Rc<str>>(1024);
        let writer = tokio::task::spawn_local(async move {
            while let Some(line) = rx.recv().await {
                if w.write_all(line.as_bytes()).await.is_err() || w.write_all(b"\n").await.is_err()
                {
                    return;
                }
            }
        });
        let mut tx = Some(tx);
        if let Err(e) = self.talk(id, BufReader::new(r), &mut tx).await {
            complain(tx.as_ref(), &e);
        }
        drop(tx);
        let _ = tokio::time::timeout(Duration::from_secs(5), writer).await;
        self.clients.set(self.clients.get() - 1);
    }

    async fn talk(
        &self,
        id: ClientId,
        mut r: BufReader<tokio::net::unix::OwnedReadHalf>,
        tx: &mut Option<mpsc::Sender<Rc<str>>>,
    ) -> Result<()> {
        let Some(first) = read(&mut r).await? else { return Ok(()) };
        let (version, cwd) = match first {
            Request::Hello { version, cwd } => (version, cwd),
            Request::Shutdown => {
                self.stop.notify_one();
                return Ok(());
            }
            Request::Projects => {
                let status = self.shared.status.borrow();
                let info = |(id, root): (i64, String)| {
                    let root = PathBuf::from(root);
                    let name = root.file_name().unwrap_or_default().to_string_lossy();
                    let (busy, waiting) = status.get(&id).copied().unwrap_or_default();
                    ProjectInfo { name: sippy_core::clean(&name), root, busy, waiting }
                };
                let known = self.shared.store.trusted()?.into_iter().map(info);
                let mut list: Vec<_> = known.filter(|p| p.root.is_dir()).collect();
                list.sort_by(|a, b| a.name.cmp(&b.name));
                if let Some(tx) = tx {
                    let _ = tx.try_send(serde_json::to_string(&Reply::Projects { list })?.into());
                }
                return Ok(());
            }
            _ => bail!("the first message must be hello"),
        };
        if version != env!("CARGO_PKG_VERSION") {
            bail!("sippy was updated while it ran; use `sippy stop`, then start it again");
        }
        let project = self.project(&cwd).await?;
        // From here on only the project keeps the sender: when it gives up on a slow client,
        // the writer ends and the client sees the connection close.
        let Some(sender) = tx.take() else { return Ok(()) };
        let weak = sender.downgrade();
        project.send(Msg::Join(id, sender)).await.ok().context("sippy is ending")?;
        let result = loop {
            match read(&mut r).await {
                Ok(Some(Request::Shutdown)) => self.stop.notify_one(),
                Ok(Some(m)) => {
                    if project.send(Msg::Request(id, m)).await.is_err() {
                        break Ok(());
                    }
                }
                Ok(None) => break Ok(()),
                Err(e) => {
                    complain(weak.upgrade().as_ref(), &e);
                    break Ok(());
                }
            }
        };
        let _ = project.send(Msg::Leave(id)).await;
        result
    }

    async fn project(&self, cwd: &Path) -> Result<mpsc::Sender<Msg>> {
        let root = git::root_of(cwd).await?;
        // Held while loading, so that two clients cannot load one project twice.
        let mut projects = self.projects.lock().await;
        if let Some((tx, task)) = projects.get(&root)
            && !task.is_finished()
        {
            return Ok(tx.clone());
        }
        let (tx, rx) = mpsc::channel(256);
        let p = Project::load(self.shared.clone(), root.clone(), tx.clone()).await?;
        projects.insert(root, (tx.clone(), tokio::task::spawn_local(p.run(rx))));
        Ok(tx)
    }
}

fn complain(to: Option<&mpsc::Sender<Rc<str>>>, e: &anyhow::Error) {
    let error = Reply::Error { text: sippy_core::clean(&format!("{e:#}")) };
    if let (Some(tx), Ok(s)) = (to, serde_json::to_string(&error)) {
        let _ = tx.try_send(s.into());
    }
}

async fn read(r: &mut BufReader<tokio::net::unix::OwnedReadHalf>) -> Result<Option<Request>> {
    match next_line(r, MAX_REQUEST).await? {
        None => Ok(None),
        Some(Line::TooLong) => bail!("the message is too long"),
        Some(Line::Text(t)) => {
            Ok(Some(serde_json::from_slice(&t).context("a message sippy does not know")?))
        }
    }
}

/// Connects to the daemon; starts it first if needed.
pub async fn connect(paths: &Paths) -> Result<UnixStream> {
    let socket = paths.socket();
    if let Ok(s) = UnixStream::connect(&socket).await {
        return Ok(s);
    }
    for d in [&paths.runtime, &paths.data] {
        paths::private_dir(d)?;
    }
    let file = paths.log();
    let old = fs::metadata(&file).map_or(0, |m| m.len()) > 1024 * 1024;
    let log =
        fs::OpenOptions::new().create(true).write(true).append(!old).truncate(old).open(&file)?;
    let start = || -> Result<_> {
        let mut c = tokio::process::Command::new(std::env::current_exe()?);
        c.arg("daemon").current_dir("/").stdin(Stdio::null()).stdout(Stdio::null());
        c.stderr(log.try_clone()?).spawn().context("cannot start the daemon")
    };
    let mut child = start()?;
    let end = Instant::now() + Duration::from_secs(20);
    let mut wait = Duration::from_millis(2);
    while Instant::now() < end {
        if let Ok(s) = UnixStream::connect(&socket).await {
            return Ok(s);
        }
        match child.try_wait()? {
            // An old daemon was still ending. Try again.
            Some(s) if s.success() => child = start()?,
            Some(_) => break,
            None => {}
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(Duration::from_millis(50));
    }
    let log = fs::read_to_string(&file).unwrap_or_default();
    let last = log.lines().last().unwrap_or("no reason given");
    bail!("the daemon did not start: {last} (log: {})", file.display())
}

/// Whether no daemon runs any more.
pub fn unlocked(lock: &Path) -> bool {
    fs::File::open(lock).is_ok_and(|f| Flock::lock(f, FlockArg::LockExclusiveNonblock).is_ok())
}
