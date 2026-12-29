//! Alerts with imitated servers for Telegram and Gmail, over real TLS. Nothing real is reached:
//! curl is led to this computer, and it trusts only the certificate made here.

use super::*;
use nix::sys::termios::{LocalFlags, tcgetattr};
use sippy_daemon::alerts::{Email, Keys, Secret, Settings, Telegram};
use std::{
    io::Read,
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex, MutexGuard},
};
use tokio_rustls::rustls::{
    ServerConfig, ServerConnection, StreamOwned, crypto::ring, pki_types::PrivatePkcs8KeyDer,
};

const TOKEN: &str = "110201543:BBHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw";
const PASSWORD: &str = "abcdefghijklmnop";
const ME: &str = "me@example.org";

type Tls = BufReader<StreamOwned<ServerConnection, TcpStream>>;

#[derive(Default)]
struct Seen {
    /// Bodies of `sendMessage`.
    messages: Vec<Value>,
    /// Requests to Telegram with a wrong token or while it refuses.
    refused: usize,
    /// All that came after DATA.
    mails: Vec<String>,
    login: String,
    /// What people wrote to the bot.
    updates: Vec<Value>,
    refuse: bool,
    silent: bool,
}

struct Outside {
    telegram: u16,
    mail: u16,
    ca: PathBuf,
    seen: Arc<Mutex<Seen>>,
}

fn pipe(program: &str, args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut c = Command::new(program);
    let mut c = c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    c.stdin.take().unwrap().write_all(input).unwrap();
    c.wait_with_output().unwrap().stdout
}

fn decode(text: &str) -> String {
    String::from_utf8(pipe("base64", &["-d"], text.as_bytes())).unwrap()
}

fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + LIMIT;
    loop {
        if let Some(t) = f() {
            return t;
        }
        assert!(Instant::now() < end, "did not come: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

impl Outside {
    fn new(w: &World) -> Self {
        let names = vec!["api.telegram.org".into(), "smtp.gmail.com".into()];
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(names).unwrap().self_signed(&key).unwrap();
        let ca = w.dir.join("ca.pem");
        let text = String::from_utf8(pipe("base64", &["-w64"], cert.der())).unwrap();
        fs::write(&ca, format!("-----BEGIN CERTIFICATE-----\n{text}-----END CERTIFICATE-----\n"))
            .unwrap();
        #[allow(deprecated)]
        let provider = Arc::new(ring::default_provider());
        let key = PrivatePkcs8KeyDer::from(key.serialize_der()).into();
        let tls = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], key)
            .unwrap();
        let (tls, seen) = (Arc::new(tls), Arc::new(Mutex::new(Seen::default())));
        let serve = |f: fn(&mut Tls, &Mutex<Seen>) -> Option<()>| {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let (tls, seen) = (tls.clone(), seen.clone());
            std::thread::spawn(move || {
                for c in l.incoming().flatten() {
                    let (tls, seen) = (tls.clone(), seen.clone());
                    std::thread::spawn(move || {
                        let tls = ServerConnection::new(tls).unwrap();
                        f(&mut BufReader::new(StreamOwned::new(tls, c)), &seen)
                    });
                }
            });
            port
        };
        Self { telegram: serve(telegram), mail: serve(gmail), ca, seen }
    }

    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap()
    }

    fn lead(&self, c: &mut Command) {
        c.env("SIPPY_TEST_TELEGRAM", self.telegram.to_string());
        c.env("SIPPY_TEST_MAIL", self.mail.to_string()).env("CURL_CA_BUNDLE", &self.ca);
    }

    /// The lines of all messages, without the invisible signs. An answer that took long on a
    /// busy computer is a fair message too, but not what these tests are about.
    fn lines(&self) -> Vec<String> {
        let seen = self.seen();
        let texts = seen.messages.iter().map(|m| m["text"].as_str().unwrap());
        let lines = texts.flat_map(str::lines).map(|l| l.replace('\u{2060}', ""));
        lines.filter(|l| !l.contains("finished its answer")).collect()
    }
}

fn telegram(s: &mut Tls, seen: &Mutex<Seen>) -> Option<()> {
    let mut first = String::new();
    s.read_line(&mut first).ok()?;
    let mut size = 0;
    loop {
        let mut l = String::new();
        s.read_line(&mut l).ok()?;
        if let Some(n) = l.strip_prefix("Content-Length: ") {
            size = n.trim().parse().ok()?;
        }
        if l == "\r\n" {
            break;
        }
    }
    let mut body = vec![0; size];
    s.read_exact(&mut body).ok()?;
    let body: Value = serde_json::from_slice(&body).ok()?;
    let method = first.strip_prefix(&format!("POST /bot{TOKEN}/"))?.split(' ').next()?.to_owned();
    let mut all = seen.lock().unwrap();
    let (code, answer) = if all.refuse {
        all.refused += 1;
        (401, json!({"ok": false, "error_code": 401, "description": "Unauthorized"}))
    } else {
        let result = match &*method {
            "getMe" => json!({"id": 1, "is_bot": true, "username": "fake_sippy_bot"}),
            "getUpdates" => {
                let from = body["offset"].as_i64()?;
                let new = all.updates.iter().filter(|u| u["update_id"].as_i64() >= Some(from));
                new.cloned().collect()
            }
            "sendMessage" => {
                all.messages.push(body);
                json!({})
            }
            _ => return None,
        };
        (200, json!({"ok": true, "result": result}))
    };
    let silent = all.silent;
    drop(all);
    while silent && seen.lock().unwrap().silent {
        pause(10);
    }
    if silent {
        return None;
    }
    if method == "getUpdates" {
        pause(30);
    }
    let answer = answer.to_string();
    let head = format!("HTTP/1.1 {code} X\r\nContent-Length: {}\r\n", answer.len());
    write!(s.get_mut(), "{head}Connection: close\r\n\r\n{answer}").ok()?;
    s.get_mut().flush().ok()
}

fn gmail(s: &mut Tls, seen: &Mutex<Seen>) -> Option<()> {
    fn say(s: &mut Tls, t: &str) -> Option<()> {
        write!(s.get_mut(), "{t}\r\n").and_then(|()| s.get_mut().flush()).ok()
    }
    fn line(s: &mut Tls) -> Option<String> {
        let mut l = String::new();
        s.read_line(&mut l).ok().filter(|n| *n > 0)?;
        Some(l)
    }
    say(s, "220 fake")?;
    loop {
        let l = line(s)?;
        match l.split_whitespace().next()? {
            "EHLO" => {
                assert_eq!(l, "EHLO localhost\r\n", "this computer's name is private");
                say(s, "250-fake\r\n250-8BITMIME\r\n250 AUTH PLAIN")?;
            }
            "AUTH" => {
                say(s, "334 ")?;
                let login = decode(line(s)?.trim()).replace('\0', " ");
                let good = login == format!(" {ME} {PASSWORD}");
                seen.lock().unwrap().login = login;
                say(s, if good { "235 welcome" } else { "535 5.7.8 not accepted" })?;
            }
            "DATA" => {
                say(s, "354 go on")?;
                let mut mail = String::new();
                loop {
                    let l = line(s)?;
                    if l == ".\r\n" {
                        break;
                    }
                    mail += &l;
                }
                seen.lock().unwrap().mails.push(mail);
                say(s, "250 taken")?;
            }
            "QUIT" => return say(s, "221 bye"),
            "MAIL" | "RCPT" => {
                assert!(l.contains(&format!("<{ME}>")), "{l}");
                say(s, "250 fine")?;
            }
            _ => say(s, "500 what?")?,
        }
    }
}

/// Subject and text.
fn read_mail(mail: &str) -> (String, String) {
    let (head, body) = mail.split_once("\r\n\r\n").unwrap();
    let head = head.replace("\r\n ", " ");
    let names: Vec<_> = head.lines().map(|l| l.split_once(':').unwrap().0).collect();
    assert_eq!(names, ["Content-Type", "Mime-Version", "From", "To", "Date", "Subject"], "{head}");
    let subject = head.lines().find_map(|l| l.strip_prefix("Subject: ")).unwrap();
    let words = subject.split(' ').map(|w| w.strip_prefix("=?utf-8?B?").unwrap());
    let subject = words.map(|w| decode(w.strip_suffix("?=").unwrap())).collect::<String>();
    let (part, body) = body.split_once("\r\n\r\n").unwrap();
    assert!(part.contains("text/plain; charset=utf-8"), "{part}");
    assert!(part.contains("Content-Transfer-Encoding: base64"), "{part}");
    let text = decode(&body.split("\r\n--").next().unwrap().replace("\r\n", ""));
    (subject.replace('\u{2060}', ""), text.replace('\u{2060}', ""))
}

fn settings(telegram: bool, email: bool) -> Settings {
    let token = Secret::token(TOKEN).unwrap();
    let password = Secret::app_password(PASSWORD).unwrap();
    let t = Telegram { token, bot: "fake_sippy_bot".into(), chat: 42, refused: false };
    let e = Email { address: ME.into(), password, refused: false };
    Settings { on: true, telegram: telegram.then_some(t), email: email.then_some(e) }
}

impl World {
    fn keys(&self) -> Keys {
        Keys::new(&self.dir.join("data/sippy"))
    }

    /// Starts the daemon again, with alerts after this time.
    fn alerting(&mut self, out: &Outside, secs: f64, s: Settings) -> Client {
        self.kill();
        let config = format!("min_free_gb = 0\nalert_after_minutes = {}\n", secs / 60.0);
        fs::write(self.dir.join("config/sippy/config.toml"), config).unwrap();
        self.keys().update(|old| *old = s).unwrap();
        let mut c = self.command();
        out.lead(&mut c);
        let log = fs::File::create(self.dir.join("log")).unwrap();
        self.daemon = Some(c.arg("daemon").stderr(log).spawn().unwrap());
        self.trusted()
    }

    fn log(&self) -> String {
        let log = fs::read_to_string(self.dir.join("log")).unwrap();
        assert!(!log.contains("BBHd") && !log.contains(PASSWORD), "{log}");
        log
    }

    fn alerts(&self, out: &Outside, args: &[&str]) -> (bool, String) {
        let mut c = self.command();
        out.lead(&mut c);
        let o = c.arg("alerts").args(args).output().unwrap();
        let text = [o.stdout, o.stderr].map(|t| String::from_utf8(t).unwrap()).concat();
        assert!(!text.contains("BBHd") && !text.contains(PASSWORD), "{text}");
        (o.status.success(), text)
    }
}

#[test]
fn a_question_nobody_answers_becomes_one_message() {
    let mut w = World::new("");
    let out = Outside::new(&w);
    let mut c = w.alerting(&out, 1.2, settings(true, true));
    // Answered in time.
    c.create("script ask rm private.txt ; ask rm other.txt");
    let a = c.approval();
    c.decide(&a, true, false, "");
    // Not answered, although a client is there and even busy.
    c.approval();
    pause(700);
    c.say("echo x");
    wait_for("a message", || out.lines().first().cloned());
    pause(1800);
    assert_eq!(out.lines(), ["projekt ü: T1 “Change a file” asks for a permission"]);
    let seen = out.seen();
    assert!(seen.mails.is_empty() && !format!("{:?}", seen.messages).contains("private"));
    let m = &seen.messages[0];
    assert!(m["chat_id"] == 42 && m.get("parse_mode").is_none(), "{m}");
    drop(seen);
    assert_eq!(w.log(), "");
}

#[test]
fn an_ended_task_is_news_only_when_nobody_is_there() {
    let mut w = World::new("");
    let out = Outside::new(&w);
    let mut c = w.alerting(&out, 1.2, settings(true, false));
    c.create("write b.txt x");
    c.task(1, TaskState::Ready);
    c.send(Request::Diff { task: 1 });
    pause(1800);
    assert!(out.lines().is_empty(), "{:?}", out.lines());
    // A title that tries everything, and a second task that ends at nearly the same time.
    let title = r#"x" \" \n url="http://evil.example" <b>*a*</b> @evil_bot [l](t.me/x) #1"#;
    let args = json!({"title": format!("{title}\r\nBcc: a@b.cd"), "prompt": "write c.txt x"});
    c.say(&format!("call task_create {args}"));
    c.say("call task_create {\"title\":\"Fail\",\"prompt\":\"limit\"}");
    c.task(3, TaskState::Paused);
    let want = [
        format!("projekt ü: T2 “{title} B…” is ready to merge"),
        "The limit of your plan is reached".into(),
        "projekt ü: T3 “Fail” is paused and waits for you".into(),
    ];
    let got = wait_for("three lines", || Some(out.lines()).filter(|l| l.len() > 2));
    assert_eq!(got, want);
    let raw = out.seen().messages[0]["text"].as_str().unwrap().to_owned();
    assert!(!raw.contains("evil.example") && !raw.contains("@evil"), "a link: {raw}");
    pause(1500);
    assert_eq!(out.lines().len(), 3);
}

#[test]
fn mail_takes_over_and_a_wrong_token_is_told_once() {
    let mut w = World::new("");
    let out = Outside::new(&w);
    out.seen().refuse = true;
    let mut c = w.alerting(&out, 0.3, settings(true, true));
    let args =
        json!({"title": "a\r\nBcc: evil@example.org\r\n\r\nüb.er", "prompt": "write b.txt x"});
    c.say(&format!("call task_create {args}"));
    let told = |r: &Reply| matches!(r, Reply::Item(i) if i.text.contains("sippy alerts telegram"));
    let Reply::Item(i) = c.until(told) else { unreachable!() };
    assert!(i.kind == ItemKind::Error && i.text.contains("does not know this token"), "{i:?}");
    let find = |id: &str| {
        let mails = out.seen().mails.clone();
        mails.iter().map(|m| read_mail(m)).find(|m| m.1.contains(id))
    };
    let (subject, text) = wait_for("a mail", || find("T1"));
    let line = "projekt ü: T1 “a Bcc: evil@example.org üb.er” is ready to merge";
    assert!(text.contains(line) && subject.starts_with("sippy: projekt ü: "), "{subject}|{text}");
    assert_eq!(out.seen().login, format!(" {ME} {PASSWORD}"));
    // From now on only mail, and no second complaint.
    c.create("write c.txt x");
    wait_for("the next mail", || find("T2"));
    assert_eq!(out.seen().refused, 1);
    assert_eq!(
        w.client().hello.items.iter().filter(|i| i.text.contains("sippy alerts")).count(),
        1
    );
    assert!(w.keys().read().unwrap().telegram.unwrap().refused);
    assert!(w.alerts(&out, &[]).1.contains("DOES NOT WORK"));
    // A test that works takes the mark away.
    out.seen().refuse = false;
    let r = w.alerts(&out, &["test"]);
    assert!(r.0 && r.1.matches("sent").count() == 2, "{}", r.1);
    assert!(!w.keys().read().unwrap().telegram.unwrap().refused);
    w.log();
}

#[test]
fn without_a_network_it_tries_four_times_and_writes_one_line() {
    let mut w = World::new("");
    let mut out = Outside::new(&w);
    // It hangs up at once.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    out.telegram = l.local_addr().unwrap().port();
    let count = Arc::new(Mutex::new(0));
    let tries = count.clone();
    std::thread::spawn(move || l.incoming().for_each(|_| *tries.lock().unwrap() += 1));
    let mut c = w.alerting(&out, 0.6, settings(true, false));
    c.create("ask x");
    c.approval();
    let log = wait_for("a line", || Some(w.log()).filter(|l| !l.is_empty()));
    pause(500);
    assert_eq!(w.log(), log);
    assert!(log.lines().count() == 1 && log.contains("no safe connection"), "{log}");
    assert_eq!(*count.lock().unwrap(), 4);
}

#[test]
fn a_silent_telegram_holds_nothing_up_and_gets_nothing_twice() {
    let mut w = World::new("");
    let out = Outside::new(&w);
    out.seen().silent = true;
    let mut c = w.alerting(&out, 0.3, settings(true, false));
    c.create("ask x");
    wait_for("the request", || out.lines().first().cloned());
    // Nothing secret where other programs can look.
    let mut found = false;
    for pid in w.processes() {
        for file in ["cmdline", "environ"] {
            let text = fs::read(format!("/proc/{pid}/{file}")).unwrap_or_default();
            let text = String::from_utf8_lossy(&text).into_owned();
            assert!(!text.contains("BBHd"), "{text}");
            found |= file == "cmdline" && text.ends_with("curl\0-q\0--config\0-\0");
        }
    }
    assert!(found, "no curl");
    let start = Instant::now();
    c.say("echo awake");
    c.until(|r| matches!(r, Reply::Item(i) if i.text == "awake"));
    assert!(start.elapsed() < Duration::from_secs(2));
    // The connection breaks after all was sent.
    out.seen().silent = false;
    let log = wait_for("a line", || Some(w.log()).filter(|l| !l.is_empty()));
    assert!(log.contains("no answer came"), "{log}");
    pause(1500);
    assert_eq!(out.lines().len(), 1);
}

#[test]
fn a_server_without_the_real_certificate_gets_no_token() {
    let w = World::new("");
    let mut out = Outside::new(&w);
    w.keys().update(|s| *s = settings(true, true)).unwrap();
    // Another certificate than the one that is trusted.
    let other = w.dir.join("other");
    fs::create_dir(&other).unwrap();
    let safe = sippy_remote::Safe(other);
    safe.create(std::net::Ipv4Addr::LOCALHOST, 1).unwrap();
    let text = String::from_utf8(pipe("base64", &["-w64"], &safe.tls().unwrap().0)).unwrap();
    out.ca = w.dir.join("other.pem");
    fs::write(&out.ca, format!("-----BEGIN CERTIFICATE-----\n{text}-----END CERTIFICATE-----\n"))
        .unwrap();
    let r = w.alerts(&out, &["test"]);
    assert!(!r.0 && r.1.matches("no safe connection").count() == 2, "{}", r.1);
    let seen = out.seen();
    assert!(seen.messages.is_empty() && seen.refused == 0 && seen.login.is_empty());
}

#[test]
fn agents_and_checks_cannot_reach_the_secrets() {
    let w = World::new("");
    let dir = w.dir.join("data/sippy/alerts");
    let file = dir.join("state.json");
    w.keys().update(|s| *s = settings(true, true)).unwrap();
    assert!(fs::read_to_string(&file).unwrap().contains(TOKEN));
    let (dir, file) = (dir.display(), file.display());
    let check = format!("! cat {file} 2>/dev/null && ! ls {dir} 2>/dev/null && test ! -e {dir}");
    w.put("sippy.toml", &format!("checks = [\"{check}\"]"));
    w.commit("checks");
    let mut c = w.trusted();
    c.create("script args ; write b.txt x");
    let t = c.task(1, TaskState::Ready);
    assert_eq!(t.checks, Some(true), "{t:?}");
    // The brain's rules are tested with the ones for phones.
    let log = c.log(1);
    assert!(log.contains(&format!("\"Read(/{dir}/**)\",")), "{log}");
    let (h, git) = (w.home.display(), w.repo().join(".git"));
    let closed = format!(
        r#"remote","{dir}","{h}/.ssh","{h}/.git-credentials","{h}/.cargo/credentials.toml"],"denyWrite":["{}"]"#,
        git.display()
    );
    assert!(log.contains(&closed) || !log.contains("sandbox\""), "{closed}: {log}");
}

/// A program in a terminal of its own.
struct Terminal {
    keys: fs::File,
    child: Child,
    text: Arc<Mutex<String>>,
}

impl Terminal {
    fn new(w: &World, out: &Outside, what: &str) -> Self {
        let pty = nix::pty::openpty(None, None).unwrap();
        let end = || Stdio::from(pty.slave.try_clone().unwrap());
        let mut c = w.command();
        out.lead(&mut c);
        let child = c.args(["alerts", what]).stdin(end()).stdout(end()).stderr(end()).spawn();
        let keys = fs::File::from(pty.master);
        let (mut r, text) = (keys.try_clone().unwrap(), Arc::new(Mutex::new(String::new())));
        let all = text.clone();
        std::thread::spawn(move || {
            let (mut buf, mut bytes) = ([0; 4096], Vec::new());
            while let Ok(n @ 1..) = r.read(&mut buf) {
                bytes.extend_from_slice(&buf[..n]);
                *all.lock().unwrap() = String::from_utf8_lossy(&bytes).into_owned();
            }
        });
        Self { keys, child: child.unwrap(), text }
    }

    fn until(&self, part: &str) -> String {
        wait_for(part, || Some(self.text.lock().unwrap().clone()).filter(|t| t.contains(part)))
    }

    fn echo(&self) -> bool {
        tcgetattr(&self.keys).unwrap().local_flags.contains(LocalFlags::ECHO)
    }

    fn enter(&mut self, text: &str) {
        writeln!(self.keys, "{text}").unwrap();
    }

    /// Whether it went well, and all it said.
    fn end(mut self, last: &str) -> (bool, String) {
        let text = self.until(last);
        let good = self.child.wait().unwrap().success();
        assert!(self.echo(), "the terminal stays without echo");
        assert!(!text.contains("BBHd") && !text.contains("efgh"), "{text}");
        (good, text)
    }
}

#[test]
fn setting_up_telegram() {
    let w = World::new("");
    let out = Outside::new(&w);
    let update = |id: u32, chat: i64, kind: &str, text: &str| json!({"update_id": id, "message": {"text": text, "chat": {"id": chat, "type": kind}}});
    // Strangers were faster.
    out.seen().updates =
        vec![update(7, 666, "private", "/start"), update(8, 667, "private", "/start 0123")];
    let mut t = Terminal::new(&w, &out, "telegram");
    t.until("then Enter: ");
    assert!(!t.echo());
    t.enter(TOKEN);
    let text = t.until("Ctrl+C ends the waiting");
    let code = text.split("fake_sippy_bot?start=").nth(1).unwrap()[..32].to_owned();
    out.seen().updates.push(update(9, -5, "group", &format!("/start {code}")));
    pause(300);
    assert!(w.keys().read().unwrap().telegram.is_none());
    out.seen().updates.push(update(10, 42, "private", &format!("/start {code}")));
    assert!(t.end("Alerts are on").0);
    assert_eq!(out.lines(), ["sippy can write to you here now."]);
    assert_eq!(out.seen().messages[0]["chat_id"], 42);
    assert_eq!(w.keys().read().unwrap(), settings(true, false));
    let mode = |f: &str| {
        let p = w.dir.join("data/sippy/alerts").join(f);
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    };
    assert_eq!((mode(""), mode("state.json")), (0o700, 0o600));

    // Mistakes change nothing.
    out.seen().refuse = true;
    for (text, why) in [("hello", "not a bot's token"), (TOKEN, "does not know this token")] {
        let mut t = Terminal::new(&w, &out, "telegram");
        t.until("then Enter: ");
        t.enter(text);
        assert!(!t.end(why).0);
    }
    let t = Terminal::new(&w, &out, "telegram");
    t.until("then Enter: ");
    assert!(!t.echo());
    assert!(
        Command::new("kill").args(["-INT", &t.child.id().to_string()]).status().unwrap().success()
    );
    assert!(!t.end("stopped; nothing changed").0);
    assert_eq!(w.keys().read().unwrap(), settings(true, false));
}

#[test]
fn setting_up_mail_and_the_other_words() {
    let w = World::new("");
    let out = Outside::new(&w);
    assert!(w.alerts(&out, &["status"]).1.contains("not set up"));
    assert!(!w.alerts(&out, &["on"]).0 && !w.alerts(&out, &["test"]).0);
    for (password, last) in
        [("ponmlkjihgfedcba", "Google refused"), ("abcd efgh ijkl mnop", "are on")]
    {
        let mut t = Terminal::new(&w, &out, "email");
        t.until("Gmail address: ");
        assert!(t.echo());
        t.enter(ME);
        t.until("then Enter: ");
        assert!(!t.echo());
        t.enter(password);
        assert_eq!(t.end(last).0, last == "are on");
        assert_eq!(w.keys().read().unwrap().email.is_some(), last == "are on");
    }
    assert_eq!(read_mail(&out.seen().mails[0]).0, "sippy: test");
    assert_eq!(w.keys().read().unwrap(), settings(false, true));

    // A secret in a wrong place is not repeated, and nothing is read from a pipe.
    for args in [&[TOKEN][..], &["telegram", TOKEN], &["--token", TOKEN], &["email", PASSWORD]] {
        let r = w.alerts(&out, args);
        assert!(!r.0 && r.1.contains("telegram, email, test"), "{}", r.1);
    }
    assert!(w.alerts(&out, &["telegram"]).1.contains("needs a terminal"));

    assert!(w.alerts(&out, &["off"]).0 && !w.keys().ready());
    assert!(w.alerts(&out, &[]).1.contains("Alerts are off"));
    assert!(w.alerts(&out, &["on"]).0 && w.keys().ready());
    assert!(w.alerts(&out, &["reset"]).1.contains("Nothing changed") && w.keys().ready());
    let mut c = w.command();
    let mut c =
        c.args(["alerts", "reset"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    c.stdin.take().unwrap().write_all(b"y\n").unwrap();
    assert!(c.wait().unwrap().success());
    assert_eq!(fs::read_dir(w.dir.join("data/sippy/alerts")).unwrap().count(), 0);
}

#[test]
fn a_long_answer_is_news() {
    let mut w = World::new("");
    let out = Outside::new(&w);
    let mut c = w.alerting(&out, 0.6, settings(true, false));
    c.say("echo short");
    c.idle();
    pause(1000);
    c.say("sh sleep 1");
    c.idle();
    let text = wait_for("a message", || {
        out.seen().messages.last().map(|m| m["text"].as_str().unwrap().to_owned())
    });
    assert_eq!(text, "projekt ü: sippy has finished its answer");
    // Stopped by the user, who knows that.
    c.say("slow");
    pause(1000);
    c.send(Request::Interrupt);
    c.idle();
    pause(1000);
    assert!(out.seen().messages.len() <= 2);
}
