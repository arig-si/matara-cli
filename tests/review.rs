//! `matara wo download`, `accept` and `reject` against a fake Matara.

use std::{
    collections::HashMap,
    path::Path,
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path as UrlPath, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const ORDER: &str = "01900000-0000-7000-8000-0000000000c1";
const CHILD: &str = "01900000-0000-7000-8000-0000000000c2";
const FLOOR: &str = "01900000-0000-7000-8000-0000000000f1";

struct Fake {
    wo: Value,
    events: Vec<Value>,
    /// File content by sha256 as served; a wrong one tests the check.
    files: HashMap<String, Vec<u8>>,
    /// `(path, Idempotency-Key, body)` of each decision.
    decisions: Vec<(String, String, Value)>,
    /// Reads of the Work Order so far, and the read after which another round has started.
    gets: usize,
    new_round_after_get: Option<usize>,
    /// Decisions whose answer is lost (500 after acting); a repeat with the same key gets the first answer.
    fail_decisions: usize,
    replies: HashMap<String, Value>,
    /// Serve a File's first bytes, then nothing, and keep the connection open.
    stall_files: bool,
}

type Shared = Arc<Mutex<Fake>>;

fn sha(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn returned(item: &str, attempt: i64, result: &str, atts: Value) -> Value {
    json!({"kind": "returned", "work_order_id": ORDER, "work_item_id": item, "attempt": attempt,
           "detail": {"result": result, "attachments": atts}})
}

fn file_att(label: &str, content: &[u8]) -> Value {
    json!({"label": label, "url": null, "file": {"sha256": sha(content), "size": content.len()}})
}

fn fake() -> Fake {
    Fake {
        wo: json!({"id": ORDER, "kind": "work_order", "title": "ExampleMem Lite", "state": "in_review", "attempt": 2,
                   "budget_nano": "5000000000", "spent_nano": "3500000000", "floor_id": FLOOR}),
        events: vec![],
        files: HashMap::new(),
        decisions: vec![],
        gets: 0,
        new_round_after_get: None,
        fail_decisions: 0,
        replies: HashMap::new(),
        stall_files: false,
    }
}

/// A Work Order returned twice, with a child's return between, and the files of the second return.
fn delivered(bundle: Option<&[u8]>) -> Fake {
    let mut f = fake();
    let notes = b"round two notes\n".to_vec();
    let evil = b"not outside".to_vec();
    let mut atts = vec![
        file_att("notes.md", &notes),
        file_att("../../evil.txt", &evil),
        json!({"label": "Demo", "url": "https://demo.example.com/", "file": null}),
    ];
    f.files.insert(sha(&notes), notes);
    f.files.insert(sha(&evil), evil);
    if let Some(b) = bundle {
        atts.push(file_att("app.bundle", b));
        f.files.insert(sha(b), b.to_vec());
    }
    let first = b"round one".to_vec();
    f.events = vec![
        returned(ORDER, 1, "First try.", json!([file_att("old.md", &first)])),
        returned(
            CHILD,
            1,
            "Child result.",
            json!([file_att("child.md", b"child")]),
        ),
        returned(ORDER, 2, "Second try: see notes.", Value::Array(atts)),
    ];
    f.files.insert(sha(&first), first);
    f
}

fn missing() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"status": 404, "code": "not_found", "detail": "No such resource."})),
    )
        .into_response()
}

async fn work_order(State(s): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    if id != ORDER {
        return missing();
    }
    let mut f = s.lock().unwrap();
    f.gets += 1;
    let wo = f.wo.clone();
    if f.new_round_after_get == Some(f.gets) {
        f.wo["attempt"] = json!(3);
        if f.wo.get("push_back_round").is_some() {
            f.wo["push_back_round"] = json!(3);
        }
    }
    Json(wo).into_response()
}

async fn history(State(s): State<Shared>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let f = s.lock().unwrap();
    let data: Vec<Value> = f
        .events
        .iter()
        .filter(|e| q.get("kind").is_none_or(|k| e["kind"] == k.as_str()))
        .cloned()
        .collect();
    Json(json!({"data": data, "next_cursor": null}))
}

async fn content(
    State(s): State<Shared>,
    UrlPath((floor, sha)): UrlPath<(String, String)>,
) -> Response {
    if floor != FLOOR {
        return missing();
    }
    let f = s.lock().unwrap();
    match f.files.get(&sha) {
        Some(_) if f.stall_files => {
            use futures::StreamExt;
            let body = futures::stream::once(async {
                Ok::<_, std::io::Error>(Bytes::from_static(b"the first bytes"))
            })
            .chain(futures::stream::pending());
            axum::body::Body::from_stream(body).into_response()
        }
        Some(b) => (StatusCode::OK, Bytes::from(b.clone())).into_response(),
        None => missing(),
    }
}

async fn decide(
    State(s): State<Shared>,
    UrlPath((id, verb)): UrlPath<(String, String)>,
    h: HeaderMap,
    body: Bytes,
) -> Response {
    let mut f = s.lock().unwrap();
    if id != ORDER {
        return missing();
    }
    let key = h
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if let Some(first) = f.replies.get(&key) {
        return Json(first.clone()).into_response();
    }
    let needs = if verb == "amend" {
        "pushed_back"
    } else {
        "in_review"
    };
    if f.wo["state"] != needs {
        return (StatusCode::CONFLICT, Json(json!({"status": 409, "code": "invalid_state", "detail": format!("The Work Item is not {needs}.")}))).into_response();
    }
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    f.decisions.push((verb.clone(), key.clone(), body));
    f.wo["state"] = json!(match verb.as_str() {
        "accept" => "accepted",
        "amend" => "in_handoff",
        _ => "in_work",
    });
    let reply = f.wo.clone();
    f.replies.insert(key, reply.clone());
    if f.fail_decisions > 0 {
        f.fail_decisions -= 1;
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"status": 500, "code": "internal_error", "detail": "An internal error occurred."})),
        )
            .into_response();
    }
    Json(reply).into_response()
}

fn serve(f: Fake) -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(f));
    let app = Router::new()
        .route("/rest/v1/work_orders/{id}", get(work_order))
        .route("/rest/v1/work_orders/{id}/history", get(history))
        .route("/rest/v1/floors/{floor}/files/{sha}/content", get(content))
        .route("/rest/v1/work_items/{id}/{verb}", post(decide))
        .with_state(state.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    (format!("http://{}", rx.recv().unwrap()), state)
}

fn matara(url: &str, cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args(args)
        .current_dir(cwd)
        .env("MATARA_URL", url)
        .env("MATARA_TOKEN", "mtr_test")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// A git bundle of one commit on main, holding a hook-looking file that must never run.
fn bundle() -> Option<Vec<u8>> {
    let dir = tempfile::tempdir().ok()?;
    let run = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .ok()
            .filter(|o| o.status.success())
    };
    run(&["init", "-q", "-b", "main"])?;
    std::fs::write(dir.path().join("README.md"), "the app\n").ok()?;
    run(&["add", "README.md"])?;
    run(&["commit", "-q", "-m", "app"])?;
    run(&["bundle", "create", "app.bundle", "--all"])?;
    std::fs::read(dir.path().join("app.bundle")).ok()
}

#[test]
fn downloads_the_latest_delivery_into_its_own_folder() {
    let b = bundle();
    let (url, _) = serve(delivered(b.as_deref()));
    let cwd = tempfile::tempdir().unwrap();
    let o = matara(&url, cwd.path(), &["wo", "download", ORDER]);
    assert!(o.status.success(), "{}", err(&o));

    let dir = cwd.path().join("000000c1-round-2");
    assert_eq!(
        std::fs::read(dir.join("notes.md")).unwrap(),
        b"round two notes\n"
    );
    assert_eq!(std::fs::read(dir.join("evil.txt")).unwrap(), b"not outside");
    assert!(!cwd.path().join("evil.txt").exists());
    assert!(!dir.join("old.md").exists() && !dir.join("child.md").exists());
    let out: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(out["round"], 2);
    assert_eq!(out["message"], "Second try: see notes.");
    assert_eq!(out["links"][0]["url"], "https://demo.example.com/");
    assert_eq!(out["files"][1]["label"], "../../evil.txt");
    let e = err(&o);
    assert!(
        e.contains("The delivery of round 2 says:\nSecond try: see notes."),
        "{e}"
    );
    assert!(
        e.contains("Link Demo: https://demo.example.com/ (not fetched)"),
        "{e}"
    );
    if b.is_some() {
        assert_eq!(
            std::fs::read_to_string(dir.join("app/README.md")).unwrap(),
            "the app\n"
        );
        assert_eq!(out["clones"][0]["path"], "000000c1-round-2/app");
        assert!(
            !dir.join("app/.git/hooks")
                .read_dir()
                .is_ok_and(|mut d| d.next().is_some())
        );
    }
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".part"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn a_download_that_stalls_mid_file_fails_clearly_and_leaves_no_file() {
    let mut f = delivered(None);
    f.stall_files = true;
    let (url, _) = serve(f);
    let cwd = tempfile::tempdir().unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .env("MATARA_DOWNLOAD_SILENCE_SECS", "1")
        .args(["wo", "download", ORDER])
        .current_dir(cwd.path())
        .env("MATARA_URL", &url)
        .env("MATARA_TOKEN", "mtr_test")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!o.status.success());
    let e = err(&o);
    assert!(
        e.contains("downloading notes.md") && e.contains("cut off"),
        "{e}"
    );
    let left: Vec<_> = std::fs::read_dir(cwd.path().join("000000c1-round-2"))
        .map(|d| d.map(|e| e.unwrap().file_name()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "left behind: {left:?}");
}

#[test]
fn downloads_an_earlier_round_and_refuses_a_full_folder() {
    let (url, _) = serve(delivered(None));
    let cwd = tempfile::tempdir().unwrap();
    std::fs::create_dir(cwd.path().join("review")).unwrap();
    std::fs::write(cwd.path().join("review/mine.txt"), "keep").unwrap();

    let o = matara(
        &url,
        cwd.path(),
        &["wo", "download", ORDER, "--round", "1", "--out", "review"],
    );
    assert!(!o.status.success());
    assert!(
        err(&o).contains("review is not empty; give another --out, or pass --force"),
        "{}",
        err(&o)
    );

    let o = matara(
        &url,
        cwd.path(),
        &[
            "wo", "download", ORDER, "--round", "1", "--out", "review", "--force", "-o", "text",
        ],
    );
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(String::from_utf8_lossy(&o.stdout), "review/old.md\n");
    assert_eq!(
        std::fs::read(cwd.path().join("review/old.md")).unwrap(),
        b"round one"
    );
    assert_eq!(
        std::fs::read(cwd.path().join("review/mine.txt")).unwrap(),
        b"keep"
    );

    let o = matara(&url, cwd.path(), &["wo", "download", ORDER, "--round", "3"]);
    assert!(
        err(&o).contains("--round 3: Work Order") && err(&o).contains("round 1, 2 only"),
        "{}",
        err(&o)
    );
}

#[test]
fn says_when_nothing_was_returned_and_keeps_no_bad_file() {
    let mut f = fake();
    f.wo["state"] = json!("in_work");
    let (url, _) = serve(f);
    let cwd = tempfile::tempdir().unwrap();
    let o = matara(&url, cwd.path(), &["wo", "download", ORDER]);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("has returned nothing yet; it is in work"),
        "{}",
        err(&o)
    );

    let mut f = delivered(None);
    let notes = sha(b"round two notes\n");
    f.files.insert(notes, b"tampered".to_vec());
    let (url, _) = serve(f);
    let o = matara(&url, cwd.path(), &["wo", "download", ORDER, "--out", "x"]);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("notes.md: the content hashes to"),
        "{}",
        err(&o)
    );
    let kept: Vec<_> = std::fs::read_dir(cwd.path().join("x")).unwrap().collect();
    assert!(kept.is_empty(), "{kept:?}");
}

#[test]
fn accepts_a_work_order_in_review() {
    let (url, s) = serve(fake());
    let cwd = tempfile::tempdir().unwrap();
    let o = matara(&url, cwd.path(), &["wo", "accept", ORDER]);
    assert!(!o.status.success());
    assert!(err(&o).contains("pass --yes to accept it"), "{}", err(&o));
    assert!(s.lock().unwrap().decisions.is_empty());

    let o = matara(&url, cwd.path(), &["wo", "accept", ORDER, "--yes"]);
    assert!(o.status.success(), "{}", err(&o));
    let e = err(&o);
    assert!(
        e.contains("Round       2") && e.contains("Spent       $3.50 of $5.00"),
        "{e}"
    );
    let d = s.lock().unwrap().decisions.clone();
    assert_eq!(d.len(), 1);
    assert_eq!((d[0].0.as_str(), &d[0].2), ("accept", &json!({})));
    assert!(!d[0].1.is_empty());

    let o = matara(&url, cwd.path(), &["wo", "accept", ORDER, "--yes"]);
    assert!(
        err(&o).contains("is accepted, not returned for review, so it cannot be accepted now"),
        "{}",
        err(&o)
    );
    assert_eq!(s.lock().unwrap().decisions.len(), 1);
}

#[test]
fn rejects_with_the_reason_as_written() {
    let (url, s) = serve(fake());
    let cwd = tempfile::tempdir().unwrap();
    let reason = "The README misses the port.\n\n  - say $PORT\n";
    std::fs::write(cwd.path().join("review.md"), reason).unwrap();

    let o = matara(&url, cwd.path(), &["wo", "reject", ORDER, "--yes"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("--reason"), "{}", err(&o));

    let o = matara(
        &url,
        cwd.path(),
        &["wo", "reject", ORDER, "--reason-file", "review.md", "--yes"],
    );
    assert!(o.status.success(), "{}", err(&o));
    let d = s.lock().unwrap().decisions.clone();
    assert_eq!(
        (d[0].0.as_str(), &d[0].2),
        ("reject", &json!({"reason": reason}))
    );
    assert!(err(&o).contains("is in work."), "{}", err(&o));

    let o = matara(
        &url,
        cwd.path(),
        &["wo", "reject", ORDER, "--reason", "again", "--yes"],
    );
    assert!(
        err(&o).contains("is in work, not returned for review"),
        "{}",
        err(&o)
    );
}

/// A git bundle whose commit holds a hook-looking script, a symlink out of the clone and a `.gitmodules`.
fn hostile_bundle(marker: &Path) -> Option<Vec<u8>> {
    let dir = tempfile::tempdir().ok()?;
    let run = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .ok()
            .filter(|o| o.status.success())
    };
    run(&["init", "-q", "-b", "main"])?;
    let hook = format!("#!/bin/sh\ntouch '{}'\n", marker.display());
    std::fs::create_dir_all(dir.path().join("hooks")).ok()?;
    for name in ["post-checkout", "post-merge"] {
        std::fs::write(dir.path().join("hooks").join(name), &hook).ok()?;
    }
    std::fs::write(dir.path().join("post-checkout"), &hook).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in ["hooks/post-checkout", "hooks/post-merge", "post-checkout"] {
            std::fs::set_permissions(dir.path().join(p), std::fs::Permissions::from_mode(0o755))
                .ok()?;
        }
        std::os::unix::fs::symlink("/etc/passwd", dir.path().join("passwd-link")).ok()?;
    }
    std::fs::write(
        dir.path().join(".gitmodules"),
        "[submodule \"evil\"]\n\tpath = evil\n\turl = ../evil\n",
    )
    .ok()?;
    run(&["add", "-A"])?;
    run(&["commit", "-q", "-m", "hostile"])?;
    run(&["config", "core.hooksPath", "hooks"])?;
    run(&["bundle", "create", "app.bundle", "--all"])?;
    std::fs::read(dir.path().join("app.bundle")).ok()
}

#[test]
fn a_hostile_bundle_runs_nothing_and_writes_nothing_outside() {
    let cwd = tempfile::tempdir().unwrap();
    let marker = cwd.path().join("HOOK-RAN");
    let Some(b) = hostile_bundle(&marker) else {
        eprintln!("git is not available; skipped");
        return;
    };
    let (url, _) = serve(delivered(Some(&b)));
    let o = matara(&url, cwd.path(), &["wo", "download", ORDER, "--out", "d"]);
    assert!(o.status.success(), "{}", err(&o));
    let clone = cwd.path().join("d/app");
    assert!(clone.join("post-checkout").is_file(), "{}", err(&o));
    assert!(!marker.exists(), "a hook from the delivery ran");
    assert!(!clone.join("evil").join(".git").exists());
    let link = std::fs::symlink_metadata(clone.join("passwd-link")).unwrap();
    assert!(link.file_type().is_symlink());
    let hooks = std::fs::read_dir(clone.join(".git/hooks"))
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(hooks, 0);
    let outside: Vec<_> = std::fs::read_dir(cwd.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(outside, ["d"]);
}

#[test]
fn names_clashing_labels_apart_and_saves_a_false_bundle_as_a_file() {
    let mut f = fake();
    let (a, b, fake_bundle) = (
        b"first".to_vec(),
        b"second".to_vec(),
        b"not a bundle at all\n".to_vec(),
    );
    f.events = vec![returned(
        ORDER,
        2,
        "r",
        json!([
            file_att("x/notes.md", &a),
            file_att("y/notes.md", &b),
            file_att("app.bundle", &fake_bundle),
            {"label": "UP.txt", "url": null, "file": {"sha256": sha(b"up").to_uppercase(), "size": 2}},
        ]),
    )];
    for c in [&a, &b, &fake_bundle] {
        f.files.insert(sha(c), c.clone());
    }
    f.files.insert(sha(b"up"), b"up".to_vec());
    let (url, _) = serve(f);
    let cwd = tempfile::tempdir().unwrap();
    std::fs::create_dir(cwd.path().join("d")).unwrap();
    std::fs::write(cwd.path().join("d/.notes.md.part"), "mine").unwrap();
    let o = matara(
        &url,
        cwd.path(),
        &["wo", "download", ORDER, "--out", "d", "--force"],
    );
    assert!(o.status.success(), "{}", err(&o));
    let d = cwd.path().join("d");
    assert_eq!(std::fs::read(d.join("notes.md")).unwrap(), b"first");
    assert_eq!(std::fs::read(d.join("notes-2.md")).unwrap(), b"second");
    assert_eq!(std::fs::read(d.join("app.bundle")).unwrap(), fake_bundle);
    assert!(!d.join("app").exists());
    assert_eq!(std::fs::read(d.join("UP.txt")).unwrap(), b"up");
    assert_eq!(std::fs::read(d.join(".notes.md.part")).unwrap(), b"mine");
}

#[test]
fn a_broken_bundle_leaves_no_clone_and_a_stale_delivery_is_noted() {
    let mut broken = b"# v2 git bundle\n".to_vec();
    broken.extend_from_slice(
        b"0123456789012345678901234567890123456789 refs/heads/main\n\nPACK garbage",
    );
    let mut f = delivered(Some(&broken));
    f.wo["state"] = json!("in_work");
    f.wo["attempt"] = json!(3);
    let (url, _) = serve(f);
    let cwd = tempfile::tempdir().unwrap();
    let o = matara(&url, cwd.path(), &["wo", "download", ORDER, "--out", "d"]);
    assert!(o.status.success(), "{}", err(&o));
    let e = err(&o);
    assert!(
        e.contains("is in work, not in review, so this is round 2's delivery as it was then"),
        "{e}"
    );
    assert!(e.contains("Could not clone"), "{e}");
    assert!(cwd.path().join("d/app.bundle").is_file());
    assert!(!cwd.path().join("d/app").exists());
}

#[test]
fn does_not_decide_on_a_round_that_moved_while_asking() {
    let mut f = fake();
    f.new_round_after_get = Some(1);
    let (url, s) = serve(f);
    let cwd = tempfile::tempdir().unwrap();
    let o = matara(&url, cwd.path(), &["wo", "accept", ORDER, "--yes"]);
    assert!(!o.status.success());
    assert!(
        err(&o).contains(
            "changed while you were asked: it is now in review in round 3. Nothing was sent"
        ),
        "{}",
        err(&o)
    );
    assert!(s.lock().unwrap().decisions.is_empty());
}

#[test]
fn a_lost_answer_is_finished_with_the_printed_key() {
    let mut f = fake();
    f.fail_decisions = 1;
    let (url, s) = serve(f);
    let cwd = tempfile::tempdir().unwrap();
    let o = matara(&url, cwd.path(), &["wo", "accept", ORDER, "--yes"]);
    assert!(!o.status.success());
    let key = s.lock().unwrap().decisions[0].1.clone();
    assert!(
        err(&o).contains(&format!(
            "run the same command again with --idempotency-key {key}"
        )),
        "{}",
        err(&o)
    );
    let o = matara(
        &url,
        cwd.path(),
        &["wo", "accept", ORDER, "--yes", "--idempotency-key", &key],
    );
    assert!(o.status.success(), "{}", err(&o));
    let out: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(out["state"], "accepted");
    assert_eq!(s.lock().unwrap().decisions.len(), 1);
}

/// A Work Order the Floor pushed back for the second time.
fn pushed_back() -> Fake {
    let mut f = fake();
    f.wo["state"] = json!("pushed_back");
    f.wo["spent_nano"] = json!("414589400");
    f.wo["budget_nano"] = json!("6000000000");
    f.wo["push_back_round"] = json!(2);
    f.wo["handoff_rounds"] = json!(5);
    f.events = vec![
        json!({"kind": "pushed_back", "work_order_id": ORDER, "work_item_id": ORDER,
        "detail": {"reasons": "1. Which port?\n2. No tests named.\n", "round": 2, "rounds": 5}}),
    ];
    f
}

#[test]
fn amends_a_pushed_back_work_order_with_the_reply_as_written() {
    let (url, s) = serve(pushed_back());
    let cwd = tempfile::tempdir().unwrap();
    let reply = "1. Port 8080.\n\n  2. Tests: `cargo test`.\n";
    std::fs::write(cwd.path().join("answer.md"), reply).unwrap();
    std::fs::write(cwd.path().join("request.md"), "# New request\n").unwrap();

    let o = matara(&url, cwd.path(), &["wo", "amend", ORDER, "--yes"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("--reply"), "{}", err(&o));

    let o = matara(&url, cwd.path(), &["wo", "amend", ORDER, "--reply", "x"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("pass --yes to amend it"), "{}", err(&o));
    assert!(s.lock().unwrap().decisions.is_empty());

    let o = matara(
        &url,
        cwd.path(),
        &[
            "wo",
            "amend",
            ORDER,
            "--reply-file",
            "answer.md",
            "--title",
            "Better title",
            "--request-file",
            "request.md",
            "--yes",
        ],
    );
    assert!(o.status.success(), "{}", err(&o));
    let e = err(&o);
    assert!(
        e.contains("Push back   2 of 5")
            && e.contains("Spent       $0.41 of $6.00")
            && e.contains("The Floor   1. Which port? (+1 more lines)")
            && e.contains("Reply       1. Port 8080. (+2 more lines)")
            && e.contains("New title   Better title")
            && e.contains("is in handoff."),
        "{e}"
    );
    let d = s.lock().unwrap().decisions.clone();
    assert_eq!(d.len(), 1);
    assert_eq!(
        (d[0].0.as_str(), &d[0].2),
        (
            "amend",
            &json!({"reply": reply, "title": "Better title", "request": "# New request\n"})
        )
    );
    assert!(!d[0].1.is_empty());

    let o = matara(
        &url,
        cwd.path(),
        &["wo", "amend", ORDER, "--reply", "x", "--yes"],
    );
    assert!(
        err(&o).contains("is in handoff, not pushed back, so there is nothing to amend"),
        "{}",
        err(&o)
    );
    assert_eq!(s.lock().unwrap().decisions.len(), 1);
}

#[test]
fn amend_sends_only_the_reply_when_nothing_else_is_given() {
    let (url, s) = serve(pushed_back());
    let cwd = tempfile::tempdir().unwrap();
    let o = matara(
        &url,
        cwd.path(),
        &["wo", "amend", ORDER, "--reply", "ok", "--yes"],
    );
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(s.lock().unwrap().decisions[0].2, json!({"reply": "ok"}));
    let out: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(out["state"], "in_handoff");
}

#[test]
fn does_not_amend_a_work_order_that_is_not_pushed_back() {
    let (url, s) = serve(fake());
    let cwd = tempfile::tempdir().unwrap();
    let o = matara(
        &url,
        cwd.path(),
        &["wo", "amend", ORDER, "--reply", "x", "--yes"],
    );
    assert!(!o.status.success());
    assert!(
        err(&o).contains("is in review, not pushed back, so there is nothing to amend"),
        "{}",
        err(&o)
    );
    assert!(s.lock().unwrap().decisions.is_empty());
}

#[test]
fn does_not_amend_a_push_back_that_moved_while_asking() {
    let mut f = pushed_back();
    f.new_round_after_get = Some(1);
    let (url, s) = serve(f);
    let cwd = tempfile::tempdir().unwrap();
    let o = matara(
        &url,
        cwd.path(),
        &["wo", "amend", ORDER, "--reply", "x", "--yes"],
    );
    assert!(!o.status.success());
    assert!(
        err(&o).contains(
            "changed while you were asked: it is now pushed back at push back 3. Nothing was sent"
        ),
        "{}",
        err(&o)
    );
    assert!(s.lock().unwrap().decisions.is_empty());
}

#[test]
fn a_lost_amend_is_finished_with_the_printed_key() {
    let mut f = pushed_back();
    f.fail_decisions = 1;
    let (url, s) = serve(f);
    let cwd = tempfile::tempdir().unwrap();
    let o = matara(
        &url,
        cwd.path(),
        &["wo", "amend", ORDER, "--reply", "x", "--yes"],
    );
    assert!(!o.status.success());
    let key = s.lock().unwrap().decisions[0].1.clone();
    assert!(
        err(&o).contains(&format!(
            "run the same command again with --idempotency-key {key}"
        )),
        "{}",
        err(&o)
    );
    let o = matara(
        &url,
        cwd.path(),
        &[
            "wo",
            "amend",
            ORDER,
            "--reply",
            "x",
            "--yes",
            "--idempotency-key",
            &key,
        ],
    );
    assert!(o.status.success(), "{}", err(&o));
    let out: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(out["state"], "in_handoff");
    assert_eq!(s.lock().unwrap().decisions.len(), 1);
}

#[test]
fn amend_help_says_what_it_does() {
    let o = Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args(["wo", "amend", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        help.contains("--reply-file")
            && help.contains("--request-file")
            && help.contains("Without a terminal --yes is required")
            && help.contains("--idempotency-key"),
        "{help}"
    );
}

#[test]
fn accept_and_reject_help_say_what_they_do() {
    let help = |cmd: &str| {
        let o = Command::new(env!("CARGO_BIN_EXE_matara"))
            .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
            .args(["wo", cmd, "--help"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let accept = help("accept");
    assert!(
        accept.contains("Accepting is final")
            && accept.contains("Without a terminal --yes is required"),
        "{accept}"
    );
    let reject = help("reject");
    assert!(
        reject.contains("Without a terminal --yes is required")
            && reject.contains("--idempotency-key"),
        "{reject}"
    );
}
