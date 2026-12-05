//! `matara docker login`: signs the model proxy in to a provider. The proxy does the sign-in itself and keeps it in
//! its own volume; the CLI never reads, copies or prints a provider token. It only asks the proxy's management API
//! who is signed in.
//!
//! The provider sends the browser back to a port on this machine (Claude 54545, Codex 1455). That port is opened
//! only while `login` runs: it starts a short-lived container from the proxy image with the port published on
//! 127.0.0.1, and the container writes the sign-in into the proxy's volume.

use std::{
    io::Read,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

use clap::{Args, ValueEnum};
use reqwest::blocking::Client;
use serde_json::{Value, json};

use super::{
    Settings, Where,
    docker::{self, Compose},
    say,
};
use crate::term::printable;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Provider {
    Claude,
    Codex,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Provider::Claude => "claude",
            Provider::Codex => "codex",
        }
    }
    /// The names the proxy may call this provider in a credential.
    fn known_as(self) -> &'static [&'static str] {
        match self {
            Provider::Claude => &["claude", "anthropic"],
            Provider::Codex => &["codex", "openai"],
        }
    }
}

#[derive(Debug, Args)]
pub struct LoginArgs {
    #[command(flatten)]
    pub at: Where,
    /// The provider whose account the Floors' runners use through the proxy
    provider: Provider,
    /// Sign in again although the proxy is signed in already
    #[arg(long)]
    force: bool,
    /// Codex only: sign in with a code typed at a web page, which needs no port on this machine
    #[arg(long)]
    device_code: bool,
}

/// One account the proxy holds, and whether it can be used.
struct Account {
    who: String,
    usable: bool,
    status: String,
}

impl Account {
    fn describe(&self) -> String {
        if self.usable {
            self.who.clone()
        } else {
            format!("{} (needs a new sign-in: {})", self.who, self.status)
        }
    }
}

/// The proxy's management API on this machine, and the key that opens it.
struct Proxy {
    http: Client,
    base: String,
    key: String,
}

impl Proxy {
    fn open(dir: &Path, s: &Settings) -> Result<Proxy, String> {
        if s.get(super::EXTERNAL_PROXY_URL).is_some() {
            return Err(
                "This installation uses an external model proxy. Manage its sign-ins directly."
                    .to_owned(),
            );
        }
        let (Some(port), Some(key)) = (s.get("PROXY_PORT"), s.get("PROXY_MANAGEMENT_KEY")) else {
            return Err(format!(
                "no Matara was set up by `matara docker up` in {}: run `matara docker up`",
                dir.display()
            ));
        };
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Proxy {
            http,
            base: format!("http://localhost:{port}/v8/management"),
            key: key.to_owned(),
        })
    }

    fn accounts(&self, provider: Provider) -> Result<Vec<Account>, String> {
        let resp = self
            .http
            .get(format!("{}/credentials", self.base))
            .bearer_auth(&self.key)
            .send()
            .map_err(|_| {
                "the model proxy does not answer: is it running? See `matara docker status`"
                    .to_owned()
            })?;
        let status = resp.status();
        let body: Value = resp.json().unwrap_or(Value::Null);
        if !status.is_success() {
            let why = body["error"].as_str().unwrap_or("no reason given");
            return Err(format!(
                "the model proxy answered {status}: {}",
                printable(why)
            ));
        }
        let files = body["files"].as_array().map_or(&[][..], |f| f.as_slice());
        Ok(files
            .iter()
            .filter(|f| {
                provider
                    .known_as()
                    .contains(&f["provider"].as_str().unwrap_or("").to_lowercase().as_str())
            })
            .map(|f| {
                let status = f["status"].as_str().unwrap_or("active");
                Account {
                    who: printable(
                        f["email"]
                            .as_str()
                            .or(f["name"].as_str())
                            .unwrap_or("an account"),
                    ),
                    usable: f["disabled"] != true && matches!(status, "active" | "ok" | "ready"),
                    status: printable(status),
                }
            })
            .collect())
    }

    fn signed_in(&self, provider: Provider) -> Result<Vec<String>, String> {
        Ok(self
            .accounts(provider)?
            .iter()
            .filter(|a| a.usable)
            .map(|a| a.who.clone())
            .collect())
    }
}

pub fn run(dir: &Path, a: &LoginArgs) -> Result<(), String> {
    let settings = Settings::load(dir)?;
    let proxy = Proxy::open(dir, &settings)?;
    if let Some(port) = settings.get("MATARA_PORT") {
        say(format!("Matara runs at http://localhost:{port}"));
    }
    let name = a.provider.name();
    if a.device_code && a.provider != Provider::Codex {
        return Err(
            "--device-code is for codex only; Claude signs in through its callback port".to_owned(),
        );
    }
    let signed_in = proxy.signed_in(a.provider)?;
    if !signed_in.is_empty() && !a.force {
        say(format!(
            "The model proxy is signed in to {name} as {}. Nothing to do; --force signs in again.",
            signed_in.join(", ")
        ));
        return Ok(());
    }
    let (flag, port) = match (a.provider, a.device_code) {
        (Provider::Claude, _) => ("-claude-login", Some(54545)),
        (Provider::Codex, false) => ("-codex-login", Some(1455)),
        (Provider::Codex, true) => ("-codex-device-login", None),
    };
    let compose = a.at.compose()?;
    let container = format!("{}-login-{}", compose.project, std::process::id());
    let publish = port.map(|p| format!("127.0.0.1:{p}:{p}"));
    let mut args = vec!["run", "--rm", "--no-deps", "-T", "--name", &container];
    if let Some(p) = &publish {
        args.extend(["-p", p]);
    }
    args.extend([
        "model-proxy",
        "/CLIProxyAPI/CLIProxyAPI",
        "-config",
        "/config/cliproxy.yaml",
        flag,
    ]);
    if port.is_some() {
        args.push("-no-browser");
    }
    say(match port {
        Some(p) => format!(
            "Signing the model proxy in to {name}. Open this address in a browser on this machine (port {p} is open on 127.0.0.1 only until the sign-in ends). If the browser is on another machine, sign in there and paste the callback URL here when asked. Ctrl-C cancels."
        ),
        None => format!(
            "Signing the model proxy in to {name}. Open the address below in any browser and type the code. Ctrl-C cancels."
        ),
    });
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag_set = cancelled.clone();
    ctrlc::set_handler(move || flag_set.store(true, Ordering::SeqCst))
        .map_err(|e| e.to_string())?;
    let outcome = run_helper(&compose, &args, &cancelled)?;
    match outcome {
        Outcome::Cancelled => {
            docker::remove_container(&container);
            say("Sign-in cancelled");
            std::process::exit(130);
        }
        Outcome::Failed => {
            docker::remove_container(&container);
            return Err(format!(
                "the sign-in did not finish; if port {} is taken, close what uses it and run `matara docker login {name}` again",
                port.map_or_else(|| "-".to_owned(), |p| p.to_string())
            ));
        }
        Outcome::Done => {}
    }
    // The running proxy watches its sign-in folder; if it has not noticed the new file, a restart makes it.
    let mut who = proxy.signed_in(a.provider)?;
    if who.is_empty() {
        compose.run(&["restart", "model-proxy"])?;
        for _ in 0..15 {
            std::thread::sleep(Duration::from_secs(2));
            who = proxy.signed_in(a.provider).unwrap_or_default();
            if !who.is_empty() {
                break;
            }
        }
    }
    if who.is_empty() {
        return Err(format!(
            "the sign-in ended but the model proxy shows no usable {name} account; see `matara docker status`"
        ));
    }
    say(format!("Signed in to {name} as {}.", who.join(", ")));
    Ok(())
}

enum Outcome {
    Done,
    Cancelled,
    Failed,
}

/// Runs the helper container and shows its output without the noise `Filter` knows. Stops it when `cancelled` is set.
fn run_helper(compose: &Compose, args: &[&str], cancelled: &AtomicBool) -> Result<Outcome, String> {
    let mut child = compose.spawn(args)?;
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    for mut pipe in [
        Box::new(child.stdout.take().expect("piped")) as Box<dyn Read + Send>,
        Box::new(child.stderr.take().expect("piped")),
    ] {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let mut filter = Filter::default();
    loop {
        if cancelled.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(Outcome::Cancelled);
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => {
                for line in filter.feed(&String::from_utf8_lossy(&chunk)) {
                    eprintln!("{line}");
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    for line in filter.finish() {
        eprintln!("{line}");
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if cancelled.load(Ordering::SeqCst) {
        return Ok(Outcome::Cancelled);
    }
    if status.success() {
        return Ok(Outcome::Done);
    }
    // What was left out may say why it failed.
    if !filter.hidden.is_empty() {
        eprintln!("What the sign-in container printed besides the address:");
        for line in filter.hidden.iter().rev().take(25).rev() {
            eprintln!("  {line}");
        }
    }
    Ok(Outcome::Failed)
}

/// Picks what to show out of the proxy's output. It leaves out only what it knows is noise here: the version banner,
/// timestamped log lines, the lead-in to the address, and the block that explains SSH tunnels to a remote server
/// (which does not apply on this machine). Everything else is shown, and what is left out is kept, to be shown when
/// the sign-in fails.
#[derive(Default)]
struct Filter {
    partial: String,
    in_tunnel_block: bool,
    rules_seen: usize,
    prompted: bool,
    hidden: Vec<String>,
}

impl Filter {
    /// The lines to show for what arrived.
    fn feed(&mut self, chunk: &str) -> Vec<String> {
        self.partial.push_str(chunk);
        let mut shown = Vec::new();
        while let Some(end) = self.partial.find('\n') {
            let line: String = self.partial.drain(..=end).collect();
            shown.extend(self.line(line.trim_end()));
        }
        // The prompt for a pasted callback URL has no line break: it is shown once it is complete, at its colon.
        if !self.prompted
            && self.partial.contains("Paste the callback URL")
            && self.partial.trim_end().ends_with(':')
        {
            self.prompted = true;
            shown.push(printable(self.partial.trim()));
            self.partial.clear();
        }
        shown
    }

    /// What is still held when the output ends: a last line without a line break.
    fn finish(&mut self) -> Vec<String> {
        let rest = std::mem::take(&mut self.partial);
        self.line(rest.trim_end()).into_iter().collect()
    }

    fn line(&mut self, line: &str) -> Option<String> {
        let text = line.trim();
        if text.is_empty() {
            return None;
        }
        if text.contains("To authenticate from a remote machine") {
            self.in_tunnel_block = true;
            self.rules_seen = 0;
        }
        if self.in_tunnel_block {
            if text.starts_with("====") {
                self.rules_seen += 1;
                // The block is closed by its second ruler; the first follows the lead-in line.
                self.in_tunnel_block = self.rules_seen < 2;
            }
            return self.hide(text);
        }
        if is_noise(text) {
            return self.hide(text);
        }
        if text.contains("Paste the callback URL") {
            self.prompted = true;
        }
        Some(printable(text))
    }

    fn hide(&mut self, text: &str) -> Option<String> {
        self.hidden.push(printable(text));
        None
    }
}

fn is_noise(text: &str) -> bool {
    let timestamped_log = text
        .strip_prefix('[')
        .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()));
    timestamped_log
        || text.starts_with("CLIProxyAPI Version")
        || text.starts_with("Visit the following URL")
        || text.starts_with("Waiting for") && text.contains("callback")
}

fn each_provider(dir: &Path, settings: &Settings) -> Vec<(Provider, Result<Vec<Account>, String>)> {
    let Ok(proxy) = Proxy::open(dir, settings) else {
        return Vec::new();
    };
    [Provider::Claude, Provider::Codex]
        .map(|p| (p, proxy.accounts(p)))
        .into()
}

/// One line per provider for `matara docker status`; a proxy that cannot be asked is said, not hidden.
pub fn print_signins(dir: &Path, settings: &Settings) {
    for (p, accounts) in each_provider(dir, settings) {
        let line = match accounts {
            Ok(a) if a.is_empty() => format!("not signed in (matara docker login {})", p.name()),
            Ok(a) => format!(
                "signed in as {}",
                a.iter()
                    .map(Account::describe)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Err(e) => e,
        };
        println!("Model proxy, {:<6} {line}", p.name());
    }
}

pub fn signins(dir: &Path, settings: &Settings) -> Vec<Value> {
    each_provider(dir, settings)
        .into_iter()
        .map(|(p, accounts)| match accounts {
            Ok(a) => {
                let accounts: Vec<Value> = a
                    .iter()
                    .map(|a| json!({"account": a.who, "usable": a.usable, "status": a.status}))
                    .collect();
                json!({"provider": p.name(), "accounts": accounts, "error": null})
            }
            Err(e) => json!({"provider": p.name(), "accounts": [], "error": e}),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT: &str = "\nCLIProxyAPI Version: v8.1.1\n[2026-01-01 12:07:58] [info ] [main.go:609] CLIProxyAPI Version: v8.1.1\nTo authenticate from a remote machine, an SSH tunnel may be required.\n================\n  Run one of the following commands on your local machine (NOT the server):\n  ssh -L 54545:127.0.0.1:54545 root@203.0.113.9 -p 22\n================\nVisit the following URL to continue authentication:\nhttps://claude.example.com/oauth/authorize?client_id=x&code=true&state=y\nWaiting for Claude authentication callback...\nPaste the callback URL (or press Enter to keep waiting): ";

    fn all(f: &mut Filter, text: &str, piece: usize) -> Vec<String> {
        let mut shown: Vec<String> = text
            .as_bytes()
            .chunks(piece)
            .flat_map(|p| f.feed(std::str::from_utf8(p).unwrap()))
            .collect();
        shown.extend(f.finish());
        shown
    }

    #[test]
    fn hides_only_what_it_knows_is_noise() {
        let mut f = Filter::default();
        let shown = all(&mut f, OUTPUT, 7);
        assert_eq!(
            shown,
            [
                "https://claude.example.com/oauth/authorize?client_id=x&code=true&state=y",
                "Paste the callback URL (or press Enter to keep waiting):"
            ]
        );
        assert!(
            f.hidden.iter().any(|l| l.contains("203.0.113.9")) && f.hidden.len() == 9,
            "{:?}",
            f.hidden
        );
    }

    #[test]
    fn a_reworded_address_line_and_a_docker_error_are_shown() {
        let mut f = Filter::default();
        let shown = all(
            &mut f,
            "Open this link to sign in: https://claude.example.com/x?a=1&b=2\nError response from daemon: pull access denied for matara/x\n",
            64,
        );
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert!(
            shown[0].contains("https://claude.example.com/x?a=1&b=2")
                && shown[1].contains("pull access denied")
        );
    }

    #[test]
    fn a_last_line_without_a_line_break_is_shown() {
        let mut f = Filter::default();
        let shown = all(&mut f, "network matara-stack not found", 5);
        assert_eq!(shown, ["network matara-stack not found"]);
    }
}
