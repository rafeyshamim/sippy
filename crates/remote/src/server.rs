use crate::{
    code,
    http::{self, Request},
    state::{Safe, now},
};
use anyhow::{Context, Result, bail};
use nix::{
    fcntl::{Flock, FlockArg},
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use serde_json::{Value, json};
use sippy_core::proto;
use sippy_daemon::Paths;
use std::{
    cell::RefCell, collections::HashMap, fs, io::Write, net::IpAddr, path::Path, rc::Rc, sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::{Semaphore, mpsc},
};
use tokio_rustls::{TlsAcceptor, rustls};

const DEVICE: &str = "__Host-sippy-device";
const SESSION: &str = "__Host-sippy-session";
/// After this time a new code is needed.
const SESSION_SECS: u64 = 12 * 3600;
const DEVICE_SECS: u64 = 400 * 86400;
const FAILS: u32 = 5;
const LOCKED_SECS: u64 = 900;
const HASTE: Duration = Duration::from_secs(10);
const CONNECTIONS: usize = 96;
/// Of these for one address, so that one computer cannot lock the phones out.
const EACH: usize = 24;
const STREAMS: usize = 8;

const PAGES: [(&str, &str, &str); 3] = [
    ("/", "text/html; charset=utf-8", include_str!("../page/index.html")),
    ("/app.js", "text/javascript; charset=utf-8", include_str!("../page/app.js")),
    ("/app.css", "text/css; charset=utf-8", include_str!("../page/app.css")),
];

struct Session {
    device: String,
    until: u64,
}

/// Dropping it ends the page's connection.
struct Stream {
    id: String,
    session: String,
    to: mpsc::Sender<String>,
}

struct Server {
    safe: Safe,
    paths: Paths,
    /// By the hash of the token. A restart ends them all.
    sessions: RefCell<HashMap<String, Session>>,
    /// Wrong codes per device, and until when it has to wait.
    fails: RefCell<HashMap<String, (u32, u64)>>,
    /// Open pages, oldest first.
    streams: RefCell<Vec<Stream>>,
}

fn lock_file(paths: &Paths) -> std::path::PathBuf {
    paths.runtime.join("remote.lock")
}

/// Runs until SIGTERM. Returns at once if it runs already.
pub async fn serve(paths: Paths, safe: Safe) -> Result<()> {
    let _ = nix::unistd::setsid();
    sippy_daemon::private_dir(&paths.runtime)?;
    let mut tries = 0;
    let mut lock = loop {
        let file = fs::OpenOptions::new().create(true).append(true).open(lock_file(&paths))?;
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(l) => break l,
            Err(_) if tries == 20 => return Ok(()),
            // Whoever asks whether we run holds the lock for a moment.
            Err(_) => tries += 1,
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    lock.set_len(0)?;

    // Autostart runs this also if nobody ever switched it on.
    if !safe.exists() {
        return Ok(());
    }
    let state = safe.read()?;
    if !state.on {
        return Ok(());
    }
    let (cert, key) = safe.tls()?;
    // The other choice brings a large C library, for protection against quantum computers.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.into()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(key).into(),
        )?;
    let tls = TlsAcceptor::from(Arc::new(config));
    let address = (state.bind, state.port);
    let listener = TcpListener::bind(address).await;
    let listener = listener.with_context(|| format!("cannot use port {}", state.port))?;
    // Written only now: with a number in the file, phones can come.
    write!(lock, "{}", std::process::id())?;
    let server = Rc::new(Server {
        safe,
        paths,
        sessions: RefCell::default(),
        fails: RefCell::default(),
        streams: RefCell::default(),
    });
    let slots = Arc::new(Semaphore::new(CONNECTIONS));
    let mut each: HashMap<IpAddr, Arc<Semaphore>> = HashMap::new();
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut hup = signal(SignalKind::hangup())?;
    loop {
        tokio::select! {
            c = listener.accept() => {
                let Ok((tcp, peer)) = c else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                if !nearby(peer.ip()) {
                    continue;
                }
                each.retain(|_, s| s.available_permits() < EACH);
                let own = each.entry(peer.ip()).or_insert_with(|| Arc::new(Semaphore::new(EACH)));
                let Ok(own) = own.clone().try_acquire_owned() else { continue };
                let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
                let (server, tls) = (server.clone(), tls.clone());
                tokio::task::spawn_local(async move {
                    let _slots = (slot, own);
                    if let Ok(Ok(s)) = tokio::time::timeout(HASTE, tls.accept(tcp)).await {
                        // A broken connection concerns nobody but the phone.
                        let _ = server.connection(s).await;
                    }
                });
            }
            _ = term.recv() => return Ok(()),
            _ = int.recv() => return Ok(()),
            _ = hup.recv() => {}
        }
    }
}

/// The process number of the running server.
pub fn running(paths: &Paths) -> Option<i32> {
    let file = lock_file(paths);
    if !file.exists() || sippy_daemon::unlocked(&file) {
        return None;
    }
    // The lock is held, so the number in it belongs to the server.
    fs::read_to_string(&file).ok()?.trim().parse().ok().filter(|p| *p > 1)
}

/// Ends a running server. `false`: there was none.
pub async fn stop(paths: &Paths) -> Result<bool> {
    let Some(pid) = running(paths) else { return Ok(false) };
    kill(Pid::from_raw(pid), Signal::SIGTERM)?;
    for _ in 0..100 {
        if running(paths) != Some(pid) {
            return Ok(true);
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    bail!("the page for phones does not end")
}

/// Only the own network: private addresses, and those that Tailscale uses.
fn nearby(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || (a == 100 && b & 0xc0 == 64)
        }
        IpAddr::V6(ip) => ip.is_loopback(),
    }
}

fn cookie(name: &str, value: &str, secs: u64) -> String {
    format!("{name}={value}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={secs}")
}

/// What a phone may ask for. Trust, opening a terminal program and ending sippy need the
/// laptop; so does "always".
fn allowed(r: proto::Request) -> Option<proto::Request> {
    use proto::Request::*;
    match r {
        Say { .. }
        | Interrupt
        | NewChat
        | TaskSay { .. }
        | TaskStop { .. }
        | TaskResume { .. }
        | Merge { .. }
        | Discard { .. }
        | Diff { .. }
        | Log { .. } => Some(r),
        Answer { id, allow, reason, .. } => Some(Answer { id, allow, always: false, reason }),
        Hello { .. } | Trust { .. } | Hold { .. } | Release { .. } | Projects | Shutdown => None,
    }
}

fn project_id(root: &Path) -> String {
    code::hash(&root.to_string_lossy())[..16].to_owned()
}

/// The projects as the page gets them.
fn shown(list: &[proto::ProjectInfo]) -> Value {
    let one = |p: &proto::ProjectInfo| json!({"id": project_id(&p.root), "name": p.name, "busy": p.busy, "waiting": p.waiting});
    list.iter().map(one).collect()
}

type Answer = (&'static str, Vec<String>, Value);

fn problem(status: &'static str, why: impl ToString) -> Answer {
    (status, Vec::new(), json!({"error": why.to_string()}))
}

impl Server {
    async fn connection(&self, mut s: impl AsyncRead + AsyncWrite + Unpin) -> Result<()> {
        let r = match tokio::time::timeout(HASTE, http::read(&mut s)).await? {
            Ok(r) => r,
            Err(e) => {
                let e = problem("400 Bad Request", e);
                return http::reply(
                    &mut s,
                    e.0,
                    "application/json",
                    &[],
                    e.2.to_string().as_bytes(),
                )
                .await;
            }
        };
        if r.method == "GET"
            && let Some(p) = PAGES.iter().find(|p| p.0 == r.path)
        {
            return http::reply(&mut s, "200 OK", p.1, &[], p.2.as_bytes()).await;
        }
        let (status, cookies, body) = match (&*r.method, &*r.path) {
            ("GET", "/api/events") => match self.who(&r) {
                Some((session, _)) => match self.events(&mut s, &r, session).await {
                    // The answer has begun already.
                    Ok(()) => return Ok(()),
                    Err(e) => problem("503 Service Unavailable", format!("{e:#}")),
                },
                None => problem("401 Unauthorized", "log in first"),
            },
            ("GET", "/api/state") => self.state(&r).await,
            ("POST", _) if !r.same_origin() => problem("403 Forbidden", "not from this page"),
            ("POST", path) => self.post(path, &r).await,
            _ => problem("404 Not Found", "nothing here"),
        };
        http::reply(&mut s, status, "application/json", &cookies, body.to_string().as_bytes()).await
    }

    /// The device, if it was paired and not removed since.
    fn device(&self, r: &Request) -> Option<String> {
        let token = Some(r.cookie(DEVICE)).filter(|t| !t.is_empty())?;
        self.safe.read().ok()?.device(token)?;
        Some(code::hash(token))
    }

    /// The session and its device, if both are good.
    fn who(&self, r: &Request) -> Option<(String, String)> {
        let device = self.device(r)?;
        let session = code::hash(r.cookie(SESSION));
        self.valid(&session, &device).then_some((session, device))
    }

    fn valid(&self, session: &str, device: &str) -> bool {
        let mut all = self.sessions.borrow_mut();
        all.retain(|_, s| s.until > now());
        all.get(session).is_some_and(|s| s.device == device)
    }

    fn new_session(&self, device: String) -> Result<String> {
        let token = code::token()?;
        let s = Session { device, until: now() + SESSION_SECS };
        self.sessions.borrow_mut().insert(code::hash(&token), s);
        Ok(cookie(SESSION, &token, SESSION_SECS))
    }

    async fn state(&self, r: &Request) -> Answer {
        let inside = self.who(r).is_some();
        let mut v = json!({"paired": self.device(r).is_some(), "in": inside, "host": crate::state::host_name()});
        if inside {
            match self.projects().await {
                Ok(p) => v["projects"] = shown(&p),
                Err(e) => return problem("503 Service Unavailable", format!("{e:#}")),
            }
        }
        ("200 OK", Vec::new(), v)
    }

    async fn post(&self, path: &str, r: &Request) -> Answer {
        let body: Value = serde_json::from_slice(&r.body).unwrap_or_default();
        let text = |k: &str| body[k].as_str().unwrap_or_default();
        match path {
            "/api/pair" => {
                let agent = r.header("user-agent");
                let names = ["iPhone", "iPad", "Android"];
                let name = names.into_iter().find(|n| agent.contains(n)).unwrap_or("browser");
                match self.safe.pair(text("token"), text("code"), name) {
                    Ok(token) => match self.new_session(code::hash(&token)) {
                        Ok(session) => {
                            let cookies = vec![cookie(DEVICE, &token, DEVICE_SECS), session];
                            ("200 OK", cookies, json!({}))
                        }
                        Err(e) => problem("500 Internal Server Error", e),
                    },
                    Err(e) => problem("403 Forbidden", e),
                }
            }
            "/api/login" => {
                let Some(device) = self.device(r) else {
                    return problem("401 Unauthorized", "this phone is not paired");
                };
                let (count, until) = self.fails.borrow().get(&device).copied().unwrap_or_default();
                if until > now() {
                    let min = (until - now()).div_ceil(60);
                    return problem(
                        "429 Too Many Requests",
                        format!("too many wrong codes; wait {min} minutes"),
                    );
                }
                match self
                    .safe
                    .use_code(text("code"))
                    .and_then(|()| self.new_session(device.clone()))
                {
                    Ok(session) => {
                        self.fails.borrow_mut().remove(&device);
                        ("200 OK", vec![session], json!({}))
                    }
                    Err(e) => {
                        let wait = if count + 1 >= FAILS { now() + LOCKED_SECS } else { 0 };
                        let count = if wait > 0 { 0 } else { count + 1 };
                        self.fails.borrow_mut().insert(device, (count, wait));
                        problem("403 Forbidden", e)
                    }
                }
            }
            "/api/logout" => {
                let session = code::hash(r.cookie(SESSION));
                self.sessions.borrow_mut().remove(&session);
                self.streams.borrow_mut().retain(|s| s.session != session);
                ("200 OK", vec![cookie(SESSION, "", 0)], json!({}))
            }
            "/api/send" => {
                let Some((session, _)) = self.who(r) else {
                    return problem("401 Unauthorized", "log in first");
                };
                let request = serde_json::from_value(body).ok().and_then(allowed);
                let Some(line) = request.and_then(|r| serde_json::to_string(&r).ok()) else {
                    return problem("400 Bad Request", "this needs the laptop");
                };
                let id = r.param("s");
                let to = {
                    let all = self.streams.borrow();
                    all.iter().find(|s| s.id == id && s.session == session).map(|s| s.to.clone())
                };
                match to {
                    Some(tx) if tx.send(line).await.is_ok() => ("200 OK", Vec::new(), json!({})),
                    _ => problem("409 Conflict", "the connection was renewed; try again"),
                }
            }
            _ => problem("404 Not Found", "nothing here"),
        }
    }

    async fn projects(&self) -> Result<Vec<proto::ProjectInfo>> {
        let mut s = sippy_daemon::connect(&self.paths).await?;
        s.write_all(format!("{}\n", serde_json::to_string(&proto::Request::Projects)?).as_bytes())
            .await?;
        let mut line = String::new();
        tokio::time::timeout(HASTE, BufReader::new(s).read_line(&mut line)).await??;
        match serde_json::from_str(&line)? {
            proto::Reply::Projects { list } => Ok(list),
            proto::Reply::Error { text } => bail!("{text}"),
            _ => bail!("unexpected answer from the daemon"),
        }
    }

    /// Everything the daemon says about one project, until the phone goes away.
    async fn events(
        &self,
        s: &mut (impl AsyncWrite + Unpin),
        r: &Request,
        session: String,
    ) -> Result<()> {
        let device = self.device(r).context("log in first")?;
        // Only projects that were trusted at the laptop are in the list.
        let list = self.projects().await?;
        let project = list.into_iter().find(|p| project_id(&p.root) == r.param("p"));
        let cwd = project.context("this project is not known")?.root;
        let (from, mut to) = sippy_daemon::connect(&self.paths).await?.into_split();
        let version = env!("CARGO_PKG_VERSION").into();
        let hello = serde_json::to_string(&proto::Request::Hello { version, cwd })?;
        to.write_all(format!("{hello}\n").as_bytes()).await?;
        let id = code::hex(&code::random::<16>()?);
        let (tx, mut rx) = mpsc::channel(16);
        http::stream(s).await?;
        {
            // A phone that lost its network leaves dead connections behind; the oldest goes.
            let mut all = self.streams.borrow_mut();
            if all.len() >= STREAMS {
                all.remove(0);
            }
            all.push(Stream { id: id.clone(), session: session.clone(), to: tx });
        }
        let mut lines = BufReader::new(from).lines();
        let mut tick = tokio::time::interval(Duration::from_secs(15));
        let work = async {
            s.write_all(format!("event: stream\ndata: {id}\n\n").as_bytes()).await?;
            loop {
                let text = tokio::select! {
                    l = lines.next_line() => {
                        let Some(l) = l? else { return Ok(()) };
                        format!("data: {l}\n\n")
                    }
                    l = rx.recv() => {
                        let Some(l) = l else { return Ok(()) };
                        to.write_all(format!("{l}\n").as_bytes()).await?;
                        continue;
                    }
                    _ = tick.tick() => {
                        let paired = self.safe.read()?.devices.iter().any(|d| d.is(&device));
                        if !paired || !self.valid(&session, &device) {
                            return Ok(());
                        }
                        // A sign of life too: without one the page connects again.
                        format!("event: projects\ndata: {}\n\n", shown(&self.projects().await?))
                    }
                };
                let send = async {
                    s.write_all(text.as_bytes()).await?;
                    s.flush().await
                };
                tokio::time::timeout(HASTE, send).await??;
            }
        };
        let _: Result<()> = work.await;
        self.streams.borrow_mut().retain(|s| s.id != id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_own_network() {
        for ip in
            ["192.168.1.5", "10.0.0.1", "172.20.10.2", "100.100.1.1", "127.0.0.1", "169.254.1.1"]
        {
            assert!(nearby(ip.parse().unwrap()), "{ip}");
        }
        for ip in
            ["8.8.8.8", "172.32.0.1", "100.128.0.1", "192.169.0.1", "2001:db8::1", "::ffff:8.8.8.8"]
        {
            assert!(!nearby(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn some_things_need_the_laptop() {
        use proto::Request::*;
        for r in [
            Trust { yes: true },
            Hold { task: None },
            Shutdown,
            Projects,
            Hello { version: "".into(), cwd: "/".into() },
        ] {
            assert!(allowed(r).is_none());
        }
        let a = allowed(Answer { id: "q".into(), allow: true, always: true, reason: "".into() });
        assert!(matches!(a, Some(Answer { allow: true, always: false, .. })));
    }
}
