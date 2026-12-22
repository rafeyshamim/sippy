//! Sends a message with a short-lived `curl`. So the daemon needs neither TLS nor mail code,
//! and no memory while nothing is sent.
//!
//! Everything reaches curl through its standard input, because every program can see the
//! arguments of the others, and Telegram's address contains the token. What curl says about a
//! problem is never passed on, for the same reason.

use super::keys::{Email, Secret, Telegram};
use serde_json::{Value, json};
use std::{
    fmt,
    path::PathBuf,
    process::Stdio,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

/// No honest answer is longer.
const MAX_ANSWER: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// The token or the password is wrong, or the bot was blocked. Only the user can help.
    Refused(&'static str),
    /// No network, or a problem on the other side. Perhaps later.
    Later(String),
    /// All of it was sent, but no answer came. Another try could send it twice.
    Unclear,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(why) => f.write_str(why),
            Self::Later(why) => f.write_str(why),
            Self::Unclear => f.write_str("it was sent, but no answer came"),
        }
    }
}

/// The program that gets the secrets. First where only root can put it.
pub fn curl() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let system = ["/usr/bin", "/bin", "/usr/local/bin"].map(PathBuf::from).into_iter();
    let mut all = system.chain(std::env::split_paths(&path).filter(|d| d.is_absolute()));
    all.find_map(|d| Some(d.join("curl")).filter(|p| p.is_file()))
}

/// One of curl's settings. Quoted, so that `value` cannot become a setting of its own.
fn set(all: &mut String, name: &str, value: &str) {
    all.push_str(name);
    all.push_str(" = \"");
    for c in value.chars() {
        match c {
            '\\' => all.push_str("\\\\"),
            '"' => all.push_str("\\\""),
            '\n' => all.push_str("\\n"),
            '\r' => all.push_str("\\r"),
            '\t' => all.push_str("\\t"),
            c if c.is_control() => {}
            c => all.push(c),
        }
    }
    all.push_str("\"\n");
}

/// Leads curl to a server that a test imitates on this computer. It still asks for the
/// certificate of the real server. Release builds do not have this.
#[cfg(debug_assertions)]
fn detour(all: &mut String, var: &str) {
    if let Some(port) = std::env::var(var).ok().and_then(|p| p.parse::<u16>().ok()) {
        set(all, "connect-to", &format!("::127.0.0.1:{port}"));
    }
}

#[cfg(not(debug_assertions))]
fn detour(_: &mut String, _: &str) {}

struct Answer {
    exit: i32,
    /// The status of HTTP, or the last one of SMTP. 0: none came.
    code: u32,
    body: String,
    uploaded: bool,
}

async fn run(protocol: &str, secs: u64, more: String) -> Result<Answer, Failure> {
    let later = |why: &str| Failure::Later(why.into());
    let program = curl().ok_or_else(|| later("curl is not installed"))?;
    let mut all = String::from("silent\ngloboff\nhttp1.1\n");
    set(&mut all, "proto", &format!("={protocol}"));
    set(&mut all, "connect-timeout", "15");
    set(&mut all, "max-time", &secs.to_string());
    set(&mut all, "write-out", "\n%{response_code} %{size_upload}");
    all += &more;
    let work = async {
        let mut child = Command::new(program)
            // `-q`: the user's own settings for curl could write addresses to a file.
            .args(["-q", "--config", "-"])
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let (mut stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
        // It may have ended already; its exit code says more than this error.
        let _ = stdin.write_all(all.as_bytes()).await;
        drop(stdin);
        let mut out = Vec::new();
        stdout.take(MAX_ANSWER).read_to_end(&mut out).await.ok()?;
        Some((child.wait().await.ok()?, String::from_utf8_lossy(&out).into_owned()))
    };
    let done = tokio::time::timeout(Duration::from_secs(secs + 10), work).await;
    let (status, out) = done.ok().flatten().ok_or_else(|| later("curl did not work"))?;
    let (body, end) = out.rsplit_once('\n').unwrap_or_default();
    let mut end = end.split(' ').map(|n| n.parse().unwrap_or(0));
    let mut next = || end.next().unwrap_or(0);
    Ok(Answer {
        exit: status.code().unwrap_or(-1),
        code: next(),
        uploaded: next() > 0,
        body: body.into(),
    })
}

/// Why curl gave up, in our own words.
fn reason(exit: i32) -> String {
    match exit {
        1 => "this curl cannot do that; install the full curl package".into(),
        5 | 6 => "its name was not found; is there a network?".into(),
        7 => "no connection".into(),
        28 => "no answer in time".into(),
        35 | 51 | 53 | 58..=60 | 77 | 83 | 90 | 91 => "no safe connection".into(),
        n => format!("curl error {n}"),
    }
}

/// Asks Telegram for something. `patience`: seconds Telegram may wait on purpose.
pub async fn telegram(
    token: &Secret,
    method: &str,
    args: &Value,
    patience: u64,
) -> Result<Value, Failure> {
    let mut s = String::new();
    set(&mut s, "url", &format!("https://api.telegram.org/bot{}/{method}", token.get()));
    set(&mut s, "header", "Content-Type: application/json");
    set(&mut s, "data-raw", &args.to_string());
    detour(&mut s, "SIPPY_TEST_TELEGRAM");
    let a = run("https", 30 + patience, s).await?;
    let mut v: Value = serde_json::from_str(&a.body).unwrap_or_default();
    let unknown_chat = v["description"].as_str().is_some_and(|d| d.contains("chat not found"));
    Err(match a.code {
        0 if a.uploaded => Failure::Unclear,
        0 => Failure::Later(format!("Telegram: {}", reason(a.exit))),
        200 if v["ok"] == true => return Ok(v["result"].take()),
        401 | 404 => Failure::Refused("Telegram does not know this token"),
        403 => Failure::Refused("Telegram says that you blocked the bot"),
        400 if unknown_chat => Failure::Refused("Telegram does not know the chat"),
        409 => Failure::Refused("another program reads the messages of this bot"),
        n => Failure::Later(format!("Telegram answered with error {n}")),
    })
}

pub async fn message(t: &Telegram, text: &str) -> Result<(), Failure> {
    // Without `parse_mode` nothing in the text is formatting.
    let args = json!({
        "chat_id": t.chat, "text": text, "link_preview_options": {"is_disabled": true},
    });
    telegram(&t.token, "sendMessage", &args, 0).await.map(drop)
}

/// From the user to the user, through their own Gmail account.
pub async fn mail(e: &Email, subject: &str, text: &str) -> Result<(), Failure> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut s = String::new();
    // curl introduces itself with the last part; otherwise it takes this computer's name.
    set(&mut s, "url", "smtps://smtp.gmail.com:465/localhost");
    set(&mut s, "user", &format!("{}:{}", e.address, e.password.get()));
    set(&mut s, "mail-from", &e.address);
    set(&mut s, "mail-rcpt", &e.address);
    set(&mut s, "header", &format!("From: sippy <{}>", e.address));
    set(&mut s, "header", &format!("To: {}", e.address));
    set(&mut s, "header", &format!("Date: {}", date(now)));
    set(&mut s, "header", &format!("Subject: {}", header(subject)));
    // As Base64 nothing in the text can mean something to curl or to a mail server.
    let lines: Vec<String> = text.as_bytes().chunks(57).map(base64).collect();
    let how = "type=text/plain; charset=utf-8;headers=\"Content-Transfer-Encoding: base64\"";
    set(&mut s, "form", &format!("={};{how}", lines.join("\r\n")));
    detour(&mut s, "SIPPY_TEST_MAIL");
    let a = run("smtps", 60, s).await?;
    Err(match (a.exit, a.code) {
        (0, 200..300) => return Ok(()),
        // Login denied, and not only for now.
        (67, 500..) => Failure::Refused("Google refused the address or the app password"),
        // The server asked for the mail (354), and it went out.
        (_, 354) if a.uploaded => Failure::Unclear,
        (_, n @ 400..) => Failure::Later(format!("Gmail answered with error {n}")),
        (exit, _) => Failure::Later(format!("Gmail: {}", reason(exit))),
    })
}

fn base64(bytes: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let at = |i: usize| c.get(i).copied().unwrap_or(0);
        let n = u32::from_be_bytes([0, at(0), at(1), at(2)]);
        for i in 0..4 {
            let sign = SIGNS[(n >> (18 - 6 * i)) as usize & 63];
            out.push(if i <= c.len() { char::from(sign) } else { '=' });
        }
    }
    out
}

/// Text for a mail header (RFC 2047). Whatever is in it, no other header can begin there.
fn header(text: &str) -> String {
    let mut words = Vec::new();
    let mut word = String::new();
    for c in text.chars() {
        if word.len() + c.len_utf8() > 39 {
            words.push(std::mem::take(&mut word));
        }
        word.push(c);
    }
    words.push(word);
    let words = words.iter().map(|w| format!("=?utf-8?B?{}?=", base64(w.as_bytes())));
    words.collect::<Vec<_>>().join("\r\n ")
}

/// For a mail header, in UTC.
fn date(secs: u64) -> String {
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let leap = |y: u64| y.is_multiple_of(4) && !y.is_multiple_of(100) || y.is_multiple_of(400);
    let (days, s) = (secs / 86400, secs % 86400);
    let day = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][(days % 7) as usize];
    let (mut year, mut left) = (1970, days);
    while left >= 365 + u64::from(leap(year)) {
        left -= 365 + u64::from(leap(year));
        year += 1;
    }
    let mut month = 0;
    for len in [31, 28 + u64::from(leap(year)), 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if left < len {
            break;
        }
        left -= len;
        month += 1;
    }
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    format!("{day}, {:02} {} {year} {h:02}:{m:02}:{s:02} +0000", left + 1, MONTHS[month])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        process::Command as Process,
    };

    /// The system's own programs must agree with us.
    fn system(program: &str, args: &[&str], input: &[u8]) -> Vec<u8> {
        let mut c = Process::new(program);
        c.args(args).env("LC_ALL", "C").stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut c = c.spawn().unwrap();
        let _ = c.stdin.take().unwrap().write_all(input);
        c.wait_with_output().unwrap().stdout
    }

    #[test]
    fn dates_and_base64_are_right() {
        for t in [0, 68_169_599, 951_782_400, 1_709_164_800, 1_798_761_599, 4_107_542_400] {
            let want = system("date", &["-u", "-R", "-d", &format!("@{t}")], b"");
            assert_eq!(date(t), String::from_utf8(want).unwrap().trim());
        }
        for text in ["", "a", "ab", "abc", "नमस्ते 🙂"] {
            let back = system("base64", &["-d"], base64(text.as_bytes()).as_bytes());
            assert_eq!(back, text.as_bytes());
        }
    }

    #[test]
    fn a_header_stays_one_header() {
        let evil = format!("“x\r\nBcc: evil@example.org\r\n\r\nनमस्ते 🙂 {}”", "long ".repeat(30));
        let mut back = Vec::new();
        for (i, line) in header(&evil).split("\r\n").enumerate() {
            assert!(line.len() <= 66 && line.starts_with(' ') == (i > 0), "{line}");
            let word = line.trim().strip_prefix("=?utf-8?B?").unwrap().strip_suffix("?=").unwrap();
            assert!(word.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b)));
            let part = system("base64", &["-d"], word.as_bytes());
            assert!(std::str::from_utf8(&part).is_ok(), "a sign was cut in two");
            back.extend(part);
        }
        assert_eq!(back, evil.as_bytes());
    }

    /// The real curl reads our settings and must send exactly what was meant.
    #[tokio::test]
    async fn no_text_gets_out_of_its_quotes() {
        const PARTS: [&str; 22] = [
            "\"",
            "\\",
            "\n",
            "\r",
            "\t",
            "'",
            "#",
            "@",
            "=",
            ":",
            "-",
            " ",
            ";",
            "%{http_code}",
            "{a,b}",
            "[1-9]",
            "\\n",
            "\nurl = \"http://127.0.0.1:1/\"",
            "n",
            "🙂",
            "ü",
            "\u{2028}",
        ];
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let mut random = 7u64;
        for _ in 0..60 {
            let mut text = String::from("@");
            for _ in 0..12 {
                random = random.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                text += PARTS[(random >> 33) as usize % PARTS.len()];
            }
            let mut s = String::new();
            set(&mut s, "url", &format!("http://127.0.0.1:{port}/"));
            set(&mut s, "data-raw", &text);
            let (server, size) = (l.try_clone().unwrap(), text.len());
            let got = std::thread::spawn(move || {
                let (mut c, _) = server.accept().unwrap();
                let (mut all, mut buf) = (Vec::new(), [0; 4096]);
                loop {
                    let n = c.read(&mut buf).unwrap();
                    all.extend_from_slice(&buf[..n]);
                    let body = all.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4);
                    if let Some(b) = body.filter(|b| n == 0 || all.len() >= b + size) {
                        c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").unwrap();
                        return all.split_off(b);
                    }
                }
            });
            let a = run("http", 10, s).await.unwrap();
            assert_eq!((a.exit, a.code), (0, 200));
            assert_eq!(String::from_utf8(got.join().unwrap()).unwrap(), text);
        }
    }
}
