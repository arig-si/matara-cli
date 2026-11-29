//! Judging a delivery: `wo download` saves what a Work Order returned, `wo accept` and `wo reject` decide.

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{BufRead, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    api::{Client, Error, Payload},
    cli::Output,
    money,
    term::printable,
};

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_owned()
}

fn nano(v: &Value, k: &str) -> i64 {
    match v.get(k) {
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        Some(n) => n.as_i64().unwrap_or(0),
        None => 0,
    }
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

/// Asks `question` on a terminal. `--yes` skips it; without a terminal `--yes` is required.
pub fn confirm(question: &str, yes: bool, what: &str) -> Result<(), String> {
    if yes {
        return Ok(());
    }
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        return Err(format!(
            "not asking, because this is not an interactive terminal; pass --yes to {what} without asking"
        ));
    }
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut answer)
        .map_err(|e| format!("reading the answer: {e}"))?;
    if matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
        Ok(())
    } else {
        Err(format!("did not {what}"))
    }
}

fn work_order(client: &Client, id: &str) -> Result<Value, String> {
    client
        .get(&format!("/work_orders/{id}"))
        .map_err(|e| match e {
            Error::Refused(p) if p.status == 404 => {
                format!("no Work Order {id} that this token may see")
            }
            e => e.to_string(),
        })
}

/// The Work Order's own `returned` events, oldest first. Its History lists child items' returns too.
fn returns(client: &Client, id: &str) -> Result<Vec<Value>, String> {
    Ok(client
        .list(&format!("/work_orders/{id}/history?kind=returned"))
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|e| text(e, "work_item_id") == id)
        .collect())
}

/// A name for a File from its label, which comes from the Floor and is not trusted: one path component of
/// letters, digits, `.`, `-` and `_`, never `.` or `..` or hidden.
pub fn safe_name(label: &str, n: usize) -> String {
    let mut s: String = label
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(100)
        .collect();
    s = s.trim_start_matches('.').to_owned();
    if s.is_empty() || s.chars().all(|c| c == '_') {
        s = format!("file-{n}");
    }
    s
}

/// `name`, or `name-2`, `name-3`, … before its extension, whichever is not taken in `dir` or by `used`.
fn free_name(dir: &Path, name: &str, used: &mut HashSet<String>) -> String {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_owned(), format!(".{e}")),
        _ => (name.to_owned(), String::new()),
    };
    let mut candidate = name.to_owned();
    let mut k = 2;
    while used.contains(&candidate) || fs::symlink_metadata(dir.join(&candidate)).is_ok() {
        candidate = format!("{stem}-{k}{ext}");
        k += 1;
    }
    used.insert(candidate.clone());
    candidate
}

fn is_bundle(path: &Path) -> bool {
    let mut head = [0u8; 16];
    File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .map(|n| {
            head[..n].starts_with(b"# v2 git bundle") || head[..n].starts_with(b"# v3 git bundle")
        })
        .unwrap_or(false)
}

fn sha256_of(path: &Path) -> std::io::Result<String> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Clones a bundle without running anything from it: no hooks, no templates, no LFS smudging, objects checked.
fn clone_bundle(bundle: &Path, into: &Path) -> Result<(), String> {
    let git = |args: &[&std::ffi::OsStr], cwd: Option<&Path>| {
        let mut c = Command::new("git");
        c.args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "transfer.fsckObjects=true",
            "-c",
            "filter.lfs.smudge=",
            "-c",
            "filter.lfs.process=",
            "-c",
            "filter.lfs.required=false",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null());
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        c.output()
    };
    let o = git(
        &[
            "clone".as_ref(),
            "--quiet".as_ref(),
            "--template=".as_ref(),
            "--no-recurse-submodules".as_ref(),
            bundle.as_os_str(),
            into.as_os_str(),
        ],
        None,
    )
    .map_err(|e| format!("running git: {e}"))?;
    if !o.status.success() {
        let _ = fs::remove_dir_all(into);
        return Err(String::from_utf8_lossy(&o.stderr).trim().to_owned());
    }
    let bundle_abs = fs::canonicalize(bundle).map_err(|e| e.to_string())?;
    let o = git(
        &[
            "bundle".as_ref(),
            "verify".as_ref(),
            "--quiet".as_ref(),
            bundle_abs.as_os_str(),
        ],
        Some(into),
    )
    .map_err(|e| format!("running git: {e}"))?;
    if !o.status.success() {
        let _ = fs::remove_dir_all(into);
        return Err(format!(
            "git bundle verify failed, so the clone was removed: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(())
}

fn git_on_path() -> bool {
    Command::new("git")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The last eight characters of an id: its random part, short enough for a folder name.
fn short(id: &str) -> String {
    let s: String = id.chars().filter(char::is_ascii_alphanumeric).collect();
    s[s.len().saturating_sub(8)..].to_owned()
}

pub fn download(
    client: &Client,
    id: &str,
    out: Option<&Path>,
    round: Option<i64>,
    force: bool,
    output: Output,
) -> Result<(), String> {
    let wo = work_order(client, id)?;
    let all = returns(client, id)?;
    let ev = match round {
        None => all.last(),
        Some(n) => all.iter().rev().find(|e| e["attempt"].as_i64() == Some(n)),
    };
    let Some(ev) = ev else {
        return Err(match (round, all.is_empty()) {
            (_, true) => format!(
                "Work Order {id} has returned nothing yet; it is {}",
                printable(&text(&wo, "state").replace('_', " "))
            ),
            (Some(n), false) => {
                let rounds: Vec<String> = all.iter().map(|e| e["attempt"].to_string()).collect();
                format!(
                    "--round {n}: Work Order {id} returned in round {} only",
                    rounds.join(", ")
                )
            }
            (None, false) => unreachable!(),
        });
    };
    let n = ev["attempt"].as_i64().unwrap_or(0);
    let state = text(&wo, "state");
    if state != "in_review" {
        eprintln!(
            "Note: Work Order {id} is {}, not in review, so this is round {n}'s delivery as it was then.",
            printable(&state.replace('_', " "))
        );
    }
    let dir = out
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(format!("{}-round-{n}", short(id))));
    match fs::read_dir(&dir) {
        Ok(mut entries) => {
            if entries.next().is_some() && !force {
                return Err(format!(
                    "{} is not empty; give another --out, or pass --force to add to it",
                    dir.display()
                ));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    }

    let floor = text(&wo, "floor_id");
    let message = text(&ev["detail"], "result");
    if !message.is_empty() {
        eprintln!("The delivery of round {n} says:\n{}\n", printable(&message));
    }
    let atts = ev["detail"]["attachments"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut used = HashSet::new();
    let (mut files, mut clones, mut links) = (vec![], vec![], vec![]);
    let has_git = git_on_path();
    for (k, a) in atts.iter().enumerate() {
        let label = text(a, "label");
        let shown = printable(&label);
        let Some(sha) = a["file"]["sha256"].as_str() else {
            let url = text(a, "url");
            eprintln!("Link {shown}: {} (not fetched)", printable(&url));
            links.push(json!({"label": label, "url": url}));
            continue;
        };
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "attachment {shown}: `{}` is not a sha256",
                printable(sha)
            ));
        }
        let sha = sha.to_ascii_lowercase();
        let name = free_name(&dir, &safe_name(&label, k + 1), &mut used);
        let path = dir.join(&name);
        // A part file of its own, made here: nothing the user had is ever removed or written over.
        let part = dir.join(format!(".{name}.{}.part", uuid::Uuid::new_v4().simple()));
        let mut made = false;
        let got = client.download(&format!("/floors/{floor}/files/{sha}/content"), || {
            if made {
                OpenOptions::new().write(true).truncate(true).open(&part)
            } else {
                made = true;
                OpenOptions::new().write(true).create_new(true).open(&part)
            }
        });
        if let Err(e) = got {
            let _ = fs::remove_file(&part);
            return Err(format!("downloading {shown}: {e}"));
        }
        let got = sha256_of(&part).map_err(|e| format!("{}: {e}", part.display()))?;
        if !got.eq_ignore_ascii_case(&sha) {
            let _ = fs::remove_file(&part);
            return Err(format!(
                "{shown}: the content hashes to {got}, not {sha}; nothing was kept of it"
            ));
        }
        fs::rename(&part, &path).map_err(|e| format!("{}: {e}", path.display()))?;
        let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        eprintln!("Saved {shown} as {}", path.display());
        files.push(json!({"label": label, "path": path.display().to_string(), "sha256": sha, "size": size}));
        if is_bundle(&path) {
            if !has_git {
                eprintln!("git is not on PATH, so {} was not cloned", path.display());
                continue;
            }
            let stem = name.strip_suffix(".bundle").unwrap_or(&name);
            let into = dir.join(free_name(&dir, stem, &mut used));
            match clone_bundle(&path, &into) {
                Ok(()) => {
                    eprintln!("Cloned {} into {}", name, into.display());
                    clones.push(json!({"bundle": path.display().to_string(), "path": into.display().to_string()}));
                }
                Err(e) => eprintln!("Could not clone {}: {}", path.display(), printable(&e)),
            }
        }
    }
    if atts.is_empty() {
        eprintln!("The delivery has no attachments.");
    }
    let result = json!({
        "work_order_id": id, "round": n, "dir": dir.display().to_string(), "message": message,
        "files": files, "clones": clones, "links": links,
    });
    match output {
        Output::Json => println!("{}", pretty(&result)),
        Output::Text => {
            for f in &files {
                println!("{}", f["path"].as_str().unwrap_or(""));
            }
            for c in &clones {
                println!("{}", c["path"].as_str().unwrap_or(""));
            }
        }
    }
    Ok(())
}

/// The question asked before deciding, naming the round decided on.
fn question(reject: bool, round: i64) -> String {
    if reject {
        format!("Reject round {round} and send it back to the Floor for another round?")
    } else {
        format!("Accept round {round}? This ends the Work Order, and cannot be undone.")
    }
}

/// Accepts (`reason` None) or rejects the Work Order, after showing what is decided and asking. The Work
/// Order is read again after the question, and nothing is sent if its round or State moved meanwhile.
/// With `key` from a run that failed, the checks are left to Matara, which answers a repeat as it did the first.
pub fn decide(
    client: &Client,
    id: &str,
    reason: Option<&str>,
    yes: bool,
    key: Option<&str>,
    output: Output,
) -> Result<(), String> {
    let wo = work_order(client, id)?;
    let state = text(&wo, "state");
    let round = wo["attempt"].as_i64().unwrap_or(0);
    let verb = if reason.is_some() { "reject" } else { "accept" };
    if state != "in_review" && key.is_none() {
        return Err(format!(
            "Work Order {id} is {}, not returned for review, so it cannot be {verb}ed now",
            printable(&state.replace('_', " "))
        ));
    }
    eprintln!("Work Order  {}", printable(&text(&wo, "title")));
    eprintln!("Round       {round}");
    eprintln!(
        "Spent       {} of {}",
        money::dollars_and_cents(nano(&wo, "spent_nano")),
        money::dollars_and_cents(nano(&wo, "budget_nano"))
    );
    if let Some(r) = reason {
        eprintln!("Reason      {}", printable(r.lines().next().unwrap_or("")));
        if r.lines().count() > 1 {
            eprintln!("            ({} lines)", r.lines().count());
        }
    }
    confirm(
        &question(reason.is_some(), round),
        yes,
        &format!("{verb} it"),
    )?;
    if key.is_none() {
        let now = work_order(client, id)?;
        let (s2, r2) = (text(&now, "state"), now["attempt"].as_i64().unwrap_or(0));
        if s2 != state || r2 != round {
            return Err(format!(
                "Work Order {id} changed while you were asked: it is now {} in round {r2}. Nothing was sent; look again before you {verb}",
                printable(&s2.replace('_', " "))
            ));
        }
    }
    let body = match reason {
        Some(r) => json!({"reason": r}),
        None => json!({}),
    };
    let key = key
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let retry = format!(
        "To finish without acting twice, run the same command again with --idempotency-key {key}"
    );
    let (_, v) = client
        .write(
            Method::POST,
            &format!("/work_items/{id}/{verb}"),
            &key,
            Payload::Json(&body),
        )
        .map_err(|e| match e {
            Error::Refused(p) if p.status == 409 => format!(
                "Matara refused: {}. Someone may have decided it already; run matara wo resume {id} to see",
                p.detail
            ),
            Error::Refused(p) if p.status == 422 && reason.is_some() => {
                let fields: Vec<String> = p.fields.iter().map(|f| f.2.clone()).collect();
                format!(
                    "--reason: {}",
                    if fields.is_empty() {
                        p.detail.clone()
                    } else {
                        fields.join("; ")
                    }
                )
            }
            Error::Refused(p) if p.status < 500 => p.message(),
            e => format!("{e}\nMatara may have done it. {retry}"),
        })?;
    eprintln!(
        "Work Order {id} is {}.",
        printable(&text(&v, "state").replace('_', " "))
    );
    match output {
        Output::Json => println!("{}", pretty(&v)),
        Output::Text => println!("{}", printable(&text(&v, "state"))),
    }
    Ok(())
}

/// What `wo amend` sends: the reply, and the changes to the Work Order that go with it.
pub struct Amendment<'a> {
    pub id: &'a str,
    pub reply: &'a str,
    pub title: Option<&'a str>,
    pub request: Option<&'a str>,
}

/// The first line of `s`, and a note of how many more there are.
fn first_line(s: &str) -> String {
    let n = s.lines().count();
    let first = printable(s.lines().next().unwrap_or(""));
    if n > 1 {
        format!("{first} (+{} more lines)", n - 1)
    } else {
        first
    }
}

/// Answers a Work Order the Floor pushed back, after showing what is sent and asking. The Work Order is read
/// again after the question, and nothing is sent if its State or push back round moved meanwhile. With `key`
/// from a run that failed, the checks are left to Matara, which answers a repeat as it did the first.
pub fn amend(
    client: &Client,
    a: &Amendment,
    yes: bool,
    key: Option<&str>,
    output: Output,
) -> Result<(), String> {
    let id = a.id;
    let wo = work_order(client, id)?;
    let state = text(&wo, "state");
    let round = wo["push_back_round"].as_i64().unwrap_or(0);
    if state != "pushed_back" && key.is_none() {
        return Err(format!(
            "Work Order {id} is {}, not pushed back, so there is nothing to amend",
            printable(&state.replace('_', " "))
        ));
    }
    eprintln!("Work Order  {}", printable(&text(&wo, "title")));
    match (state == "pushed_back", wo["handoff_rounds"].as_i64()) {
        (true, Some(of)) => eprintln!("Push back   {round} of {of}"),
        (true, None) => eprintln!("Push back   {round}"),
        _ => {}
    }
    eprintln!(
        "Spent       {} of {}",
        money::dollars_and_cents(nano(&wo, "spent_nano")),
        money::dollars_and_cents(nano(&wo, "budget_nano"))
    );
    if state == "pushed_back"
        && let Ok(p) = crate::watch::pushed_back(client, id, &wo)
        && !p.reasons.trim().is_empty()
    {
        eprintln!("The Floor   {}", first_line(&p.reasons));
    }
    eprintln!("Reply       {}", first_line(a.reply));
    if let Some(t) = a.title {
        eprintln!("New title   {}", printable(t));
    }
    if let Some(r) = a.request {
        eprintln!("New request {}", first_line(r));
    }
    confirm(
        "Send this to the Floor as your answer to its push back?",
        yes,
        "amend it",
    )?;
    if key.is_none() {
        let now = work_order(client, id)?;
        let (s2, r2) = (
            text(&now, "state"),
            now["push_back_round"].as_i64().unwrap_or(0),
        );
        if s2 != state || r2 != round {
            return Err(format!(
                "Work Order {id} changed while you were asked: it is now {} at push back {r2}. Nothing was sent; look again before you amend",
                printable(&s2.replace('_', " "))
            ));
        }
    }
    let mut body = json!({"reply": a.reply});
    if let Some(t) = a.title {
        body["title"] = json!(t);
    }
    if let Some(r) = a.request {
        body["request"] = json!(r);
    }
    let key = key
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let retry = format!(
        "To finish without acting twice, run the same command again with --idempotency-key {key}"
    );
    let (_, v) = client
        .write(
            Method::POST,
            &format!("/work_items/{id}/amend"),
            &key,
            Payload::Json(&body),
        )
        .map_err(|e| match e {
            Error::Refused(p) if p.status == 409 => format!(
                "Matara refused: {}. Someone may have amended it already; run matara wo resume {id} to see",
                p.detail
            ),
            Error::Refused(p) if p.status == 422 => {
                let flag = |ptr: &str| match ptr {
                    "/reply" => "--reply",
                    "/title" => "--title",
                    "/request" => "--request-file",
                    _ => "the amendment",
                };
                if p.fields.is_empty() {
                    format!("the amendment: {}", p.detail)
                } else {
                    p.fields
                        .iter()
                        .map(|f| format!("{}: {}", flag(&f.0), f.2))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
            Error::Refused(p) if p.status < 500 => p.message(),
            e => format!("{e}\nMatara may have done it. {retry}"),
        })?;
    eprintln!(
        "Work Order {id} is {}.",
        printable(&text(&v, "state").replace('_', " "))
    );
    match output {
        Output::Json => println!("{}", pretty(&v)),
        Output::Text => println!("{}", printable(&text(&v, "state"))),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_files_safely() {
        for (label, name) in [
            ("app.bundle", "app.bundle"),
            ("../../etc/passwd", "passwd"),
            ("/abs/path.txt", "path.txt"),
            ("..\\win\\evil.exe", "evil.exe"),
            ("..", "file-3"),
            (".hidden", "hidden"),
            ("", "file-3"),
            ("répertoire final.md", "r_pertoire_final.md"),
            ("a/", "file-3"),
        ] {
            assert_eq!(safe_name(label, 3), name, "{label}");
        }
        assert_eq!(safe_name(&"x".repeat(300), 1).len(), 100);
    }

    #[test]
    fn never_reuses_a_name() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "").unwrap();
        let mut used = HashSet::new();
        assert_eq!(free_name(dir.path(), "a.txt", &mut used), "a-2.txt");
        assert_eq!(free_name(dir.path(), "a.txt", &mut used), "a-3.txt");
        assert_eq!(free_name(dir.path(), "b", &mut used), "b");
        assert_eq!(free_name(dir.path(), "b", &mut used), "b-2");
    }

    #[test]
    fn asks_about_the_round_shown() {
        assert_eq!(
            question(false, 2),
            "Accept round 2? This ends the Work Order, and cannot be undone."
        );
        assert!(question(true, 3).starts_with("Reject round 3 "));
    }

    #[test]
    fn shortens_ids() {
        assert_eq!(short("01a21269-b270-7500-ba1d-ad5d1028ad8f"), "1028ad8f");
    }
}
