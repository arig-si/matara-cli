//! Judging a delivery: `wo download` saves what a Work Order returned, `wo accept` and `wo reject` decide.

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{BufRead, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    api::{Client, Error, encode},
    cli::Output,
    money,
    term::printable,
    work_order::{item_action, order, root_events, root_id, root_item},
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
    let wo = order(client, id).map_err(|e| e.to_string())?;
    let all = root_events(client, id, root_id(&wo)?, "returned").map_err(|e| e.to_string())?;
    let ev = match round {
        None => all.last(),
        Some(n) => all.iter().rev().find(|e| e["attempt"].as_i64() == Some(n)),
    };
    let Some(ev) = ev else {
        return Err(match (round, all.is_empty()) {
            (_, true) => format!(
                "Work Order {id} has returned nothing yet; it is {}",
                printable(&text(root_item(&wo), "state").replace('_', " "))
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
    let state = text(root_item(&wo), "state");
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
    let message = text(ev, "result");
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
        let got = client.download(&format!("/floors/{floor}/files/{sha}"), || {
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

/// Shows the current Work Order and asks before sending a customer action.
pub fn act(
    client: &Client,
    id: &str,
    action: &str,
    body: Value,
    yes: bool,
    output: Output,
) -> Result<(), String> {
    let wo = order(client, id).map_err(|e| e.to_string())?;
    let root = root_id(&wo)?;
    let item = client
        .get(&format!("/items/{}", encode(root)))
        .map_err(|e| e.to_string())?;
    let item = &item["data"];
    let round = item["attempt"].as_i64().unwrap_or(1);
    eprintln!("Work Order  {}", printable(&text(root_item(&wo), "title")));
    eprintln!("Round       {round}");
    if action == "amend" && item["state"] == "pushed_back" {
        let events = root_events(client, id, root, "pushed_back").map_err(|e| e.to_string())?;
        if let Some(event) = events.last() {
            let detail = &event["detail"];
            if let (Some(number), Some(total)) =
                (detail["round"].as_i64(), detail["rounds"].as_i64())
            {
                eprintln!("Push back   {number} of {total}");
            }
            eprintln!("The Floor   {}", printable(&text(event, "reasons")));
        }
    }
    eprintln!(
        "Spent       {} of {}",
        money::dollars_and_cents(nano(root_item(&wo), "spent_nano")),
        money::dollars_and_cents(nano(root_item(&wo), "budget_nano"))
    );
    if let Some(reason) = body["reason"].as_str() {
        eprintln!("Reason      {}", printable(reason));
    }
    for (field, label) in [
        ("reply", "Reply"),
        ("title", "New title"),
        ("request", "New request"),
    ] {
        if let Some(value) = body[field].as_str() {
            eprintln!(
                "{label:<12}{}",
                printable(value.lines().next().unwrap_or_default())
            );
        }
    }
    confirm(&question(action, round), yes, &format!("{action} it"))?;
    let item = item_action(client, root, action, &body)
        .map_err(|e| match e {
            Error::Unreachable(_) => format!("{e}\nMatara may have received the action. Check `matara wo show {id}` before sending it again."),
            _ => e.to_string(),
        })?;
    let state = text(&item, "state");
    eprintln!(
        "Work Order {id} is {}.",
        printable(&state.replace('_', " "))
    );
    match output {
        Output::Json => println!("{}", pretty(&item)),
        Output::Text => println!("{}", printable(&state)),
    }
    Ok(())
}

fn question(action: &str, round: i64) -> String {
    match action {
        "accept" => format!("Accept round {round}? This ends the Work Order and cannot be undone."),
        "reject" => {
            format!("Reject round {round} and send it back to the Floor for another round?")
        }
        "amend" => "Send this amendment to the Floor?".to_owned(),
        "cancel" => "Cancel this Work Order? This ends it and cannot be undone.".to_owned(),
        _ => unreachable!(),
    }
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
            question("accept", 2),
            "Accept round 2? This ends the Work Order and cannot be undone."
        );
        assert!(question("reject", 3).starts_with("Reject round 3 "));
    }

    #[test]
    fn shortens_ids() {
        assert_eq!(short("00000000-0000-7000-8000-000012345678"), "12345678");
    }
}
