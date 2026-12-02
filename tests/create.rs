mod fixture {
    include!("create/fixture.rs");
}

use axum::http::StatusCode;
use serde_json::{Value, json};
use std::{
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use fixture::{json_response, matara, ok, server};

const SHA: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

#[test]
fn uploads_folder_inputs_and_monitors_by_default() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    let url = server(move |method, uri, body| {
        log.lock()
            .unwrap()
            .push((method.to_owned(), uri.to_owned()));
        match (method, uri) {
            ("GET", "/rest/v1/floors?limit=100") => ok(json!([{
                "id":"floor", "name":"product", "default_revision_id":"rev"
            }])),
            ("POST", "/rest/v1/floors/floor/files") => {
                let body = String::from_utf8_lossy(body);
                assert!(body.contains("name=\"file\""));
                assert!(body.contains("hello"));
                json_response(StatusCode::CREATED, json!({"data": {"sha256": SHA}}))
            }
            ("POST", "/rest/v1/orders") => {
                let body: Value = serde_json::from_slice(body).unwrap();
                assert_eq!(
                    body,
                    json!({
                        "floor_id":"floor", "title":"Title", "budget_nano":5_000_000_000i64,
                        "request":"# Title\n\nExact request.\n", "due_on":"2026-12-31",
                        "profile":"fast", "customer_email":"customer@example.com",
                        "attachments":[{"label":"brief.txt","file_sha256":SHA}]
                    })
                );
                json_response(
                    StatusCode::CREATED,
                    json!({"data": {
                        "id":"order", "state":"in_handoff"
                    }}),
                )
            }
            ("GET", "/rest/v1/orders/order") => ok(json!({
                "id":"order","title":"Title","state":"in_review","root_item_id":"root",
                "revision_id":"rev","floor_id":"floor","budget_nano":5_000_000_000i64
            })),
            ("GET", "/rest/v1/items/root") => ok(json!({"id":"root","result":"Done."})),
            (
                "GET",
                "/rest/v1/orders/order/asks?state=open&addressed_to=me&limit=100"
                | "/rest/v1/revisions/rev/stations?limit=100"
                | "/rest/v1/approval-requests?work_order_id=order&limit=100",
            ) => ok(json!([])),
            _ => panic!("unexpected {method} {uri}"),
        }
    });
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("inputs")).unwrap();
    fs::write(dir.path().join("inputs/brief.txt"), "hello").unwrap();
    fs::write(dir.path().join("work-order.md"), "---\nfloor: product\nbudget: 5\ncustomer: customer@example.com\ndue: 2026-12-31\nprofile: fast\n---\n\n# Title\n\nExact request.\n").unwrap();
    let output = matara(&url, &["create", dir.path().to_str().unwrap(), "--yes"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{err}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["id"],
        "order"
    );
    assert!(
        err.contains("Returned for review.") && err.contains("matara wo accept order"),
        "{err}"
    );
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|(method, uri)| method == "GET" && uri.ends_with("/orders/order"))
    );
}

#[test]
fn create_stops_monitoring_on_an_ask_addressed_to_the_caller() {
    let polls = Arc::new(AtomicUsize::new(0));
    let server_polls = polls.clone();
    let url = server(move |method, uri, _| match (method, uri) {
        ("GET", "/rest/v1/floors?limit=100") => ok(json!([{"id":"floor","name":"product"}])),
        ("POST", "/rest/v1/orders") => {
            json_response(StatusCode::CREATED, json!({"data":{"id":"order"}}))
        }
        ("GET", "/rest/v1/orders/order") => ok(json!({
            "id":"order","title":"Title","root_item_id":"root","revision_id":"rev",
            "state": if server_polls.fetch_add(1, Ordering::Relaxed) == 0 { "in_work" } else { "accepted" }
        })),
        ("GET", "/rest/v1/items/root") => ok(json!({"id":"root"})),
        ("GET", "/rest/v1/revisions/rev/stations?limit=100") => {
            ok(json!([{"id":"s","name":"planner"}]))
        }
        ("GET", "/rest/v1/orders/order/asks?state=open&addressed_to=me&limit=100") => {
            json_response(
                StatusCode::OK,
                json!({
                    "data":[{"id":"first","asking_station_id":"s","text":"Confirm port 42.","wait":true}],
                    "next_after":"first"
                }),
            )
        }
        ("GET", "/rest/v1/orders/order/asks?state=open&addressed_to=me&limit=100&after=first") => {
            ok(json!([{"id":"second","asking_station_id":"s","text":"Use HTTPS.","wait":false}]))
        }
        ("GET", "/rest/v1/approval-requests?work_order_id=order&limit=100") => ok(json!([])),
        _ => panic!("unexpected {method} {uri}"),
    });
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("request.md");
    fs::write(&file, "---\nfloor: product\nbudget: 5\n---\n# Title\n").unwrap();
    let output = matara(&url, &["create", file.to_str().unwrap(), "--yes"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(polls.load(Ordering::Relaxed), 1, "{stderr}");
    for phrase in [
        "Open Asks (2)",
        "Confirm port 42.",
        "Use HTTPS.",
        "matara wo resume order",
    ] {
        assert!(stderr.contains(phrase), "{stderr}");
    }
    assert!(
        stderr.find("Confirm port 42.") < stderr.find("Use HTTPS."),
        "{stderr}"
    );
}

#[test]
fn dry_run_describes_the_submit_without_writing() {
    let url = server(|method, uri, _| {
        assert_eq!((method, uri), ("GET", "/rest/v1/floors?limit=100"));
        ok(json!([{"id":"floor","name":"product","default_revision_id":"rev"}]))
    });
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("request.md");
    fs::write(&file, "# Title\n").unwrap();
    let output = matara(
        &url,
        &[
            "create",
            file.to_str().unwrap(),
            "--floor",
            "product",
            "--budget",
            "0",
            "--dry-run",
        ],
    )
    .output()
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["create"]["url"], format!("{url}/rest/v1/orders"));
    assert_eq!(result["create"]["body"]["budget_nano"], 0);
    assert!(result["create"]["body"].get("customer_id").is_none());
}

#[test]
fn detached_create_sends_the_budget_for_matara_to_judge() {
    let url = server(|method, uri, body| match (method, uri) {
        ("GET", "/rest/v1/floors?limit=100") => ok(json!([{"id":"floor","name":"product"}])),
        ("POST", "/rest/v1/orders") => {
            assert_eq!(
                serde_json::from_slice::<Value>(body).unwrap()["budget_nano"],
                0
            );
            json_response(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"errors": {"budget_nano": ["must be positive"]}}),
            )
        }
        _ => panic!("unexpected {method} {uri}"),
    });
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("request.md");
    fs::write(&file, "# Title\n").unwrap();
    let output = matara(
        &url,
        &[
            "create",
            file.to_str().unwrap(),
            "--floor",
            "product",
            "--budget",
            "0",
            "--yes",
            "--detach",
        ],
    )
    .output()
    .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--budget: must be positive"));
}
