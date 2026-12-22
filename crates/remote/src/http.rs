//! As much HTTP/1.1 as one page needs: one request per connection, small and strict.

use anyhow::{Context, Result, bail, ensure};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 256 * 1024;

#[derive(Debug, Default)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|h| h.0 == name).map_or("", |h| &h.1)
    }

    pub fn cookie(&self, name: &str) -> &str {
        let all = self.header("cookie").split(';').filter_map(|c| c.trim().split_once('='));
        all.into_iter().find(|c| c.0 == name).map_or("", |c| c.1)
    }

    pub fn param(&self, name: &str) -> &str {
        let mut all = self.query.split('&').filter_map(|p| p.split_once('='));
        all.find(|p| p.0 == name).map_or("", |p| p.1)
    }

    /// Sent by our own page and not by another site.
    pub fn same_origin(&self) -> bool {
        let host = self.header("host");
        !host.is_empty() && self.header("origin") == format!("https://{host}")
    }
}

pub async fn read(s: &mut (impl AsyncRead + Unpin)) -> Result<Request> {
    let mut buf = Vec::new();
    let (mut r, start, length) = loop {
        ensure!(buf.len() < MAX_HEAD, "the request is too long");
        ensure!(s.read_buf(&mut buf).await? > 0, "the request is not complete");
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut p = httparse::Request::new(&mut headers);
        let httparse::Status::Complete(start) = p.parse(&buf)? else { continue };
        let target = p.path.context("no path")?;
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let mut r = Request {
            method: p.method.unwrap_or_default().into(),
            path: path.into(),
            query: query.into(),
            ..Request::default()
        };
        for h in p.headers {
            let name = h.name.to_ascii_lowercase();
            // Two different answers to "where does it end" are a known trick.
            let twice = matches!(&*name, "content-length" | "host" | "origin")
                && r.headers.iter().any(|o| o.0 == name);
            if name == "transfer-encoding" || twice {
                bail!("not supported: {name}");
            }
            r.headers.push((name, std::str::from_utf8(h.value)?.trim().into()));
        }
        let length = match r.header("content-length") {
            "" => 0,
            n => n.parse::<usize>()?,
        };
        break (r, start, length);
    };
    ensure!(length <= MAX_BODY, "the request is too long");
    let mut body = buf.split_off(start);
    while body.len() < length {
        ensure!(s.read_buf(&mut body).await? > 0, "the request is not complete");
    }
    body.truncate(length);
    r.body = body;
    Ok(r)
}

const SAFE_HEADERS: &str = "\
Connection: close\r\n\
Cache-Control: no-store\r\n\
Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'\r\n\
Referrer-Policy: no-referrer\r\n\
X-Content-Type-Options: nosniff\r\n";

pub async fn reply(
    s: &mut (impl AsyncWrite + Unpin),
    status: &str,
    kind: &str,
    cookies: &[String],
    body: &[u8],
) -> Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{SAFE_HEADERS}",
        body.len()
    );
    for c in cookies {
        head += &format!("Set-Cookie: {c}\r\n");
    }
    s.write_all(format!("{head}\r\n").as_bytes()).await?;
    s.write_all(body).await?;
    s.flush().await?;
    Ok(s.shutdown().await?)
}

/// Starts an answer that goes on and on (server-sent events).
pub async fn stream(s: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n{SAFE_HEADERS}\r\n");
    s.write_all(head.as_bytes()).await?;
    Ok(s.flush().await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn parse(text: &str) -> Result<Request> {
        read(&mut text.as_bytes()).await
    }

    #[tokio::test]
    async fn reads_what_the_page_sends() {
        let r = parse("POST /a?x=1&y=2 HTTP/1.1\r\nHost: h:1\r\nOrigin: https://h:1\r\nCookie: a=1; b=2\r\nContent-Length: 3\r\n\r\nabcd").await.unwrap();
        assert_eq!(
            (&*r.path, r.param("y"), r.cookie("b"), &r.body[..]),
            ("/a", "2", "2", &b"abc"[..])
        );
        assert!(r.same_origin() && r.cookie("c").is_empty());
        let r = parse("POST / HTTP/1.1\r\nHost: h\r\nOrigin: https://evil\r\n\r\n").await.unwrap();
        assert!(!r.same_origin());
        assert!(!parse("POST / HTTP/1.1\r\n\r\n").await.unwrap().same_origin());
    }

    #[tokio::test]
    async fn refuses_what_is_odd() {
        for t in [
            "",
            "GET / HTTP/1.1\r\n",
            "nonsense\r\n\r\n",
            "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            "POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
            "POST / HTTP/1.1\r\nContent-Length: -1\r\n\r\n",
            "POST / HTTP/1.1\r\nContent-Length: 99999999\r\n\r\n",
            "POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nab",
            &format!("GET /{} HTTP/1.1\r\n\r\n", "x".repeat(20_000)),
        ] {
            assert!(parse(t).await.is_err(), "{t:.40}");
        }
    }
}
