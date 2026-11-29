//! `matara wo resume`: the live view, against a fake Matara with a History stream.

use std::{
    collections::HashMap,
    convert::Infallible,
    io::Write,
    process::{Child, Command, Output, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, Sse},
    },
    routing::get,
};
use serde_json::{Value, json};
use tokio::sync::broadcast;

const ORDER: &str = "01900000-0000-7000-8000-0000000000c1";
const CHILD: &str = "01900000-0000-7000-8000-0000000000c2";
const FLOOR: &str = "01900000-0000-7000-8000-0000000000f1";

struct Fake {
    wo: Value,
    questions: Vec<Value>,
    events: Vec<Value>,
    /// The open Question ids of each questions answer served.
    served: Vec<Vec<String>>,
    /// `(Idempotency-Key, question id, answer)` of each answer taken.
    answers: Vec<(String, String, String)>,
    /// The cursor of each stream opened.
    streams: Vec<i64>,
    /// End the first stream after sending this many events, with a `closing` frame when `close_with` is set.
    drop_first_stream_after: Option<usize>,
    close_with: Option<&'static str>,
    /// End every stream after its `retry:` and a heartbeat, without an event or a `closing`: a sick server.
    quiet_streams: bool,
}

#[derive(Clone)]
struct Shared {
    fake: Arc<Mutex<Fake>>,
    wake: broadcast::Sender<()>,
}

impl Shared {
    fn with<T>(&self, f: impl FnOnce(&mut Fake) -> T) -> T {
        f(&mut self.fake.lock().unwrap())
    }

    /// Appends a History event and wakes the streams.
    fn event(&self, kind: &str, item: &str) {
        self.with(|f| {
            let seq = f.events.len() as i64 + 1;
            f.events.push(json!({"seq": seq, "kind": kind, "work_order_id": ORDER, "work_item_id": item, "detail": {}}));
        });
        let _ = self.wake.send(());
    }

    fn ask(&self, id: &str, text: &str) {
        self.with(|f| {
            f.questions.push(json!({
                "id": id, "kind": "question", "work_item_id": ORDER, "work_order_id": ORDER,
                "asked_by": {"kind": "station", "id": "st-1", "name": "Planner"},
                "asked_to": {"kind": "user", "id": "u-1", "name": "Neer"},
                "text": text, "wait": true, "state": "open", "answer": null,
            }))
        });
        self.event("question_asked", ORDER);
    }

    fn answer_elsewhere(&self, id: &str, wake: bool) {
        self.with(|f| {
            let q = f.questions.iter_mut().find(|q| q["id"] == id).unwrap();
            q["state"] = json!("answered");
            q["answer"] = json!("Bea's answer");
            q["answered_by"] = json!({"kind": "user", "id": "u-2", "name": "Bea"});
        });
        if wake {
            self.event("question_answered", ORDER);
        }
    }

    fn set_state(&self, state: &str) {
        self.with(|f| f.wo["state"] = json!(state));
        self.event(state, ORDER);
    }

    fn served_last(&self) -> Option<Vec<String>> {
        self.with(|f| f.served.last().cloned())
    }
}

fn fake() -> Fake {
    Fake {
        wo: json!({
            "id": ORDER, "kind": "work_order", "title": "ExampleMem Lite", "state": "in_work",
            "budget_nano": "5000000000", "spent_nano": "1250000000", "floor_id": FLOOR, "result": null,
        }),
        questions: vec![],
        events: (1..=3)
            .map(|seq| json!({"seq": seq, "kind": "spend_reported", "work_order_id": ORDER, "work_item_id": CHILD, "detail": {}}))
            .collect(),
        served: vec![],
        answers: vec![],
        streams: vec![],
        drop_first_stream_after: None,
        close_with: None,
        quiet_streams: false,
    }
}

fn missing() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"status": 404, "code": "not_found", "detail": "No such resource."})),
    )
        .into_response()
}

async fn work_order(State(s): State<Shared>, Path(id): Path<String>) -> Response {
    if id != ORDER {
        return missing();
    }
    Json(s.with(|f| f.wo.clone())).into_response()
}

async fn questions(
    State(s): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    assert_eq!(q.get("state").map(String::as_str), Some("open"));
    let open: Vec<Value> = s.with(|f| {
        let open: Vec<Value> = f
            .questions
            .iter()
            .filter(|q| q["state"] == "open")
            .cloned()
            .collect();
        f.served.push(
            open.iter()
                .map(|q| q["id"].as_str().unwrap().to_owned())
                .collect(),
        );
        open
    });
    Json(json!({"data": open, "next_cursor": null}))
}

async fn question(State(s): State<Shared>, Path(id): Path<String>) -> Response {
    match s.with(|f| f.questions.iter().find(|q| q["id"] == id).cloned()) {
        Some(q) => Json(q).into_response(),
        None => missing(),
    }
}

async fn answer(
    State(s): State<Shared>,
    Path(id): Path<String>,
    h: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let key = h
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let taken = s.with(|f| {
        let q = f.questions.iter_mut().find(|q| q["id"] == id)?;
        if q["state"] != "open" {
            return None;
        }
        q["state"] = json!("answered");
        q["answer"] = body["answer"].clone();
        f.answers.push((
            key,
            id.clone(),
            body["answer"].as_str().unwrap_or("").to_owned(),
        ));
        Some(q.clone())
    });
    match taken {
        Some(q) => {
            s.event("question_answered", ORDER);
            Json(q).into_response()
        }
        None => (
            StatusCode::CONFLICT,
            Json(json!({"status": 409, "code": "invalid_state", "detail": "The Question is not open."})),
        )
            .into_response(),
    }
}

async fn history(
    State(s): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if id != ORDER {
        return missing();
    }
    let events = s.with(|f| f.events.clone());
    let data: Vec<Value> = if q.contains_key("before_seq") {
        events.last().cloned().into_iter().collect()
    } else if let Some(kind) = q.get("kind") {
        events
            .into_iter()
            .filter(|e| e["kind"] == kind.as_str())
            .collect()
    } else {
        events
    };
    Json(json!({"data": data, "next_cursor": null})).into_response()
}

async fn stream(State(s): State<Shared>, Path(id): Path<String>, h: HeaderMap) -> Response {
    if id != ORDER {
        return missing();
    }
    let cursor: i64 = h
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let (limit, close_with, quiet) = s.with(|f| {
        f.streams.push(cursor);
        let first = f.streams.len() == 1;
        (
            if first {
                f.drop_first_stream_after
            } else {
                None
            },
            if first { f.close_with } else { None },
            f.quiet_streams,
        )
    });
    let rx = s.wake.subscribe();
    // Like Matara: `retry:` first, a heartbeat, then the events; a limited stream may end with `closing`.
    let events = futures::stream::unfold(
        (s, cursor, rx, 0usize, 0u8),
        move |(s, cursor, mut rx, sent, phase)| async move {
            match phase {
                0 => {
                    let ev = Event::default().retry(Duration::from_millis(100));
                    return Some((Ok::<_, Infallible>(ev), (s, cursor, rx, sent, 1)));
                }
                1 => {
                    let ev = Event::default().comment("heartbeat");
                    return Some((Ok(ev), (s, cursor, rx, sent, 2)));
                }
                3 => return None,
                _ if quiet => return None,
                _ => {}
            }
            if limit.is_some_and(|l| sent >= l) {
                let reason = close_with?;
                let ev = Event::default()
                    .event("closing")
                    .data(json!({"reason": reason}).to_string());
                return Some((Ok(ev), (s, cursor, rx, sent, 3)));
            }
            loop {
                let next = s.with(|f| {
                    f.events
                        .iter()
                        .find(|e| e["seq"].as_i64().unwrap() > cursor)
                        .cloned()
                });
                if let Some(e) = next {
                    let seq = e["seq"].as_i64().unwrap();
                    let ev = Event::default()
                        .event("history_event")
                        .id(seq.to_string())
                        .data(e.to_string());
                    return Some((Ok(ev), (s, seq, rx, sent + 1, 2)));
                }
                if rx.recv().await.is_err() {
                    return None;
                }
            }
        },
    );
    Sse::new(events).into_response()
}

fn serve(f: Fake) -> (String, Shared) {
    let (wake, _) = broadcast::channel(64);
    let shared = Shared {
        fake: Arc::new(Mutex::new(f)),
        wake,
    };
    let app = Router::new()
        .route("/rest/v1/work_orders/{id}", get(work_order))
        .route("/rest/v1/work_orders/{id}/history", get(history))
        .route("/rest/v1/work_orders/{id}/history/stream", get(stream))
        .route("/rest/v1/work_items/{id}/questions", get(questions))
        .route("/rest/v1/questions/{id}", get(question).patch(answer))
        .with_state(shared.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    (format!("http://{}", rx.recv().unwrap()), shared)
}

fn resume(url: &str, id: &str) -> Child {
    Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args(["wo", "resume", id])
        .env("MATARA_URL", url)
        .env("MATARA_TOKEN", "mtr_test")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn until(what: &str, cond: impl Fn() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn finish(child: Child) -> (bool, String) {
    let o: Output = child.wait_with_output().unwrap();
    (
        o.status.success(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

/// The byte offset of each needle in `hay`, in order, or a panic naming the one missing.
fn in_order(hay: &str, needles: &[&str]) {
    let mut from = 0;
    for n in needles {
        match hay[from..].find(n) {
            Some(i) => from += i + n.len(),
            None => panic!("`{n}` missing after byte {from} in:\n{hay}"),
        }
    }
}

#[test]
fn a_question_appears_vanishes_when_answered_elsewhere_and_accepted_ends_it() {
    let (url, s) = serve(fake());
    let child = resume(&url, ORDER);
    until("the stream", || s.with(|f| f.streams.len()) == 1);
    assert_eq!(s.with(|f| f.streams[0]), 3);

    s.ask("q1", "Which port should it listen on?");
    until("q1 shown", || s.served_last() == Some(vec!["q1".into()]));
    s.answer_elsewhere("q1", true);
    until("q1 gone", || s.served_last() == Some(vec![]));
    s.set_state("accepted");

    let (ok, err) = finish(child);
    assert!(ok, "{err}");
    in_order(
        &err,
        &[
            "== Work Order: ExampleMem Lite ==",
            "Spent     $1.25 of $5",
            "No open Questions.",
            "[1] Planner asks, and waits for the answer:\n    Which port should it listen on?",
            "No open Questions.",
            "The Work Order was accepted.",
        ],
    );
}

#[test]
fn answers_from_the_view_and_never_over_someone_else() {
    let (url, s) = serve(fake());
    s.ask("q1", "Which port?");
    s.ask("q2", "Which database?");
    let mut child = resume(&url, ORDER);
    until("the stream", || s.with(|f| f.streams.len()) == 1);
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"1\nPort 8080.\nAny other is fine.\n.\n")
        .unwrap();
    until("the answer", || s.with(|f| f.answers.len()) == 1);
    until("q1 gone", || s.served_last() == Some(vec!["q2".into()]));

    // Bea answers q2 without the view hearing of it; the view's answer is refused, not written over hers.
    s.answer_elsewhere("q2", false);
    stdin.write_all(b"1\nPostgres.\n.\n").unwrap();
    until("q2 refreshed", || s.served_last() == Some(vec![]));
    s.set_state("accepted");

    let (ok, err) = finish(child);
    assert!(ok, "{err}");
    let answers = s.with(|f| f.answers.clone());
    assert_eq!(answers.len(), 1);
    assert_eq!(
        (answers[0].1.as_str(), answers[0].2.as_str()),
        ("q1", "Port 8080.\nAny other is fine.")
    );
    assert!(!answers[0].0.is_empty());
    in_order(
        &err,
        &[
            "Answering Question 1:\n    Which port?",
            "Answer to Question 1 sent.",
            "[1] Planner asks, and waits for the answer:\n    Which database?",
            "Question 1 was answered first by Bea: Bea's answer\nNot sent; your answer to Question 1 was:\n    Postgres.",
            "The Work Order was accepted.",
        ],
    );
}

#[test]
fn reconnects_after_a_dropped_stream_from_the_last_seq() {
    let mut f = fake();
    f.drop_first_stream_after = Some(1);
    f.close_with = Some("server_shutdown");
    let (url, s) = serve(f);
    let child = resume(&url, ORDER);
    until("the stream", || s.with(|f| f.streams.len()) == 1);
    s.event("spend_reported", CHILD);
    until("the second stream", || s.with(|f| f.streams.len()) == 2);
    s.set_state("cancelled");

    let (ok, err) = finish(child);
    assert!(ok, "{err}");
    assert_eq!(s.with(|f| f.streams.clone()), [3, 4]);
    // A stream that ends now and then is reopened without a word.
    assert!(
        !err.contains("connection") && !err.contains("again"),
        "{err}"
    );
    assert!(err.contains("The Work Order was cancelled."), "{err}");
}

#[test]
fn resumes_a_work_order_made_elsewhere_and_shows_its_delivery() {
    let (url, s) = serve(fake());
    s.with(|f| {
        f.wo["state"] = json!("accepted");
    });
    let (ok, err) = finish(resume(&url, ORDER));
    assert!(ok, "{err}");
    assert!(
        err.contains("State     accepted") && err.ends_with("The Work Order was accepted.\n"),
        "{err}"
    );

    let (url, s) = serve(fake());
    s.with(|f| {
        f.wo["state"] = json!("in_review");
        f.wo["result"] = json!("Done, see the bundle.");
        for (item, label) in [(CHILD, "child.bundle"), (ORDER, "app.bundle")] {
            let seq = f.events.len() as i64 + 1;
            f.events.push(json!({"seq": seq, "kind": "returned", "work_order_id": ORDER, "work_item_id": item,
                "detail": {"result": "r", "attachments": [{"label": label, "url": null, "file": {"sha256": "ab12", "size": 9}}]}}));
        }
    });
    let child = resume(&url, ORDER);
    until("the stream", || s.with(|f| f.streams.len()) == 1);
    s.set_state("accepted");
    let (ok, err) = finish(child);
    assert!(ok, "{err}");
    assert!(
        err.contains(&format!(
            "Returned for review.\n  Done, see the bundle.\nDelivery:\n  app.bundle  {url}/rest/v1/floors/{FLOOR}/files/ab12/content\n"
        )),
        "{err}"
    );
    assert!(!err.contains("child.bundle"), "{err}");
    assert!(
        err.contains(&format!(
            "To judge it:\n  matara wo download {ORDER}\n  matara wo accept {ORDER}\n  matara wo reject {ORDER} --reason-file <file>\n"
        )),
        "{err}"
    );

    let (ok, err) = finish(resume(&url, "01900000-0000-7000-8000-0000000000ff"));
    assert!(!ok);
    assert!(
        err.contains("no Work Order 01900000-0000-7000-8000-0000000000ff that this token may see"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn ctrl_c_detaches_and_says_how_to_resume() {
    let (url, s) = serve(fake());
    let child = resume(&url, ORDER);
    until("the stream", || s.with(|f| f.streams.len()) == 1);
    let killed = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let (ok, err) = finish(child);
    assert!(ok, "{err}");
    assert!(
        err.contains(&format!(
            "Detached; the Work Order goes on. To attach again: matara wo resume {ORDER}"
        )),
        "{err}"
    );
    assert_eq!(s.with(|f| f.wo["state"].clone()), "in_work");
}

fn interrupt(child: &Child) {
    let killed = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
}

#[cfg(unix)]
#[test]
fn a_sick_server_is_not_hammered() {
    let mut f = fake();
    f.quiet_streams = true;
    let (url, s) = serve(f);
    let child = resume(&url, ORDER);
    until("the stream", || s.with(|f| f.streams.len()) == 1);
    // Streams that bring only retry: and a heartbeat are reopened after 0.5 s, 1 s, 2 s, …, not every 0.5 s.
    std::thread::sleep(Duration::from_millis(2600));
    let opened = s.with(|f| f.streams.len());
    interrupt(&child);
    let (ok, err) = finish(child);
    assert!(ok, "{err}");
    assert!((2..=3).contains(&opened), "{opened} streams in 2.6 s");
    assert_eq!(err.matches("Cannot keep a connection").count(), 1, "{err}");
}

#[cfg(unix)]
#[test]
fn a_burst_of_events_is_read_once_a_second() {
    let (url, s) = serve(fake());
    let child = resume(&url, ORDER);
    until("the stream", || s.with(|f| f.streams.len()) == 1);
    std::thread::sleep(Duration::from_millis(1100));
    let before = s.with(|f| f.served.len());
    for _ in 0..30 {
        s.event("spend_reported", CHILD);
    }
    std::thread::sleep(Duration::from_millis(1500));
    let fetched = s.with(|f| f.served.len()) - before;
    interrupt(&child);
    let (ok, err) = finish(child);
    assert!(ok, "{err}");
    assert!(
        (1..=2).contains(&fetched),
        "{fetched} reads for 30 events in 1.5 s"
    );
}

#[test]
fn keeps_a_draft_whose_question_was_answered_elsewhere() {
    let (url, s) = serve(fake());
    s.ask("q1", "Which port?");
    let mut child = resume(&url, ORDER);
    until("the stream", || s.with(|f| f.streams.len()) == 1);
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"1\nfirst line\n").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    s.answer_elsewhere("q1", true);
    until("q1 gone", || s.served_last() == Some(vec![]));
    std::thread::sleep(Duration::from_millis(200));
    // Inside the draft, "2" is text, not a command.
    stdin.write_all(b"2\nmore\n.\n").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    s.set_state("accepted");

    let (ok, err) = finish(child);
    assert!(ok, "{err}");
    assert!(s.with(|f| f.answers.is_empty()));
    in_order(
        &err,
        &[
            "Question 1 is no longer open",
            "What you type now is not sent",
            "Not sent; your answer to Question 1 was:\n    first line\n    2\n    more\n",
            "No open Questions.",
            "The Work Order was accepted.",
        ],
    );
    assert!(!err.contains("There is no open Question"), "{err}");
}

#[test]
fn prints_no_terminal_escapes_from_matara() {
    let (url, s) = serve(fake());
    s.with(|f| f.wo["title"] = json!("Evil\u{1b}]0;pwned\u{7}\u{1b}[2J title"));
    s.ask("q1", "Clear\u{1b}[2J\rthe screen?\u{9b}");
    let child = resume(&url, ORDER);
    until("the stream", || s.with(|f| f.streams.len()) == 1);
    s.set_state("accepted");
    let (ok, err) = finish(child);
    assert!(ok, "{err}");
    assert!(!err.chars().any(|c| c.is_control() && c != '\n'), "{err:?}");
    assert!(
        err.contains("Evil\u{fffd}]0;pwned\u{fffd}\u{fffd}[2J title"),
        "{err}"
    );
}

#[test]
fn shows_why_it_was_pushed_back_and_how_to_answer() {
    let (url, s) = serve(fake());
    s.with(|f| {
        f.wo["state"] = json!("pushed_back");
        f.wo["spent_nano"] = json!("414589400");
        f.wo["budget_nano"] = json!("6000000000");
        f.wo["push_back_round"] = json!(2);
        f.wo["handoff_rounds"] = json!(5);
        let ev = |item: &str, round: i64, reasons: &str| {
            json!({"seq": 9, "kind": "pushed_back", "work_order_id": ORDER, "work_item_id": item,
                   "detail": {"reasons": reasons, "round": round, "rounds": 5}})
        };
        f.events.push(ev(ORDER, 1, "old reasons"));
        f.events.push(ev(
            ORDER,
            2,
            "1. Which port?\n2. No\u{1b}[2J tests named.\n",
        ));
        f.events.push(ev(CHILD, 3, "a child's reasons"));
    });
    let child = resume(&url, ORDER);
    until("the stream", || s.with(|f| f.streams.len()) == 1);
    s.set_state("accepted");
    let (ok, err) = finish(child);
    assert!(ok, "{err}");
    in_order(
        &err,
        &[
            "Spent     $0.41 of $6.00",
            "pushed it back (push back 2 of 5)",
            "Its reasons:\n  1. Which port?\n  2. No\u{fffd}[2J tests named.\n",
            &format!("matara wo amend {ORDER} --reply \"<your answer>\""),
        ],
    );
    assert!(
        !err.contains("old reasons") && !err.contains("a child's reasons"),
        "{err}"
    );
}
