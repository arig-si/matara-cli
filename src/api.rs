//! Authenticated requests to Matara's REST API.

use std::{
    io::Read,
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::Duration,
};

use reqwest::{
    Method, StatusCode,
    blocking::{Client as Http, RequestBuilder, Response, multipart::Form},
    header::{ACCEPT, LOCATION},
    redirect::Policy,
};
use serde_json::Value;

use crate::term::printable;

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
struct SilentBody {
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

/// A refusal by Matara and the details returned in its JSON error.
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
    /// No usable answer or an interrupted file transfer.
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
        let response: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let errors = response.get("errors");
        let detail = errors
            .and_then(|errors| errors.get("detail"))
            .and_then(Value::as_str)
            .map(printable);
        let mut fields = Vec::new();
        if let Some(errors) = errors.and_then(Value::as_object) {
            for (field, messages) in errors {
                if let Some(messages) = messages.as_array() {
                    let pointer = format!("/{}", field.replace('~', "~0").replace('/', "~1"));
                    for message in messages.iter().filter_map(Value::as_str) {
                        fields.push((
                            printable(&pointer),
                            "invalid_field".to_owned(),
                            printable(message),
                        ));
                    }
                }
            }
        }
        let fallback = printable(
            &String::from_utf8_lossy(body)
                .trim()
                .chars()
                .take(300)
                .collect::<String>(),
        );
        Problem {
            status: status.as_u16(),
            code: if fields.is_empty() {
                status
                    .canonical_reason()
                    .unwrap_or("error")
                    .to_lowercase()
                    .replace(' ', "_")
            } else {
                "invalid_field".to_owned()
            },
            detail: detail.unwrap_or_else(|| {
                if !fields.is_empty() {
                    "One or more fields are invalid.".to_owned()
                } else if fallback.is_empty() {
                    "no detail given".to_owned()
                } else {
                    fallback
                }
            }),
            fields,
        }
    }
}

impl Client {
    pub fn new(base: String, token: String) -> Result<Client, String> {
        let mut http = Http::builder()
            .connect_timeout(Duration::from_secs(15))
            // A connection nobody answers on is closed by the system, also where a read waits for it in the
            // background (see `open_silent`).
            .tcp_keepalive(Duration::from_secs(30))
            .timeout(None)
            // A redirect would carry the token to another address; the user passes the final address instead.
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .user_agent(concat!("matara-cli/", env!("CARGO_PKG_VERSION")));
        if base.strip_prefix("http://").is_some_and(is_local) {
            http = http.no_proxy();
        }
        let http = http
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

    /// Downloads into a file made by `open`, with an inactivity timeout.
    pub fn download(
        &self,
        path: &str,
        mut open: impl FnMut() -> std::io::Result<std::fs::File>,
    ) -> Result<(), Error> {
        let (status, mut body) =
            self.open_silent(self.request(Method::GET, path), self.download_silence)?;
        if !status.is_success() {
            let mut bytes = Vec::new();
            let _ = body.read_to_end(&mut bytes);
            return Err(Error::Refused(Problem::from_response(status, &bytes)));
        }
        let mut file = open().map_err(|e| Error::Unreachable(format!("writing: {e}")))?;
        std::io::copy(&mut body, &mut file)
            .map_err(|e| Error::Unreachable(format!("the download was cut off: {e}")))?;
        Ok(())
    }

    /// Reads on another thread to bound the wait for each part of a download.
    fn open_silent(
        &self,
        req: RequestBuilder,
        silence: Duration,
    ) -> Result<(StatusCode, SilentBody), Error> {
        let (tx, rx) = mpsc::sync_channel(1);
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
        json_response(self.request(Method::GET, path).timeout(REQUEST_TIMEOUT))
            .map(|(_, value)| value)
    }

    /// The body of a GET as it is, for a File's content.
    pub fn get_bytes(&self, path: &str) -> Result<Vec<u8>, Error> {
        let (_, body) = response_body(self.request(Method::GET, path).timeout(REQUEST_TIMEOUT))?;
        Ok(body)
    }

    /// Every item of a collection, following Phoenix's `next_after` cursor.
    pub fn list(&self, path: &str) -> Result<Vec<Value>, Error> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let first = format!("{path}{sep}limit=100");
        let mut next = first.clone();
        let mut out = Vec::new();
        loop {
            let mut page = self.get(&next)?;
            let data = page
                .get_mut("data")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| Error::Unreachable(format!("GET {next}: expected a data array")))?;
            out.append(data);
            let after = match page.get("next_after") {
                None | Some(Value::Null) => return Ok(out),
                Some(Value::String(cursor)) if !cursor.is_empty() => encode(cursor),
                Some(Value::Number(cursor)) => cursor.to_string(),
                _ => {
                    return Err(Error::Unreachable(format!(
                        "GET {next}: invalid next_after cursor"
                    )));
                }
            };
            next = format!("{first}&after={after}");
        }
    }

    pub fn write(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), Error> {
        let request = self.request(method, path).timeout(REQUEST_TIMEOUT);
        json_response(match body {
            Some(value) => request.json(value),
            None => request,
        })
    }

    pub fn upload(&self, path: &str, form: Form) -> Result<Value, Error> {
        json_response(self.request(Method::POST, path).multipart(form)).map(|(_, value)| value)
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }
}

fn json_response(request: RequestBuilder) -> Result<(u16, Value), Error> {
    let (status, body) = response_body(request.header(ACCEPT, "application/json"))?;
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| Error::Unreachable(format!("the answer from Matara is not JSON: {e}")))?
    };
    Ok((status, value))
}

fn response_body(request: RequestBuilder) -> Result<(u16, Vec<u8>), Error> {
    let response = request
        .send()
        .map_err(|e| Error::Unreachable(describe(&e)))?;
    if let Some(error) = redirected(&response) {
        return Err(error);
    }
    let status = response.status();
    let body = response.bytes();
    if !status.is_success() {
        return Err(Error::Refused(Problem::from_response(
            status,
            &body.unwrap_or_default(),
        )));
    }
    let body = body.map_err(|e| {
        Error::Unreachable(format!(
            "the answer from Matara was cut off: {}",
            describe(&e)
        ))
    })?;
    Ok((status.as_u16(), body.to_vec()))
}

/// A redirect is never followed, so the token cannot travel to another address; it is reported with where it led.
fn redirected(resp: &Response) -> Option<Error> {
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

/// The base of Matara's Runtime API for the address a user gives, next to its REST base.
pub fn runtime_base(url: &str) -> Result<String, String> {
    let rest = rest_base(url)?;
    let root = rest.strip_suffix("/rest/v1").unwrap_or(&rest);
    Ok(format!("{root}/runtime/v1"))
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
            "ftp://example.com",
            "https://",
            "https://example.com/?a=1",
        ] {
            assert!(rest_base(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn finds_the_runtime_base() {
        for (given, base) in [
            (
                "https://matara.example.com",
                "https://matara.example.com/runtime/v1",
            ),
            (
                "http://localhost:4000/rest/v1/",
                "http://localhost:4000/runtime/v1",
            ),
            (
                "https://example.com/matara",
                "https://example.com/matara/runtime/v1",
            ),
        ] {
            assert_eq!(runtime_base(given).as_deref(), Ok(base), "{given}");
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
            "http://192.0.2.1:8080",
            "http://localhost.example.com",
            "http://localhost@evil.example.com",
            "http://evil.example.com/localhost",
        ] {
            let e = rest_base(remote).unwrap_err();
            assert!(e.contains("use https://"), "{remote}: {e}");
        }
    }

    #[test]
    fn reads_a_problem() {
        let body = br#"{"errors":{"title":["title is at most 1000 characters"],
                                   "due_on":["due_on must be YYYY-MM-DD"]}}"#;
        let p = Problem::from_response(StatusCode::UNPROCESSABLE_ENTITY, body);
        assert_eq!(p.fields.len(), 2);
        let m = p.message();
        assert!(m.contains("422 invalid_field"), "{m}");
        assert!(
            m.contains("/due_on: due_on must be YYYY-MM-DD (invalid_field)"),
            "{m}"
        );

        let p = Problem::from_response(
            StatusCode::CONFLICT,
            br#"{"errors":{"detail":"a]0;pwnedb"}}"#,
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

    #[test]
    fn encodes() {
        assert_eq!(encode("a b/c+d"), "a%20b%2Fc%2Bd");
    }
}
