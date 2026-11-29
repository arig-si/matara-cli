//! `matara wo create` against a fake Matara.

use std::{
    collections::HashMap,
    path::Path,
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path as UrlPath, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const ME: &str = "01900000-0000-7000-8000-00000000000a";
const FLOOR: &str = "01900000-0000-7000-8000-0000000000f1";
const OTHER_FLOOR: &str = "01900000-0000-7000-8000-0000000000f2";
const REVISION: &str = "01900000-0000-7000-8000-0000000000e1";
const ORDER: &str = "01900000-0000-7000-8000-0000000000c1";

#[derive(Clone, Copy, PartialEq)]
enum Attachments {
    /// The submit takes `attachments`, and the OpenAPI document says so.
    Taken,
    /// An older Matara: the document lists SubmitBody without `attachments`.
    NotInDocument,
    /// An older Matara without a document: the submit answers 422 for the unknown field.
    RefusedOnSubmit,
}

struct Fake {
    floors: Vec<Value>,
    me: Value,
    attachments: Attachments,
    /// The title Matara refuses, with its message.
    refuse_title: Option<String>,
    /// Cut off the answer of this many first creates, after creating.
    cut_off_creates: usize,
    /// Answer every create with this server error.
    fail_creates: Option<StatusCode>,
    /// `(Idempotency-Key, body)` of every create received.
    creates: Vec<(String, Value)>,
    /// Work Orders by Idempotency-Key.
    created: HashMap<String, Value>,
    /// `(path, Idempotency-Key, Content-Type, content)` of every upload.
    uploads: Vec<(String, String, String, Vec<u8>)>,
}

type Shared = Arc<Mutex<Fake>>;

fn floor(id: &str, name: &str) -> Value {
    json!({"id": id, "kind": "floor", "name": name, "default_revision_id": REVISION})
}

impl Fake {
    fn new() -> Fake {
        Fake {
            floors: vec![
                floor(FLOOR, "product-development"),
                floor(OTHER_FLOOR, "research"),
            ],
            me: json!({"id": ME, "kind": "user", "name": "Neer", "email": "neer@example.com", "role": "owner"}),
            attachments: Attachments::Taken,
            refuse_title: None,
            cut_off_creates: 0,
            fail_creates: None,
            creates: vec![],
            created: HashMap::new(),
            uploads: vec![],
        }
    }
}

fn problem(status: StatusCode, code: &str, detail: &str, errors: Value) -> Response {
    let mut body = json!({"status": status.as_u16(), "code": code, "detail": detail});
    if !errors.is_null() {
        body["errors"] = errors;
    }
    (
        status,
        [("content-type", "application/problem+json")],
        body.to_string(),
    )
        .into_response()
}

fn authed(h: &HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer mtr_test")
}

async fn me(State(s): State<Shared>, h: HeaderMap) -> Response {
    if !authed(&h) {
        return problem(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Authentication is required or the credential is not valid.",
            Value::Null,
        );
    }
    Json(s.lock().unwrap().me.clone()).into_response()
}

async fn floors(State(s): State<Shared>) -> Json<Value> {
    Json(json!({"data": s.lock().unwrap().floors, "next_cursor": null}))
}

async fn one_floor(State(s): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    let f = s
        .lock()
        .unwrap()
        .floors
        .iter()
        .find(|f| f["id"] == id)
        .cloned();
    match f {
        Some(f) => Json(f).into_response(),
        None => problem(
            StatusCode::NOT_FOUND,
            "not_found",
            "No such resource.",
            Value::Null,
        ),
    }
}

async fn groups() -> Json<Value> {
    Json(
        json!({"data": [{"id": "g1", "name": "top", "root_station_id": "st-1"}], "next_cursor": null}),
    )
}

async fn users() -> Json<Value> {
    Json(json!({"data": [
        {"id": ME, "kind": "user", "name": "Neer", "email": "neer@example.com"},
        {"id": "01900000-0000-7000-8000-0000000000b0", "kind": "user", "name": "Bea", "email": "bea@example.com"}
    ], "next_cursor": null}))
}

async fn openapi(State(s): State<Shared>) -> Response {
    let mut props = json!({"floor_id": {}, "title": {}, "request": {}, "budget_nano": {}});
    match s.lock().unwrap().attachments {
        Attachments::Taken => props["attachments"] = json!({"type": "array"}),
        Attachments::NotInDocument => {}
        Attachments::RefusedOnSubmit => {
            return problem(
                StatusCode::NOT_FOUND,
                "not_found",
                "No such resource.",
                Value::Null,
            );
        }
    }
    Json(json!({"components": {"schemas": {"SubmitBody": {"properties": props}}}})).into_response()
}

async fn upload(
    State(s): State<Shared>,
    UrlPath((floor, sha)): UrlPath<(String, String)>,
    h: HeaderMap,
    body: Bytes,
) -> Response {
    let got: String = Sha256::digest(&body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != sha {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_field",
            "bad hash",
            json!([{"pointer": "sha256", "code": "invalid_format", "detail": "bad hash"}]),
        );
    }
    let header = |k: &str| {
        h.get(k)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    s.lock().unwrap().uploads.push((
        format!("/floors/{floor}/files/{sha}"),
        header("idempotency-key"),
        header("content-type"),
        body.to_vec(),
    ));
    (
        StatusCode::CREATED,
        Json(json!({"kind": "file", "floor_id": floor, "sha256": sha, "size": body.len()})),
    )
        .into_response()
}

async fn create(State(s): State<Shared>, h: HeaderMap, Json(body): Json<Value>) -> Response {
    let key = h
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let mut f = s.lock().unwrap();
    f.creates.push((key.clone(), body.clone()));
    if body.get("attachments").is_some() && f.attachments == Attachments::RefusedOnSubmit {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_field",
            "attachments is not a known field",
            json!([{"pointer": "/attachments", "code": "unknown_field", "detail": "attachments is not a known field"}]),
        );
    }
    if let Some(status) = f.fail_creates {
        return problem(
            status,
            "internal_error",
            "An internal error occurred.",
            Value::Null,
        );
    }
    if let Some(detail) = f.refuse_title.clone() {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_field",
            &detail,
            json!([{"pointer": "/title", "code": "too_long", "detail": detail}]),
        );
    }
    let order = f
        .created
        .entry(key)
        .or_insert_with(|| {
            let mut o = body.clone();
            o["id"] = json!(ORDER);
            o["kind"] = json!("work_order");
            o["state"] = json!("in_handoff");
            o
        })
        .clone();
    if f.cut_off_creates > 0 {
        f.cut_off_creates -= 1;
        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(b"{\"id\":")),
            Err(std::io::Error::other("cut off")),
        ];
        return Response::builder()
            .status(StatusCode::CREATED)
            .header("content-type", "application/json")
            .body(Body::from_stream(futures::stream::iter(chunks)))
            .unwrap();
    }
    (StatusCode::CREATED, Json(order)).into_response()
}

/// Starts the fake Matara; its address and its state.
fn serve(fake: Fake) -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(fake));
    let app = Router::new()
        .route("/rest/v1/me", get(me))
        .route("/rest/v1/floors", get(floors))
        .route("/rest/v1/floors/{id}", get(one_floor))
        .route("/rest/v1/station_groups", get(groups))
        .route("/rest/v1/users", get(users))
        .route("/rest/v1/openapi.json", get(openapi))
        .route("/rest/v1/floors/{floor}/files/{sha}", put(upload))
        .route("/rest/v1/work_orders", post(create))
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
        .env_remove("MATARA_FLOOR")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

const BODY: &str = "# ExampleMem Lite\n\nA small fact store.\n\n  - keep this indent  \n";

fn work_order(dir: &Path, front: &str) -> String {
    let file = dir.join("wo.md");
    std::fs::write(&file, format!("---\n{front}---\n\n{BODY}")).unwrap();
    file.display().to_string()
}

#[test]
fn creates_a_work_order_without_inputs() {
    let (url, s) = serve(Fake::new());
    let dir = tempfile::tempdir().unwrap();
    let file = work_order(dir.path(), "budget: 12.50\nacceptance: It runs.\n");
    let o = matara(
        &url,
        &[
            "wo",
            "create",
            &file,
            "-f",
            "product-development",
            "--due",
            "2026-12-31",
            "-y",
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));

    let out: Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(out["id"], ORDER);
    let f = s.lock().unwrap();
    assert_eq!(f.creates.len(), 1);
    let (key, body) = &f.creates[0];
    assert!(!key.is_empty());
    assert_eq!(
        body,
        &json!({
            "floor_id": FLOOR,
            "title": "ExampleMem Lite",
            "request": BODY,
            "budget_nano": "12500000000",
            "customer_id": ME,
            "acceptance": "It runs.",
            "due_on": "2026-12-31",
        })
    );
    assert!(f.uploads.is_empty());
    let e = stderr(&o);
    assert!(
        e.contains("Budget    $12.50") && e.contains("Customer  you, Neer <neer@example.com>"),
        "{e}"
    );
}

#[test]
fn uploads_and_attaches_the_inputs() {
    let (url, s) = serve(Fake::new());
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("mem-lite");
    std::fs::create_dir_all(folder.join("inputs/data")).unwrap();
    std::fs::write(
        folder.join("work-order.md"),
        format!("---\nbudget: 5\nfloor: product-development\n---\n{BODY}"),
    )
    .unwrap();
    std::fs::write(folder.join("inputs/brief.txt"), "brief").unwrap();
    std::fs::write(folder.join("inputs/data/facts.csv"), "a,b\n").unwrap();
    std::fs::write(folder.join("requester.md"), "never sent").unwrap();

    let o = matara(
        &url,
        &[
            "wo",
            "create",
            folder.to_str().unwrap(),
            "--yes",
            "-o",
            "text",
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(stdout(&o), format!("{ORDER}\n"));

    let f = s.lock().unwrap();
    let sha = |c: &str| -> String {
        Sha256::digest(c)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let sent: Vec<_> = f
        .uploads
        .iter()
        .map(|u| (u.0.clone(), u.2.clone(), u.3.clone()))
        .collect();
    assert_eq!(
        sent,
        [
            (
                format!("/floors/{FLOOR}/files/{}", sha("brief")),
                "text/plain".to_owned(),
                b"brief".to_vec()
            ),
            (
                format!("/floors/{FLOOR}/files/{}", sha("a,b\n")),
                "text/csv".to_owned(),
                b"a,b\n".to_vec()
            ),
        ]
    );
    assert!(f.uploads.iter().all(|u| !u.1.is_empty()));
    assert_eq!(
        f.creates[0].1["attachments"],
        json!([
            {"label": "brief.txt", "file_sha256": sha("brief")},
            {"label": "data/facts.csv", "file_sha256": sha("a,b\n")},
        ])
    );
    assert!(!f.creates[0].1.to_string().contains("never sent"));
    let e = stderr(&o);
    assert!(
        e.contains("Inputs    2 files, 9 B") && e.contains("data/facts.csv  4 B"),
        "{e}"
    );
}

#[test]
fn repeats_matara_on_a_refused_field() {
    let mut fake = Fake::new();
    fake.refuse_title = Some("title is at most 1000 characters".into());
    let (url, _) = serve(fake);
    let dir = tempfile::tempdir().unwrap();
    let file = work_order(dir.path(), "budget: 5\n");
    let o = matara(&url, &["wo", "create", &file, "-f", FLOOR, "-y"]);
    assert!(!o.status.success());
    let e = stderr(&o);
    assert!(
        e.contains("Matara refused the Work Order (422 invalid_field)"),
        "{e}"
    );
    assert!(
        e.contains("the first heading of") && e.contains("title is at most 1000 characters"),
        "{e}"
    );
}

#[test]
fn lists_the_floors_of_an_ambiguous_or_unknown_name() {
    let mut fake = Fake::new();
    fake.floors
        .push(floor("01900000-0000-7000-8000-0000000000f3", "research"));
    let (url, s) = serve(fake);
    let dir = tempfile::tempdir().unwrap();
    let file = work_order(dir.path(), "budget: 5\n");

    let o = matara(&url, &["wo", "create", &file, "-f", "research", "-y"]);
    assert!(!o.status.success());
    let e = stderr(&o);
    assert!(
        e.contains("--floor: 2 Floors are named `research`; pass the id of one"),
        "{e}"
    );
    assert!(e.contains(OTHER_FLOOR) && e.contains("0000000000f3"), "{e}");

    let o = matara(
        &url,
        &["wo", "create", &file, "-f", "Product Development", "-y"],
    );
    let e = stderr(&o);
    assert!(
        e.contains("no Floor is named `Product Development`. The Floors:"),
        "{e}"
    );
    assert!(e.contains("product-development"), "{e}");
    assert!(s.lock().unwrap().creates.is_empty());
}

#[test]
fn a_dry_run_sends_nothing() {
    let (url, s) = serve(Fake::new());
    let dir = tempfile::tempdir().unwrap();
    let file = work_order(dir.path(), "budget: 5\nfloor: product-development\n");
    let input = dir.path().join("notes.md");
    std::fs::write(&input, "notes").unwrap();
    let o = matara(
        &url,
        &[
            "wo",
            "create",
            &file,
            "-i",
            input.to_str().unwrap(),
            "--dry-run",
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let out: Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(out["dry_run"], true);
    assert_eq!(out["uploads"][0]["method"], "PUT");
    assert_eq!(out["create"]["body"]["budget_nano"], "5000000000");
    assert_eq!(out["create"]["body"]["attachments"][0]["label"], "notes.md");
    let f = s.lock().unwrap();
    assert!(f.creates.is_empty() && f.uploads.is_empty());
    assert!(stderr(&o).contains("Dry run: nothing was uploaded or created."));
}

#[test]
fn a_retry_after_a_lost_answer_creates_it_once() {
    let mut fake = Fake::new();
    fake.cut_off_creates = 1;
    let (url, s) = serve(fake);
    let dir = tempfile::tempdir().unwrap();
    let file = work_order(dir.path(), "budget: 5\n");
    let o = matara(
        &url,
        &["wo", "create", &file, "-f", "product-development", "-y"],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let out: Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(out["id"], ORDER);
    let f = s.lock().unwrap();
    assert_eq!(f.creates.len(), 2);
    assert_eq!(f.creates[0].0, f.creates[1].0);
    assert_eq!(f.created.len(), 1);
}

#[test]
fn a_given_idempotency_key_is_sent() {
    let (url, s) = serve(Fake::new());
    let dir = tempfile::tempdir().unwrap();
    let file = work_order(dir.path(), "budget: 5\n");
    let args = [
        "wo",
        "create",
        &file,
        "-f",
        "product-development",
        "-y",
        "--idempotency-key",
        "retry-1",
    ];
    assert!(matara(&url, &args).status.success());
    assert!(matara(&url, &args).status.success());
    let f = s.lock().unwrap();
    assert_eq!(f.creates.len(), 2);
    assert!(f.creates.iter().all(|c| c.0 == "retry-1"));
    assert_eq!(f.created.len(), 1);
}

#[test]
fn says_when_matara_cannot_take_inputs_yet() {
    for mode in [Attachments::NotInDocument, Attachments::RefusedOnSubmit] {
        let mut fake = Fake::new();
        fake.attachments = mode;
        let (url, s) = serve(fake);
        let dir = tempfile::tempdir().unwrap();
        let file = work_order(dir.path(), "budget: 5\n");
        let input = dir.path().join("notes.md");
        std::fs::write(&input, "notes").unwrap();
        let o = matara(
            &url,
            &[
                "wo",
                "create",
                &file,
                "-f",
                "product-development",
                "-i",
                input.to_str().unwrap(),
                "-y",
            ],
        );
        assert!(!o.status.success());
        let e = stderr(&o);
        assert!(e.contains("this Matara cannot take file inputs yet"), "{e}");
        assert!(e.contains("Nothing was"), "{e}");
        let f = s.lock().unwrap();
        assert!(f.created.is_empty());
        if mode == Attachments::NotInDocument {
            assert!(f.uploads.is_empty() && f.creates.is_empty());
        }
    }
}

#[test]
fn asks_before_creating_and_refuses_without_a_terminal() {
    let (url, s) = serve(Fake::new());
    let dir = tempfile::tempdir().unwrap();
    let file = work_order(dir.path(), "budget: 5\n");
    let o = matara(&url, &["wo", "create", &file, "-f", "product-development"]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("pass --yes"), "{}", stderr(&o));
    assert!(s.lock().unwrap().creates.is_empty());
}

#[test]
fn a_service_account_names_its_customer() {
    let mut fake = Fake::new();
    fake.me =
        json!({"id": "sa-1", "kind": "service_account", "name": "submitter", "station_id": null});
    let (url, s) = serve(fake);
    let dir = tempfile::tempdir().unwrap();
    let file = work_order(dir.path(), "budget: 5\n");
    let o = matara(
        &url,
        &["wo", "create", &file, "-f", "product-development", "-y"],
    );
    assert!(
        stderr(&o).contains("must name the Work Order's customer: pass --customer"),
        "{}",
        stderr(&o)
    );

    let o = matara(
        &url,
        &[
            "wo",
            "create",
            &file,
            "-f",
            "product-development",
            "-y",
            "--customer",
            "bea@example.com",
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(
        s.lock().unwrap().creates[0].1["customer_id"],
        "01900000-0000-7000-8000-0000000000b0"
    );
}

#[test]
fn a_refused_token_names_where_it_came_from() {
    let (url, _) = serve(Fake::new());
    let dir = tempfile::tempdir().unwrap();
    let file = work_order(dir.path(), "budget: 5\n");
    let o = Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args([
            "wo",
            "create",
            &file,
            "-f",
            "product-development",
            "-y",
            "--url",
            &url,
            "--token",
            "wrong",
        ])
        .env_remove("MATARA_TOKEN")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("did not accept the token") && stderr(&o).contains("--token"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn shows_the_idempotency_key_before_creating_and_after_a_server_error() {
    let mut fake = Fake::new();
    fake.fail_creates = Some(StatusCode::INTERNAL_SERVER_ERROR);
    let (url, s) = serve(fake);
    let dir = tempfile::tempdir().unwrap();
    let file = work_order(dir.path(), "budget: 5\n");
    let o = matara(
        &url,
        &["wo", "create", &file, "-f", "product-development", "-y"],
    );
    assert!(!o.status.success());
    let e = stderr(&o);
    let key = s.lock().unwrap().creates[0].0.clone();
    let before = e
        .find(&format!("Creating it with Idempotency-Key {key}"))
        .expect(&e);
    let after = e
        .find(&format!(
            "run the same command again with --idempotency-key {key}"
        ))
        .expect(&e);
    assert!(before < after, "{e}");
    assert!(e.contains("500 internal_error"), "{e}");
}

#[test]
fn checks_the_connection_before_the_work_order() {
    let o = Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args(["wo", "create", "no-such-file.md"])
        .env_remove("MATARA_URL")
        .env("MATARA_TOKEN", "mtr_test")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(stderr(&o).contains("no Matara address"), "{}", stderr(&o));

    let o = Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args([
            "wo",
            "create",
            "no-such-file.md",
            "--url",
            "http://matara.example.com",
        ])
        .env("MATARA_TOKEN", "mtr_test")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(stderr(&o).contains("use https://"), "{}", stderr(&o));

    let o = Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args([
            "wo",
            "create",
            "no-such-file.md",
            "--url",
            "http://localhost:9",
        ])
        .env("MATARA_TOKEN", "mtr_a mtr_b")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(stderr(&o).contains("MATARA_TOKEN"), "{}", stderr(&o));
}

#[cfg(unix)]
#[test]
fn refuses_a_symbolic_link_in_inputs_before_anything_is_sent() {
    let (url, s) = serve(Fake::new());
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("wo");
    std::fs::create_dir_all(folder.join("inputs")).unwrap();
    std::fs::write(
        folder.join("work-order.md"),
        format!("---\nbudget: 5\n---\n{BODY}"),
    )
    .unwrap();
    std::fs::write(dir.path().join("secret"), "secret").unwrap();
    std::os::unix::fs::symlink(dir.path().join("secret"), folder.join("inputs/secret")).unwrap();
    let o = matara(
        &url,
        &[
            "wo",
            "create",
            folder.to_str().unwrap(),
            "-f",
            "product-development",
            "-y",
        ],
    );
    assert!(!o.status.success());
    assert!(stderr(&o).contains("is a symbolic link"), "{}", stderr(&o));
    let f = s.lock().unwrap();
    assert!(f.uploads.is_empty() && f.creates.is_empty());
}
