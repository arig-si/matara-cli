//! Matara's REST API: requests with the caller's token, retried with the same Idempotency-Key, and its Problems.

use std::{
    io::Read,
    path::Path,
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread::{self, sleep},
    time::Duration,
};

use reqwest::{
    Method, StatusCode,
    blocking::{Body, Client as Http, RequestBuilder},
    header::{CONTENT_LENGTH, CONTENT_TYPE, LOCATION},
    redirect::Policy,
};
use serde_json::Value;

use crate::term::printable;

/// Attempts at a request before giving up, and the pause before each retry.
const ATTEMPTS: usize = 3;
const PAUSES: [Duration; 2] = [Duration::from_millis(500), Duration::from_millis(1500)];
/// How long a request other than an upload waits for its answer. An upload has no limit, as a large File takes
/// as long as it takes.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// A download that brings no bytes for this long has failed. (Not a limit on the whole download.)
const DOWNLOAD_SILENCE: Duration = Duration::from_secs(60);

enum Part {
    Head(StatusCode, Option<Error>),
    Chunk(Vec<u8>),
    End,
    Failed(String),
}

/// The body of an answer, read on another thread: a read that waits longer than the silence fails with
/// `ErrorKind::TimedOut`.
pub struct SilentBody {
    rx: Receiver<Part>,
    silence: Duration,
    chunk: Vec<u8>,
    at: usize,
    done: bool,
}

impl Read for SilentBody {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        use std::io::{Error as Io, ErrorKind};
        while self.at == self.chunk.len() {
            if self.done {
                return Ok(0);
            }
            match self.rx.recv_timeout(self.silence) {
                Ok(Part::Chunk(c)) => {
                    self.chunk = c;
                    self.at = 0;
                }
                Ok(Part::End) | Err(RecvTimeoutError::Disconnected) => {
                    self.done = true;
                    return Ok(0);
                }
                Ok(Part::Failed(e)) => return Err(Io::other(e)),
                Ok(Part::Head(..)) => {}
                Err(RecvTimeoutError::Timeout) => {
                    return Err(Io::new(
                        ErrorKind::TimedOut,
                        format!("nothing came for {} s", self.silence.as_secs()),
                    ));
                }
            }
        }
        let n = out.len().min(self.chunk.len() - self.at);
        out[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

pub struct Client {
    /// How long a download may bring nothing before it fails: `MATARA_DOWNLOAD_SILENCE_SECS`, for tests.
    download_silence: Duration,
    http: Http,
    /// Ends in `/rest/v1`, without a trailing slash.
    base: String,
    token: String,
}

/// A refusal by Matara, as its `application/problem+json` says it.
#[derive(Debug, Clone)]
pub struct Problem {
    pub status: u16,
    pub code: String,
    pub detail: String,
    /// `(pointer, code, detail)` of each refused field.
    pub fields: Vec<(String, String, String)>,
}

#[derive(Debug)]
pub enum Error {
    /// Matara answered with an error status.
    Refused(Problem),
    /// No answer, or an answer that could not be read, after every attempt.
    Unreachable(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Refused(p) => write!(f, "{}", p.message()),
            Error::Unreachable(e) => write!(f, "{e}"),
        }
    }
}

impl Problem {
    /// Matara's own words: the detail, and each refused field with its pointer.
    pub fn message(&self) -> String {
        let mut m = format!(
            "Matara answered {} {}: {}",
            self.status, self.code, self.detail
        );
        if self.fields.len() > 1 || self.fields.first().is_some_and(|f| f.2 != self.detail) {
            for (pointer, code, detail) in &self.fields {
                m.push_str(&format!("\n  {pointer}: {detail} ({code})"));
            }
        }
        m
    }

    fn from_response(status: StatusCode, body: &[u8]) -> Problem {
        let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        // Every string of a Problem is printed, so it is made printable here, once.
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(printable);
        let fields = v
            .get("errors")
            .and_then(Value::as_array)
            .map(|errors| {
                errors
                    .iter()
                    .map(|e| {
                        let s = |k: &str| printable(e.get(k).and_then(Value::as_str).unwrap_or(""));
                        (s("pointer"), s("code"), s("detail"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let fallback = printable(
            &String::from_utf8_lossy(body)
                .trim()
                .chars()
                .take(300)
                .collect::<String>(),
        );
        Problem {
            status: status.as_u16(),
            code: text("code").unwrap_or_else(|| {
                status
                    .canonical_reason()
                    .unwrap_or("error")
                    .to_lowercase()
                    .replace(' ', "_")
            }),
            detail: text("detail").unwrap_or(if fallback.is_empty() {
                "no detail given".to_owned()
            } else {
                fallback
            }),
            fields,
        }
    }
}

/// The body of a request, which can be sent again on a retry.
pub enum Payload<'a> {
    None,
    Json(&'a Value),
    File {
        path: &'a Path,
        size: u64,
        media_type: &'a str,
    },
    /// Content already in memory, such as a packed Skill.
    Bytes {
        data: &'a [u8],
        media_type: &'a str,
    },
}

impl Client {
    pub fn new(base: String, token: String) -> Result<Client, String> {
        let http = Http::builder()
            .connect_timeout(Duration::from_secs(15))
            // A connection nobody answers on is closed by the system, also where a read waits for it in the
            // background (see `open_silent`).
            .tcp_keepalive(Duration::from_secs(30))
            .timeout(None)
            // A redirect would carry the token to another address; the user passes the final address instead.
            .redirect(Policy::none())
            .user_agent(concat!("matara-cli/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("cannot start an HTTP client: {e}"))?;
        let download_silence = std::env::var("MATARA_DOWNLOAD_SILENCE_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(DOWNLOAD_SILENCE, Duration::from_secs);
        Ok(Client {
            download_silence,
            http,
            base,
            token,
        })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// Downloads `path` into a file made by `open` on each attempt, without a time limit, as a large File takes as
    /// long as it takes.
    pub fn download(
        &self,
        path: &str,
        mut open: impl FnMut() -> std::io::Result<std::fs::File>,
    ) -> Result<(), Error> {
        let url = format!("{}{path}", self.base);
        let mut last = String::new();
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                sleep(PAUSES[attempt - 1]);
            }
            // Only a silence bounds the download, never its whole length.
            let (status, mut body) = match self.open_silent(
                self.http.get(&url).bearer_auth(&self.token),
                self.download_silence,
            ) {
                Ok(r) => r,
                Err(Error::Unreachable(e)) => {
                    last = e;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if !status.is_success() {
                let mut bytes = Vec::new();
                let _ = body.read_to_end(&mut bytes);
                let p = Problem::from_response(status, &bytes);
                if matches!(status.as_u16(), 502..=504) {
                    last = p.message();
                    continue;
                }
                return Err(Error::Refused(p));
            }
            let mut file = open().map_err(|e| Error::Unreachable(format!("writing: {e}")))?;
            match std::io::copy(&mut body, &mut file) {
                Ok(_) => return Ok(()),
                Err(e) => last = format!("the download was cut off: {e}"),
            }
        }
        Err(Error::Unreachable(format!(
            "GET {url} failed {ATTEMPTS} times; the last time: {last}"
        )))
    }

    /// Opens a Server-Sent Events stream, resuming after `last_seq`. One attempt: the caller reconnects. A read
    /// that brings nothing for `silence` fails with `TimedOut`, so a dead connection is noticed; a stream that
    /// keeps talking is never cut, however long it lives.
    pub fn stream(
        &self,
        path: &str,
        last_seq: i64,
        silence: Duration,
    ) -> Result<SilentBody, Error> {
        let url = format!("{}{path}", self.base);
        let req = self
            .http
            .get(&url)
            .bearer_auth(&self.token)
            .header("Accept", "text/event-stream")
            .header("Last-Event-ID", last_seq.to_string());
        let (status, mut body) = self.open_silent(req, silence)?;
        if status.is_success() {
            return Ok(body);
        }
        let mut bytes = Vec::new();
        let _ = body.read_to_end(&mut bytes);
        Err(Error::Refused(Problem::from_response(status, &bytes)))
    }

    /// Sends `req` and reads its answer on another thread, so that the caller waits at most `silence` for each
    /// piece, and never for the whole body: reqwest's own request timeout is a deadline for the entire body, which
    /// would cut a healthy stream. A thread left behind by a lost connection ends when the system closes it
    /// (keep-alive) or the server does.
    fn open_silent(
        &self,
        req: RequestBuilder,
        silence: Duration,
    ) -> Result<(StatusCode, SilentBody), Error> {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut resp = match req.send() {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(Part::Failed(describe(&e)));
                    return;
                }
            };
            let redirect = redirected(&resp);
            if tx.send(Part::Head(resp.status(), redirect)).is_err() {
                return;
            }
            let mut buf = [0u8; 8192];
            loop {
                let part = match resp.read(&mut buf) {
                    Ok(0) => Part::End,
                    Ok(n) => Part::Chunk(buf[..n].to_vec()),
                    Err(e) => Part::Failed(format!("the connection was cut off: {e}")),
                };
                let last = !matches!(part, Part::Chunk(_));
                if tx.send(part).is_err() || last {
                    return;
                }
            }
        });
        match rx.recv_timeout(silence) {
            Ok(Part::Head(_, Some(e))) => Err(e),
            Ok(Part::Head(status, None)) => Ok((
                status,
                SilentBody {
                    rx,
                    silence,
                    chunk: Vec::new(),
                    at: 0,
                    done: false,
                },
            )),
            Ok(Part::Failed(e)) => Err(Error::Unreachable(e)),
            Ok(_) | Err(RecvTimeoutError::Disconnected) => Err(Error::Unreachable(
                "the connection to Matara ended before it answered".to_owned(),
            )),
            Err(RecvTimeoutError::Timeout) => Err(Error::Unreachable(format!(
                "Matara did not answer for {} s",
                silence.as_secs()
            ))),
        }
    }

    pub fn get(&self, path: &str) -> Result<Value, Error> {
        self.send(Method::GET, path, None, Payload::None)
            .map(|(_, v)| v)
    }

    /// The body of a GET as it is, for a File's content.
    pub fn get_bytes(&self, path: &str) -> Result<Vec<u8>, Error> {
        self.send_raw(Method::GET, path, None, Payload::None)
            .map(|(_, body)| body)
    }

    /// Every item of a collection, following `next_cursor`.
    pub fn list(&self, path: &str) -> Result<Vec<Value>, Error> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut out = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let page = match &after {
                None => format!("{path}{sep}limit=200"),
                Some(c) => format!("{path}{sep}limit=200&after={}", encode(c)),
            };
            let v = self.get(&page)?;
            if let Some(data) = v.get("data").and_then(Value::as_array) {
                out.extend(data.iter().cloned());
            }
            match v.get("next_cursor").and_then(Value::as_str) {
                Some(c) if !c.is_empty() => after = Some(c.to_owned()),
                _ => return Ok(out),
            }
        }
    }

    /// A write, sent with `key` as its Idempotency-Key on every attempt, so a retry after a lost answer gets the
    /// first answer back instead of acting twice.
    pub fn write(
        &self,
        method: Method,
        path: &str,
        key: &str,
        payload: Payload<'_>,
    ) -> Result<(u16, Value), Error> {
        self.send(method, path, Some(key), payload)
    }

    fn send(
        &self,
        method: Method,
        path: &str,
        key: Option<&str>,
        payload: Payload<'_>,
    ) -> Result<(u16, Value), Error> {
        let (status, body) = self.send_raw(method.clone(), path, key, payload)?;
        let v = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).map_err(|e| {
                Error::Unreachable(format!(
                    "{method} {}{path}: the answer is not JSON: {e}",
                    self.base
                ))
            })?
        };
        Ok((status, v))
    }

    fn send_raw(
        &self,
        method: Method,
        path: &str,
        key: Option<&str>,
        payload: Payload<'_>,
    ) -> Result<(u16, Vec<u8>), Error> {
        let url = format!("{}{path}", self.base);
        let mut last = String::new();
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                sleep(PAUSES[attempt - 1]);
            }
            let mut req = self
                .http
                .request(method.clone(), &url)
                .bearer_auth(&self.token);
            if let Some(k) = key {
                req = req.header("Idempotency-Key", k);
            }
            req = match attach(req, &payload) {
                Ok(r) => r,
                Err(e) => return Err(Error::Unreachable(e)),
            };
            let resp = match req.send() {
                Ok(r) => r,
                Err(e) => {
                    last = describe(&e);
                    continue;
                }
            };
            let status = resp.status();
            if let Some(e) = redirected(&resp) {
                return Err(e);
            }
            let body = match resp.bytes() {
                Ok(b) => b,
                Err(e) => {
                    last = format!("the answer from Matara was cut off: {}", describe(&e));
                    continue;
                }
            };
            if status.is_success() {
                return Ok((status.as_u16(), body.to_vec()));
            }
            if matches!(status.as_u16(), 502..=504) {
                last = Problem::from_response(status, &body).message();
                continue;
            }
            return Err(Error::Refused(Problem::from_response(status, &body)));
        }
        Err(Error::Unreachable(format!(
            "{method} {url} failed {ATTEMPTS} times; the last time: {last}"
        )))
    }
}

fn attach(req: RequestBuilder, payload: &Payload<'_>) -> Result<RequestBuilder, String> {
    Ok(match payload {
        Payload::None => req.timeout(REQUEST_TIMEOUT),
        Payload::Json(v) => req.json(v).timeout(REQUEST_TIMEOUT),
        Payload::Bytes { data, media_type } => req
            .header(CONTENT_TYPE, *media_type)
            .header(CONTENT_LENGTH, data.len())
            .body(data.to_vec()),
        Payload::File {
            path,
            size,
            media_type,
        } => {
            let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            req.header(CONTENT_TYPE, *media_type)
                .header(CONTENT_LENGTH, *size)
                .body(Body::sized(file, *size))
        }
    })
}

/// A redirect is never followed, so the token cannot travel to another address; it is reported with where it led.
fn redirected(resp: &reqwest::blocking::Response) -> Option<Error> {
    if !resp.status().is_redirection() {
        return None;
    }
    let to = resp
        .headers()
        .get(LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(|l| format!(" to {}", printable(l)))
        .unwrap_or_default();
    Some(Error::Unreachable(format!(
        "Matara's address redirects{to}; matara does not follow redirects, so the token never goes to another address. Pass the final address with --url"
    )))
}

fn describe(e: &reqwest::Error) -> String {
    let mut s = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(inner) = source {
        s.push_str(": ");
        s.push_str(&inner.to_string());
        source = inner.source();
    }
    s
}

/// Percent-encodes a query or path value.
pub fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Matara's REST base from the address a user gives: `https://matara.example.com` and
/// `https://matara.example.com/rest/v1/` both become `https://matara.example.com/rest/v1`.
pub fn rest_base(url: &str) -> Result<String, String> {
    let u = url.trim().trim_end_matches('/');
    let Some((scheme, rest)) = u.split_once("://") else {
        return Err(format!(
            "`{url}` is not an address like https://matara.example.com"
        ));
    };
    if !matches!(scheme, "http" | "https") || rest.is_empty() || rest.contains(['?', '#']) {
        return Err(format!(
            "`{url}` is not an address like https://matara.example.com"
        ));
    }
    if scheme == "http" && !is_local(rest) {
        return Err(format!(
            "`{url}` is plain http, which would send the token unencrypted; use https:// (plain http is only for localhost)"
        ));
    }
    if u.ends_with("/rest/v1") {
        Ok(u.to_owned())
    } else {
        Ok(format!("{u}/rest/v1"))
    }
}

/// Whether the authority of `rest` (what follows `scheme://`) names this machine.
fn is_local(rest: &str) -> bool {
    let authority = rest.split('/').next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if host_port.starts_with('[') {
        host_port.split_inclusive(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let host = host.to_ascii_lowercase();
    matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]") || host.ends_with(".localhost")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_rest_base() {
        for (given, base) in [
            (
                "https://matara.example.com",
                "https://matara.example.com/rest/v1",
            ),
            (
                "https://matara.example.com/",
                "https://matara.example.com/rest/v1",
            ),
            (
                "http://main.matara.localhost:8080/rest/v1/",
                "http://main.matara.localhost:8080/rest/v1",
            ),
            (
                "https://example.com/matara",
                "https://example.com/matara/rest/v1",
            ),
        ] {
            assert_eq!(rest_base(given).as_deref(), Ok(base), "{given}");
        }
        for bad in [
            "matara.example.com",
            "ftp://x",
            "https://",
            "https://x/?a=1",
        ] {
            assert!(rest_base(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sends_a_token_over_plain_http_only_to_this_machine() {
        for local in [
            "http://localhost:8080",
            "http://127.0.0.1:9/rest/v1",
            "http://[::1]:8080/",
            "http://main.matara.localhost:8080",
            "http://LOCALHOST",
        ] {
            assert!(rest_base(local).is_ok(), "{local}");
        }
        for remote in [
            "http://matara.example.com",
            "http://10.0.0.1:8080",
            "http://localhost.example.com",
            "http://localhost@evil.example.com",
            "http://evil.example.com/localhost",
        ] {
            let e = rest_base(remote).unwrap_err();
            assert!(e.contains("use https://"), "{remote}: {e}");
        }
    }

    #[test]
    fn waits_at_most_two_minutes_except_for_uploads() {
        let http = Http::new();
        let body = serde_json::json!({});
        for payload in [Payload::None, Payload::Json(&body)] {
            let req = attach(http.post("http://localhost/"), &payload)
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(req.timeout(), Some(&REQUEST_TIMEOUT));
        }
        let file = tempfile::NamedTempFile::new().unwrap();
        let upload = Payload::File {
            path: file.path(),
            size: 0,
            media_type: "text/plain",
        };
        let req = attach(http.put("http://localhost/"), &upload)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(req.timeout(), None);
    }

    #[test]
    fn reads_a_problem() {
        let body = br#"{"code":"invalid_field","detail":"One or more fields are invalid.","status":422,
            "errors":[{"pointer":"/title","code":"too_long","detail":"title is at most 1000 characters"},
                      {"pointer":"/due_on","code":"invalid_format","detail":"due_on must be YYYY-MM-DD"}]}"#;
        let p = Problem::from_response(StatusCode::UNPROCESSABLE_ENTITY, body);
        assert_eq!(p.fields.len(), 2);
        let m = p.message();
        assert!(m.contains("422 invalid_field"), "{m}");
        assert!(
            m.contains("/due_on: due_on must be YYYY-MM-DD (invalid_format)"),
            "{m}"
        );

        let p = Problem::from_response(
            StatusCode::CONFLICT,
            "{\"code\":\"x\\u001b[2J\",\"detail\":\"a\\u001b]0;pwned\\u0007b\",\"errors\":[{\"pointer\":\"/t\",\"code\":\"c\",\"detail\":\"d\\r\"}]}".as_bytes(),
        );
        assert!(
            !p.message().chars().any(|c| c.is_control() && c != '\n'),
            "{:?}",
            p.message()
        );
        let p = Problem::from_response(StatusCode::BAD_GATEWAY, b"<html>bad gateway</html>");
        assert_eq!(
            (p.code.as_str(), p.detail.as_str()),
            ("bad_gateway", "<html>bad gateway</html>")
        );
    }

    /// The stream request must not carry a deadline for its whole body: a stream that keeps talking outlives
    /// the silence it is allowed, and one that goes quiet fails with `TimedOut`.
    #[test]
    fn a_talking_stream_outlives_the_silence_and_a_quiet_one_fails() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut r = BufReader::new(sock.try_clone().unwrap());
            let mut line = String::new();
            while r.read_line(&mut line).unwrap() > 2 {
                line.clear();
            }
            sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n")
                .unwrap();
            for _ in 0..8 {
                sock.write_all(b"d\r\n: heartbeat\n\n\r\n").unwrap();
                sleep(Duration::from_millis(300));
            }
            sleep(Duration::from_secs(5));
        });
        let client =
            Client::new(format!("http://127.0.0.1:{port}/rest/v1"), "t".to_owned()).unwrap();
        let mut body = client.stream("/s", 0, Duration::from_secs(1)).unwrap();
        let started = std::time::Instant::now();
        let mut got = String::new();
        let mut buf = [0u8; 64];
        let err = loop {
            match body.read(&mut buf) {
                Ok(0) => panic!("ended"),
                Ok(n) => got.push_str(&String::from_utf8_lossy(&buf[..n])),
                Err(e) => break e,
            }
        };
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert_eq!(got.matches(": heartbeat").count(), 8, "{got}");
        // 8 x 0.3 s of talk is longer than the 1 s silence; then 1 s of quiet.
        assert!(
            started.elapsed() > Duration::from_millis(2900),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn encodes() {
        assert_eq!(encode("a b/c+d"), "a%20b%2Fc%2Bd");
    }
}
