//! The page for phones over real TLS, and autostart with an imitated systemctl.

use super::*;
use sippy_remote::Safe;
use std::{
    io::Read,
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::Arc,
};
use tokio_rustls::rustls::{
    ClientConfig, ClientConnection, RootCertStore, StreamOwned, crypto::ring,
};

#[path = "page.rs"]
mod browser;

struct Phone {
    port: u16,
    tls: Arc<ClientConfig>,
    cookies: Vec<(String, String)>,
    origin: String,
}

struct Page {
    safe: Safe,
    server: Child,
    port: u16,
}

type Tls = StreamOwned<ClientConnection, TcpStream>;

impl World {
    fn page(&self) -> Page {
        let safe = sippy_remote::safe(&self.dir.join("data/sippy"));
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        safe.create(Ipv4Addr::LOCALHOST, port).unwrap();
        safe.update(|s| s.on = true).unwrap();
        let server = self.command().args(["remote", "serve"]).spawn().unwrap();
        let end = Instant::now() + LIMIT;
        while TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
            assert!(Instant::now() < end, "no page");
            std::thread::sleep(Duration::from_millis(5));
        }
        Page { safe, server, port }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        if let Ok(None) = self.server.try_wait() {
            let _ = Command::new("kill").arg(self.server.id().to_string()).status();
        }
        let _ = self.server.wait();
    }
}

impl Page {
    /// The certificate of the page is checked, as after "visit this website".
    fn phone(&self) -> Phone {
        let mut roots = RootCertStore::empty();
        roots.add(self.safe.tls().unwrap().0.into()).unwrap();
        #[allow(deprecated)]
        let provider = Arc::new(ring::default_provider());
        let tls = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let origin = format!("https://localhost:{}", self.port);
        Phone { port: self.port, tls: Arc::new(tls), cookies: Vec::new(), origin }
    }

    /// What Passwords shows. Codes work once, so a second login takes the next one.
    fn code(&self, later: u64) -> String {
        self.safe.read().unwrap().code_at(sippy_remote::now() + 30 * later)
    }

    fn paired(&self) -> Phone {
        let mut p = self.phone();
        let token = self.safe.new_pairing().unwrap();
        let r = p.post("/api/pair", json!({"token": token, "code": self.code(0)}));
        assert_eq!(r.0, 200, "{}", r.1);
        p
    }
}

impl Phone {
    fn open(&self, method: &str, path: &str, body: &str) -> Tls {
        let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).unwrap();
        tcp.set_read_timeout(Some(LIMIT)).unwrap();
        let c = ClientConnection::new(self.tls.clone(), "localhost".try_into().unwrap()).unwrap();
        let mut s = StreamOwned::new(c, tcp);
        let cookies: Vec<_> = self.cookies.iter().map(|c| format!("{}={}", c.0, c.1)).collect();
        write!(
            s,
            "{method} {path} HTTP/1.1\r\nHost: localhost:{}\r\nOrigin: {}\r\nCookie: {}\r\n\
             User-Agent: iPhone\r\nContent-Length: {}\r\n\r\n{body}",
            self.port,
            self.origin,
            cookies.join("; "),
            body.len()
        )
        .unwrap();
        s
    }

    fn call(&mut self, method: &str, path: &str, body: &str) -> (u16, String) {
        let mut all = String::new();
        self.open(method, path, body).read_to_string(&mut all).unwrap();
        let (head, body) = all.split_once("\r\n\r\n").unwrap();
        for c in head.lines().filter_map(|l| l.strip_prefix("Set-Cookie: ")) {
            for part in ["__Host-", "Secure", "HttpOnly", "SameSite=Strict", "Path=/;"] {
                assert!(c.contains(part), "{c}");
            }
            let (name, value) = c.split(';').next().unwrap().split_once('=').unwrap();
            self.cookies.retain(|o| o.0 != name);
            self.cookies.push((name.into(), value.into()));
        }
        (head.split(' ').nth(1).unwrap().parse().unwrap(), body.into())
    }

    fn get(&mut self, path: &str) -> (u16, String) {
        self.call("GET", path, "")
    }

    fn post(&mut self, path: &str, body: Value) -> (u16, String) {
        self.call("POST", path, &body.to_string())
    }

    fn projects(&mut self) -> Vec<Value> {
        let r = self.get("/api/state");
        let v: Value = serde_json::from_str(&r.1).unwrap();
        v["projects"].as_array().unwrap_or_else(|| panic!("{v}")).clone()
    }

    fn live(&mut self) -> Live {
        let id = self.projects()[0]["id"].as_str().unwrap().to_owned();
        let mut l = Live {
            r: BufReader::new(self.open("GET", &format!("/api/events?p={id}"), "")),
            id: String::new(),
        };
        l.id = l.line("data: ");
        l
    }

    fn send(&mut self, l: &Live, r: Request) -> (u16, String) {
        self.post(&format!("/api/send?s={}", l.id), serde_json::to_value(r).unwrap())
    }
}

/// An open page.
struct Live {
    r: BufReader<Tls>,
    id: String,
}

impl Live {
    fn line(&mut self, start: &str) -> String {
        loop {
            let mut l = String::new();
            assert!(self.r.read_line(&mut l).unwrap() > 0, "the stream ended");
            if let Some(l) = l.strip_prefix(start) {
                return l.trim_end().into();
            }
        }
    }

    fn until(&mut self, f: impl Fn(&Reply) -> bool) -> Reply {
        let end = Instant::now() + LIMIT;
        while Instant::now() < end {
            let line = self.line("");
            if line == "event: projects" {
                self.line("data: ");
            }
            let Some(line) = line.strip_prefix("data: ") else { continue };
            let r = serde_json::from_str(line).unwrap();
            if f(&r) {
                return r;
            }
        }
        panic!("did not come");
    }

    /// The server closes it.
    fn ends(mut self) {
        let mut rest = Vec::new();
        let r = self.r.read_to_end(&mut rest);
        // A cut without a TLS goodbye is an end too; a timeout is not.
        assert!(r.is_ok() || r.unwrap_err().kind() == std::io::ErrorKind::UnexpectedEof);
    }
}

#[test]
fn working_from_a_phone() {
    let w = World::new("checks = []");
    let mut laptop = w.trusted();
    let page = w.page();
    let mut p = page.paired();
    assert_eq!(p.projects()[0]["name"], "projekt ü");
    let mut l = p.live();
    assert_eq!(l.line("event: "), "projects", "a sign of life");
    let mut l = p.live();
    l.until(|r| matches!(r, Reply::Welcome(w) if w.trusted));
    assert_eq!(p.send(&l, Request::Say { text: "hello from outside".into() }).0, 200);
    // Both see the same conversation.
    let mine = |r: &Reply| matches!(r, Reply::Item(i) if i.text == "hello from outside");
    l.until(mine);
    laptop.until(mine);
    l.until(|r| matches!(r, Reply::Busy { on: false }));

    // Yes means once, whatever the phone says.
    p.send(&l, Request::Say { text: "ask".into() });
    let Reply::Approval(a) = l.until(|r| matches!(r, Reply::Approval(_))) else { unreachable!() };
    assert_eq!(p.projects()[0]["waiting"], 1);
    let yes = Request::Answer { id: a.id, allow: true, always: true, reason: String::new() };
    assert_eq!(p.send(&l, yes).0, 200);
    l.until(|r| matches!(r, Reply::ApprovalGone { .. }));
    l.until(|r| matches!(r, Reply::Busy { on: false }));
    p.send(&l, Request::Say { text: "ask".into() });
    l.until(|r| matches!(r, Reply::Approval(_)));

    // These need the laptop.
    for r in [Request::Shutdown, Request::Trust { yes: true }, Request::Hold { task: None }] {
        assert_eq!(p.send(&l, r).0, 400);
    }
    assert_eq!(p.post("/api/logout", json!({})).0, 200);
    l.ends();
    assert_eq!(p.get("/api/events?p=x").0, 401);
}

#[test]
fn strangers_stay_outside() {
    let w = World::new("checks = []");
    let mut laptop = w.trusted();
    let page = w.page();
    let mut p = page.phone();
    for path in ["/", "/app.js", "/app.css"] {
        assert_eq!(p.get(path).0, 200);
    }
    let state = p.get("/api/state").1;
    assert!(!state.contains("projekt") && state.contains("\"in\":false"), "{state}");
    assert_eq!(p.get("/api/events?p=x").0, 401);
    assert_eq!(p.post("/api/send?s=x", json!({"t": "say", "text": "x"})).0, 401);
    // Without pairing a right code is worth nothing.
    assert_eq!(p.post("/api/login", json!({"code": page.code(0)})).0, 401);
    let token = page.safe.new_pairing().unwrap();
    assert_eq!(p.post("/api/pair", json!({"token": "0".repeat(64), "code": page.code(0)})).0, 403);
    // Five wrong codes end the pairing.
    for _ in 0..5 {
        assert_eq!(p.post("/api/pair", json!({"token": token, "code": "x"})).0, 403);
    }
    assert_eq!(p.post("/api/pair", json!({"token": token, "code": page.code(0)})).0, 403);

    // Another site in the phone's browser.
    let mut p = page.paired();
    let l = p.live();
    p.origin = "https://evil.example".into();
    assert_eq!(p.send(&l, Request::Say { text: "from evil".into() }).0, 403);
    laptop.say("only this");
    let first = laptop.until(|r| matches!(r, Reply::Item(_)));
    assert!(matches!(first, Reply::Item(i) if i.text == "only this"));

    // Another phone cannot use this one's page.
    let mut other = page.phone();
    let token = page.safe.new_pairing().unwrap();
    let r = other.post("/api/pair", json!({"token": token, "code": page.code(1)}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(other.send(&l, Request::Interrupt).0, 409);
}

#[test]
fn logging_in_again() {
    let w = World::new("checks = []");
    w.trusted();
    let page = w.page();
    let mut p = page.paired();
    p.post("/api/logout", json!({}));
    // The code of the pairing is used up, and so are older ones.
    let used = page.safe.read().unwrap().code_at(sippy_remote::now() - 30);
    assert_eq!(p.post("/api/login", json!({"code": used})).0, 403);
    assert_eq!(p.post("/api/login", json!({"code": page.code(1)})).0, 200);
    assert_eq!(p.projects().len(), 1);
    p.post("/api/logout", json!({}));
    for _ in 0..5 {
        assert_eq!(p.post("/api/login", json!({"code": "x"})).0, 403);
    }
    assert_eq!(p.post("/api/login", json!({"code": "x"})).0, 429);
}

#[test]
fn a_code_on_the_page_starts_sippy() {
    let mut w = World::new("checks = []");
    w.trusted();
    let page = w.page();
    let mut p = page.paired();
    p.post("/api/logout", json!({}));
    let mut d = w.daemon.take().unwrap();
    assert!(Command::new("kill").arg(d.id().to_string()).status().unwrap().success());
    d.wait().unwrap();
    assert!(!w.socket().exists());

    // Without a code nothing starts.
    p.get("/");
    p.get("/api/state");
    assert_eq!(p.post("/api/login", json!({"code": "x"})).0, 403);
    assert!(!w.socket().exists());
    assert_eq!(p.post("/api/login", json!({"code": page.code(1)})).0, 200);
    let mut l = p.live();
    p.send(&l, Request::Say { text: "echo awake".into() });
    l.until(|r| matches!(r, Reply::Item(i) if i.kind == ItemKind::Assistant && i.text == "awake"));
    assert!(w.command().arg("stop").output().unwrap().status.success());
}

#[test]
fn many_dead_pages_do_not_lock_a_phone_out() {
    let w = World::new("checks = []");
    w.trusted();
    let page = w.page();
    let mut p = page.paired();
    let mut all: Vec<_> = (0..9).map(|_| p.live()).collect();
    all.remove(0).ends();
    let mut last = all.pop().unwrap();
    assert_eq!(p.send(&last, Request::Say { text: "still fine".into() }).0, 200);
    last.until(|r| matches!(r, Reply::Item(i) if i.text == "still fine"));
}

#[test]
fn one_computer_cannot_take_all_connections() {
    let w = World::new("checks = []");
    let page = w.page();
    // Another address in the network opens many and says nothing.
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let _idle: Vec<_> = runtime.block_on(async {
        let mut all = Vec::new();
        for _ in 0..60 {
            let s = tokio::net::TcpSocket::new_v4().unwrap();
            s.bind("127.0.0.9:0".parse().unwrap()).unwrap();
            all.push(s.connect((Ipv4Addr::LOCALHOST, page.port).into()).await.unwrap());
        }
        all
    });
    assert_eq!(page.phone().get("/").0, 200);
}

#[test]
fn stop_and_off_and_on() {
    let mut w = World::new("checks = []");
    w.trusted();
    let mut page = w.page();
    let mut p = page.paired();
    let run = |args: &[&str]| {
        let o = w.command().args(args).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let r = run(&["remote", "off"]);
    assert!(r.0, "{}", r.1);
    assert!(page.server.wait().unwrap().success());
    // Off is off, also for autostart.
    assert!(run(&["remote", "serve"]).0);
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, page.port)).is_err());
    // The setup shows secrets, so it wants a terminal.
    assert!(!run(&["remote"]).0);
    let r = run(&["remote", "on"]);
    assert!(r.0 && r.1.contains(".local:"), "{}", r.1);
    // The phone is remembered, its session is not.
    assert!(p.get("/api/state").1.contains("\"paired\":true"));
    let r = run(&["stop"]);
    assert!(r.0 && r.1.contains("stopped"), "{}", r.1);
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, page.port)).is_err());
    w.daemon.take().unwrap().wait().unwrap();

    let mode = |f: &str| fs::metadata(page.safe.0.join(f)).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(""), mode("state.json"), mode("key.der")), (0o700, 0o600, 0o600));
}

#[test]
fn autostart_asks_and_writes_only_two_files() {
    let w = World::new("checks = []");
    // Not in a build folder, and in a path that systemd must read correctly.
    let bin = w.dir.join("my 100% bin");
    fs::create_dir(&bin).unwrap();
    let log = w.dir.join("systemctl.log");
    let script = w.dir.join("script");
    let broken = w.dir.join("broken");
    let text = format!(
        "#!/bin/sh\necho \"$*\" >> '{}'\ntest ! -e '{}'\n",
        log.display(),
        broken.display()
    );
    fs::write(&script, text).unwrap();
    // Another program copies them. If this one did, a test that starts a process at the same
    // time could keep the new file open for writing, and then it cannot be started.
    for (from, to) in [(sippy(), "sippy"), (script, "systemctl")] {
        let s = Command::new("install").arg("-m755").arg(from).arg(bin.join(to)).status();
        assert!(s.unwrap().success());
    }
    let run = |exe: &Path, what: &str, answer: &str| {
        let mut c = w.command();
        let mut c2 = Command::new(exe);
        c2.envs(c.get_envs().filter_map(|(k, v)| Some((k, v?)))).current_dir(&w.dir);
        c = c2;
        c.env("PATH", format!("{}:/usr/bin:/bin", bin.display()));
        c.args(["autostart", what])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut c = c.spawn().unwrap();
        let _ = c.stdin.take().unwrap().write_all(answer.as_bytes());
        let o = c.wait_with_output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let exe = bin.join("sippy");
    let dir = w.dir.join("config/systemd/user");
    let files = || fs::read_dir(&dir).map_or(0, |d| d.count());

    for no in ["", "\n", "n\n"] {
        let r = run(&exe, "on", no);
        assert!(r.0 && r.1.contains("Nothing changed"), "{}", r.1);
    }
    assert!(!run(&sippy(), "on", "y\n").0, "a build folder is no place to start from");
    assert!(files() == 0 && !log.exists());

    assert!(run(&exe, "on", "y\n").0);
    assert_eq!(files(), 2);
    let said = fs::read_to_string(&log).unwrap();
    assert_eq!(
        said,
        "--user daemon-reload\n--user enable --now sippy.service sippy-remote.service\n"
    );
    let units = ["sippy.service", "sippy-remote.service"].map(|u| dir.join(u));
    // Without a login there is no such folder, as in CI.
    let mut verify = Command::new("systemd-analyze");
    verify.env("XDG_RUNTIME_DIR", w.dir.join("run")).args(["--user", "verify"]).args(&units);
    if let Ok(o) = verify.output() {
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }

    assert!(run(&exe, "off", "n\n").0 && files() == 2);
    assert!(run(&exe, "off", "y\n").0 && files() == 0);
    // A systemctl that fails leaves nothing half done, and "off" still works.
    fs::write(&broken, "").unwrap();
    assert!(!run(&exe, "on", "y\n").0);
    assert_eq!(files(), 0, "autostart failed but its files stayed");
    fs::remove_file(&broken).unwrap();
    assert!(run(&exe, "on", "y\n").0);
    fs::write(&broken, "").unwrap();
    assert!(!run(&exe, "on", "y\n").0 && files() == 2, "it was on before");
    let wants = dir.join("default.target.wants");
    fs::create_dir(&wants).unwrap();
    std::os::unix::fs::symlink(&units[1], wants.join("sippy-remote.service")).unwrap();
    // Also when one file is gone already.
    fs::remove_file(&units[0]).unwrap();
    let r = run(&exe, "off", "y\n");
    assert!(r.0 && !units[1].exists() && fs::read_dir(&wants).unwrap().count() == 0, "{}", r.1);
    fs::remove_dir(&wants).unwrap();
    fs::remove_file(&broken).unwrap();

    // Somebody else's file stays, whatever is in it.
    for text in [&b"[Unit]\n"[..], b"# caf\xe9\n"] {
        fs::write(&units[0], text).unwrap();
        assert!(!run(&exe, "on", "y\n").0 && fs::read(&units[0]).unwrap() == text);
    }
}
