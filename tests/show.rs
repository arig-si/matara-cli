//! `matara wo show` and `matara wo list` against a fake Matara.

use std::{
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{Value, json};

const ORDER: &str = "01900000-0000-7000-8000-0000000000c1";
const CHILD: &str = "01900000-0000-7000-8000-0000000000c2";
const FLOOR: &str = "01900000-0000-7000-8000-0000000000f1";
const REVISION: &str = "01900000-0000-7000-8000-0000000000e1";
const ST_MANAGER: &str = "01900000-0000-7000-8000-000000000a01";
const ST_BUILD: &str = "01900000-0000-7000-8000-000000000a02";

struct Fake {
    wo: Value,
    child: Value,
    questions: Vec<Value>,
    events: Vec<Value>,
    /// The paths asked, with their queries.
    asked: Vec<String>,
    /// Work Orders for the list, and how many fit a page.
    orders: Vec<Value>,
}

type Shared = Arc<Mutex<Fake>>;

fn ago(minutes: i64) -> String {
    (Utc::now() - Duration::minutes(minutes)).to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn wanted(value: &str) -> Value {
    json!({"value": value, "question_id": null, "reason": null, "detail": null, "since": ago(30)})
}

fn actual(value: &str) -> Value {
    json!({"value": value, "waiting_for": null, "reason": null, "since": ago(30), "crashes": 0, "run": 1})
}

fn session(status: &str, minutes: i64) -> Value {
    json!({"status": status, "waiting_for": null, "until": null, "reason": null, "retry": null,
           "retries": null, "turn": 3, "run": 1, "since": ago(minutes)})
}

fn fake() -> Fake {
    Fake {
        wo: json!({
            "id": ORDER, "kind": "work_order", "title": "Build the thing", "state": "in_work", "depth": 0,
            "commitment": "I deliver a repository with the thing, tested.", "result": null,
            "budget_nano": "10000000000", "spent_nano": "2500000000", "own_spend_nano": "500000000",
            "attempt": 1, "push_back_round": 0, "handoff_rounds": 5, "floor_id": FLOOR,
            "floor_revision_id": REVISION, "supplying_station_id": ST_MANAGER, "created_at": ago(40),
            "state_changed_at": ago(35), "wanted": wanted("running"), "actual": actual("running"),
            "session": session("idle", 2),
        }),
        child: json!({
            "id": CHILD, "kind": "work_item", "title": "Implement the thing", "state": "in_work", "depth": 1,
            "budget_nano": "5000000000", "spent_nano": "2000000000", "own_spend_nano": "2000000000",
            "attempt": 3, "push_back_round": 0, "floor_id": FLOOR, "parent_id": ORDER,
            "supplying_station_id": ST_BUILD, "created_at": ago(30), "state_changed_at": ago(12),
            "wanted": wanted("running"), "actual": actual("running"), "session": session("working", 1),
        }),
        questions: vec![],
        events: vec![
            json!({"seq": 1, "at": ago(40), "kind": "submitted", "actor_name": "owner", "work_item_id": ORDER, "detail": {}}),
            json!({"seq": 5, "at": ago(30), "kind": "created", "actor_name": "floor-manager", "work_item_id": CHILD,
                   "target_station_id": ST_BUILD, "detail": {}}),
            json!({"seq": 9, "at": ago(13), "kind": "rejected", "actor_name": "floor-manager", "work_item_id": CHILD,
                   "detail": {"reason": "The tests fail on a fresh checkout."}}),
        ],
        asked: vec![],
        orders: vec![],
    }
}

fn page(data: Vec<Value>, next: Option<&str>) -> Response {
    Json(json!({"data": data, "next_cursor": next})).into_response()
}

/// A page of at most `cap` items, cursor = the index to go on from.
fn paged(all: Vec<Value>, uri: &Uri, cap: usize) -> Response {
    let limit: usize = query(uri, "limit")
        .and_then(|l| l.parse().ok())
        .unwrap_or(200)
        .min(cap);
    let after: usize = query(uri, "after")
        .and_then(|a| a.parse().ok())
        .unwrap_or(0);
    let end = (after + limit).min(all.len());
    let next = (end < all.len()).then(|| end.to_string());
    page(all[after..end].to_vec(), next.as_deref())
}

fn query(uri: &Uri, key: &str) -> Option<String> {
    uri.query()?
        .split('&')
        .find_map(|p| p.strip_prefix(&format!("{key}=")).map(str::to_owned))
}

async fn any(State(s): State<Shared>, uri: Uri) -> Response {
    let mut f = s.lock().unwrap();
    f.asked.push(uri.to_string());
    let path = uri.path().strip_prefix("/rest/v1").unwrap_or("").to_owned();
    let order_path = format!("/work_orders/{ORDER}");
    match path.as_str() {
        p if p == order_path => Json(f.wo.clone()).into_response(),
        "/work_items" => paged(vec![f.wo.clone(), f.child.clone()], &uri, 1),
        "/stations" => page(
            vec![
                json!({"id": ST_MANAGER, "name": "floor-manager"}),
                json!({"id": ST_BUILD, "name": "build"}),
            ],
            None,
        ),
        p if p == format!("/floors/{FLOOR}") => {
            Json(json!({"id": FLOOR, "name": "Product Development"})).into_response()
        }
        "/floors" => page(
            vec![json!({"id": FLOOR, "name": "Product Development"})],
            None,
        ),
        p if p == format!("/floor_revisions/{REVISION}") => {
            Json(json!({"id": REVISION, "number": 3})).into_response()
        }
        p if p == format!("{order_path}/history") => {
            // Newest first, as Matara answers with only `before_seq`; filtered by kind.
            let kinds: Vec<&str> = uri
                .query()
                .unwrap_or("")
                .split('&')
                .filter_map(|p| p.strip_prefix("kind="))
                .collect();
            let mut all: Vec<Value> = f
                .events
                .iter()
                .rev()
                .filter(|e| kinds.is_empty() || kinds.contains(&e["kind"].as_str().unwrap()))
                .cloned()
                .collect();
            let limit: usize = query(&uri, "limit")
                .and_then(|l| l.parse().ok())
                .unwrap_or(50);
            all.truncate(limit);
            page(all, None)
        }
        p if p == format!("/work_items/{ORDER}/questions") => page(f.questions.clone(), None),
        "/work_orders" => {
            let all = f.orders.clone();
            let all: Vec<Value> = match query(&uri, "floor_id") {
                Some(id) => all.into_iter().filter(|w| w["floor_id"] == id).collect(),
                None => all,
            };
            paged(all, &uri, 200)
        }
        _ => (
            StatusCode::NOT_FOUND,
            Json(json!({"status": 404, "code": "not_found", "detail": "No such resource."})),
        )
            .into_response(),
    }
}

fn serve(f: Fake) -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(f));
    let app = Router::new()
        .route("/rest/v1/{*rest}", get(any))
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

fn matara(url: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args(args)
        .env("MATARA_URL", url)
        .env("MATARA_TOKEN", "mtr_test")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn section<'a>(text: &'a str, name: &str) -> &'a str {
    let from = text
        .find(&format!("\n{name}\n"))
        .unwrap_or_else(|| panic!("no {name}:\n{text}"));
    let rest = &text[from + 1..];
    rest.find("\n\n").map_or(rest, |e| &rest[..e])
}

#[test]
fn shows_a_running_work_order_in_plain_words() {
    let (url, _) = serve(fake());
    let o = matara(&url, &["wo", "show", ORDER]);
    assert!(o.status.success(), "{}", err(&o));
    let t = out(&o);
    assert!(t.starts_with("Build the thing\n"), "{t}");
    assert!(
        t.contains("State   Being worked on, submitted 40 min ago"),
        "{t}"
    );
    assert!(t.contains("Spent   $2.50 of $10.00 (25%)"), "{t}");
    assert!(t.contains("Floor   Product Development, Revision 3"), "{t}");
    assert!(
        t.contains("The Floor committed to: I deliver a repository"),
        "{t}"
    );
    let work = section(&t, "Work (0 of 2 items done)");
    assert!(
        work.contains("floor-manager  Build the thing  working for 35 min · $0.50"),
        "{work}"
    );
    assert!(work.contains("agent is between turns for 2 min"), "{work}");
    assert!(
        work.contains("build") && work.contains("working for 12 min · $2.00 · sent back twice"),
        "{work}"
    );
    assert!(
        work.contains("agent is working, turn 3, for 1 min so far"),
        "{work}"
    );
    assert!(section(&t, "Needs you").contains("Nothing"), "{t}");
    assert!(section(&t, "Trouble").contains("None"), "{t}");
    let recent = section(&t, "Recent");
    let (rej, sub) = (
        recent
            .find("sent “Implement the thing” back: The tests fail")
            .unwrap(),
        recent.find("owner submitted the Work Order.").unwrap(),
    );
    assert!(rej < sub, "newest first:\n{recent}");
    assert!(
        recent.contains("floor-manager handed “Implement the thing” to build."),
        "{recent}"
    );
}

#[test]
fn says_what_is_wrong() {
    // Held, and waiting for an image that is missing.
    let mut f = fake();
    f.child["wanted"] = json!({"value": "idle", "question_id": null, "reason": "held_crashes",
        "detail": "crashed 3 times in a row: the image matara/floor:local is missing", "since": ago(5)});
    f.child["actual"] = json!({"value": "waiting", "waiting_for": "image", "reason": "matara/floor:local not found",
        "since": ago(9), "crashes": 3, "run": 1});
    let (url, _) = serve(f);
    let t = out(&matara(&url, &["wo", "show", ORDER]));
    let trouble = section(&t, "Trouble");
    assert!(
        trouble.contains(
            "! build, “Implement the thing”: held, nobody runs it: its runner kept crashing"
        ),
        "{trouble}"
    );
    assert!(
        trouble.contains("image matara/floor:local is missing"),
        "{trouble}"
    );
    // What clears a hold, and only commands the CLI has.
    assert!(
        trouble.contains("retry, amend, reject or cancel"),
        "{trouble}"
    );
    assert!(
        !trouble.contains("matara wo retry") && !trouble.contains("matara wo cancel"),
        "{trouble}"
    );
    assert!(t.contains("  ! build "), "the item is marked:\n{t}");

    // A runner that crashed, and an agent that gave up.
    let mut f = fake();
    f.child["actual"] = json!({"value": "crashed", "waiting_for": null, "reason": "out of memory",
        "since": ago(1), "crashes": 2, "run": 1});
    f.wo["session"] = json!({"status": "gave_up", "reason": "the model refused", "run": 1, "since": ago(3),
        "waiting_for": null, "until": null, "retry": null, "retries": null, "turn": null});
    let (url, _) = serve(f);
    let t = out(&matara(&url, &["wo", "show", ORDER]));
    let trouble = section(&t, "Trouble");
    assert!(
        trouble.contains("its runner crashed (2 in a row): out of memory"),
        "{trouble}"
    );
    // What the agent reported is a fact on its line, not a verdict.
    assert!(t.contains("agent gave up: the model refused"), "{t}");
}

#[test]
fn a_long_quiet_healthy_turn_is_not_trouble() {
    // A report is stored only when it changes, so an agent in one long turn, or a root waiting on its parts,
    // looks quiet for as long as it likes.
    let mut f = fake();
    f.child["session"] = session("working", 95);
    f.wo["session"] = session("idle", 240);
    let (url, _) = serve(f);
    let t = out(&matara(&url, &["wo", "show", ORDER]));
    assert!(section(&t, "Trouble").contains("None"), "{t}");
    assert!(
        t.contains("agent is working, turn 3, for 1 h 35 min so far"),
        "{t}"
    );
    assert!(t.contains("agent is between turns for 4 h 00 min"), "{t}");
}

#[test]
fn a_report_of_an_earlier_run_is_not_shown() {
    let mut f = fake();
    f.child["session"]["run"] = json!(0);
    let (url, _) = serve(f);
    let t = out(&matara(&url, &["wo", "show", ORDER]));
    assert!(!t.contains("turn 3"), "{t}");
}

#[test]
fn an_item_without_a_runner_is_starting_however_long_it_takes() {
    let mut f = fake();
    f.child["actual"] = Value::Null;
    f.child["session"] = Value::Null;
    f.child["state_changed_at"] = json!(ago(1));
    let (url, _) = serve(f);
    let t = out(&matara(&url, &["wo", "show", ORDER]));
    assert!(t.contains("starting: no runner has reported yet"), "{t}");
    assert!(section(&t, "Trouble").contains("None"), "{t}");

    let mut f = fake();
    f.child["actual"] = Value::Null;
    f.child["session"] = Value::Null;
    f.child["state_changed_at"] = json!(ago(7));
    let (url, _) = serve(f);
    let t = out(&matara(&url, &["wo", "show", ORDER]));
    // Nothing judges how long is too long: only what Matara recorded is trouble.
    assert!(t.contains("starting: no runner has reported yet"), "{t}");
    assert!(section(&t, "Trouble").contains("None"), "{t}");
}

#[test]
fn reads_every_page_of_items_but_only_the_latest_history() {
    let mut f = fake();
    f.events = (1..=12)
        .map(|n| {
            json!({"seq": n, "at": ago(60 - n), "kind": "resumed", "actor_name": "operator",
                        "work_item_id": CHILD, "detail": {}})
        })
        .collect();
    let (url, s) = serve(f);
    let t = out(&matara(&url, &["wo", "show", ORDER]));
    // Two items, served one to a page: both are drawn.
    assert!(t.contains("Work (0 of 2 items done)"), "{t}");
    assert_eq!(
        section(&t, "Recent")
            .lines()
            .filter(|l| l.contains("resumed"))
            .count(),
        8,
        "{t}"
    );
    let asked = s.lock().unwrap().asked.clone();
    assert_eq!(
        asked
            .iter()
            .filter(|a| a.starts_with("/rest/v1/work_items?"))
            .count(),
        2,
        "{asked:?}"
    );
    // The Work Order is not read again: it is the first item.
    assert!(
        !asked
            .iter()
            .any(|a| a == &format!("/rest/v1/work_orders/{ORDER}")),
        "{asked:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_closed_pipe_ends_quietly() {
    let (url, _) = serve(fake());
    let mut child = Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args(["wo", "show", ORDER])
        .env("MATARA_URL", &url)
        .env("MATARA_TOKEN", "mtr_test")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let o = child.wait_with_output().unwrap();
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(err(&o), "");
}

#[test]
fn shows_what_waits_on_the_person() {
    let mut f = fake();
    f.questions = vec![
        json!({"id": "q1", "text": "Which database?\nPostgres or SQLite?", "wait": true,
        "asked_by": {"name": "floor-manager"}, "asked_to": {"kind": "user"}}),
    ];
    let (url, _) = serve(f);
    let t = out(&matara(&url, &["wo", "show", ORDER]));
    assert!(t.contains("State   Waiting for your answer"), "{t}");
    let needs = section(&t, "Needs you");
    assert!(
        needs.contains("floor-manager asks you and waits for the answer"),
        "{needs}"
    );
    assert!(
        needs.contains("    Which database?\n    Postgres or SQLite?"),
        "{needs}"
    );
    assert!(
        needs.contains(&format!("Run: matara wo resume {ORDER}")),
        "{needs}"
    );

    let mut f = fake();
    f.wo["state"] = json!("in_review");
    f.wo["result"] = json!("Delivered: see the repository.");
    let (url, _) = serve(f);
    let t = out(&matara(&url, &["wo", "show", ORDER]));
    assert!(t.contains("State   Returned for your review"), "{t}");
    let needs = section(&t, "Needs you");
    assert!(needs.contains("Delivered: see the repository."), "{needs}");
    assert!(
        needs.contains(&format!("matara wo download {ORDER}")),
        "{needs}"
    );

    let mut f = fake();
    f.wo["state"] = json!("pushed_back");
    f.wo["push_back_round"] = json!(2);
    f.events.push(json!({"seq": 12, "at": ago(3), "kind": "pushed_back", "actor_name": "floor-manager",
        "work_item_id": ORDER, "detail": {"reasons": "The request names no database.", "round": 2, "rounds": 5}}));
    let (url, _) = serve(f);
    let t = out(&matara(&url, &["wo", "show", ORDER]));
    assert!(t.contains("State   Pushed back, needs your reply"), "{t}");
    let needs = section(&t, "Needs you");
    assert!(needs.contains("(push back 2 of 5)"), "{needs}");
    assert!(needs.contains("The request names no database."), "{needs}");
    assert!(
        needs.contains(&format!("matara wo amend {ORDER} --reply-file FILE")),
        "{needs}"
    );
}

#[test]
fn json_keeps_the_same_facts_as_data() {
    let (url, _) = serve(fake());
    let o = matara(&url, &["wo", "show", ORDER, "-o", "json"]);
    assert!(o.status.success(), "{}", err(&o));
    let v: Value = serde_json::from_str(&out(&o)).unwrap();
    assert_eq!(v["state"], "in_work");
    assert_eq!(v["spent_nano"], 2_500_000_000i64);
    assert_eq!(v["percent_spent"], 25);
    assert_eq!(v["revision"], 3);
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
    assert_eq!(v["items"][1]["station"], "build");
    assert_eq!(v["items"][1]["sent_back"], 2);
    assert_eq!(v["settled"], false);
}

#[test]
fn watch_stops_when_the_work_order_needs_the_person() {
    let mut f = fake();
    f.wo["state"] = json!("in_review");
    let (url, _) = serve(f);
    let o = matara(&url, &["wo", "show", ORDER, "--watch"]);
    assert!(o.status.success(), "{}", err(&o));
    let t = out(&o);
    assert!(t.contains("Stopped watching"), "{t}");
    assert_eq!(t.matches("Spent   ").count(), 1, "{t}");
}

#[test]
fn watch_draws_again_until_the_work_order_ends() {
    let (url, s) = serve(fake());
    let child = Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args(["wo", "show", ORDER, "--watch"])
        .env("MATARA_URL", &url)
        .env("MATARA_TOKEN", "mtr_test")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while s
        .lock()
        .unwrap()
        .asked
        .iter()
        .filter(|a| a.contains("/questions"))
        .count()
        < 2
    {
        assert!(start.elapsed().as_secs() < 20, "never drawn twice");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    s.lock().unwrap().wo["state"] = json!("accepted");
    let o = child.wait_with_output().unwrap();
    assert!(o.status.success(), "{}", err(&o));
    let t = out(&o);
    assert!(t.matches("Spent   ").count() >= 2, "{t}");
    // The Stations, Floor and Revision do not change: read once, not on every redraw.
    let asked = s.lock().unwrap().asked.clone();
    for once in [
        "/rest/v1/stations",
        "/rest/v1/floors/",
        "/rest/v1/floor_revisions/",
    ] {
        assert_eq!(
            asked.iter().filter(|a| a.starts_with(once)).count(),
            1,
            "{once}: {asked:?}"
        );
    }
    assert!(t.contains("State   Accepted: done"), "{t}");
}

#[test]
fn an_unknown_work_order_is_said_in_one_line() {
    let (url, _) = serve(fake());
    let o = matara(
        &url,
        &["wo", "show", "01900000-0000-7000-8000-0000000000ff"],
    );
    assert!(!o.status.success());
    let e = err(&o);
    assert!(e.starts_with("error: no Work Order 01900000"), "{e}");
    assert!(e.contains("matara wo list"), "{e}");
}

fn order(n: usize, floor: &str, state: &str) -> Value {
    json!({"id": format!("01900000-0000-7000-8000-00000000{n:04}"), "title": format!("Order {n}"),
           "state": state, "budget_nano": "5000000000", "spent_nano": "1250000000",
           "created_at": ago(n as i64), "floor_id": floor})
}

#[test]
fn lists_the_newest_twenty_or_all() {
    let mut f = fake();
    f.orders = (1..=25)
        .map(|n| order(n, FLOOR, if n == 1 { "in_review" } else { "accepted" }))
        .collect();
    f.orders
        .push(order(26, "01900000-0000-7000-8000-0000000000f2", "in_work"));
    let (url, _) = serve(f);
    let o = matara(&url, &["wo", "list"]);
    assert!(o.status.success(), "{}", err(&o));
    let t = out(&o);
    assert_eq!(
        t.lines().filter(|l| l.contains("Order ")).count(),
        20,
        "{t}"
    );
    let first = t.lines().next().unwrap();
    assert!(first.starts_with("needs your review"), "{first}");
    assert!(
        first.contains("$1.25 of $5.00") && first.contains("1 min ago"),
        "{first}"
    );
    assert!(
        first.contains("Order 1") && first.ends_with("01900000-0000-7000-8000-000000000001"),
        "{first}"
    );
    assert!(t.contains("--all shows every one"), "{t}");

    let t = out(&matara(&url, &["wo", "list", "--all"]));
    assert_eq!(
        t.lines().filter(|l| l.contains("Order ")).count(),
        26,
        "{t}"
    );
    assert!(!t.contains("--all shows"), "{t}");

    let t = out(&matara(
        &url,
        &["wo", "list", "--floor", "Product Development", "--all"],
    ));
    assert_eq!(
        t.lines().filter(|l| l.contains("Order ")).count(),
        25,
        "{t}"
    );

    let v: Value =
        serde_json::from_str(&out(&matara(&url, &["wo", "list", "-o", "json"]))).unwrap();
    assert_eq!(v["work_orders"].as_array().unwrap().len(), 20);
    assert_eq!(v["more"], true);
    assert_eq!(v["work_orders"][0]["spent_nano"], "1250000000");
}

#[test]
fn an_unknown_floor_lists_the_floors() {
    let (url, _) = serve(fake());
    let o = matara(&url, &["wo", "list", "--floor", "Nope"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("Product Development"), "{}", err(&o));
}
