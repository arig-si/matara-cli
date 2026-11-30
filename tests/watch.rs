mod fixture {
    include!("create/fixture.rs");
}

use axum::http::StatusCode;
use fixture::{json_response, matara, ok, server};
use serde_json::{Value, json};
use std::{
    io::Write,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[test]
fn sends_the_answer_and_displays_the_delivery() {
    let answered = Arc::new(AtomicBool::new(false));
    let state = answered.clone();
    let url = server(move |method, uri, body| {
        let done = state.load(Ordering::Relaxed);
        match (method, uri) {
            ("GET", "/rest/v1/orders/order") => ok(json!({
                "id":"order","root_item_id":"root","title":"Example","revision_id":"rev","floor_id":"floor",
                "state": if done { "in_review" } else { "in_work" },
                "spent_nano":1_000_000_000i64,"budget_nano":5_000_000_000i64,
                "submitted_by":{"kind":"person","id":"owner"}
            })),
            ("GET", "/rest/v1/items/root") => ok(if done {
                json!({"id":"root","result":"Done.","returned_attachments":[{"label":"app.bundle","file_sha256":"digest"}]})
            } else {
                json!({"id":"root"})
            }),
            ("GET", "/rest/v1/revisions/rev/stations?limit=100") => {
                ok(json!([{"id":"s","name":"planner"}]))
            }
            ("GET", "/rest/v1/orders/order/questions?state=open&addressed_to=me&limit=100") => {
                ok(if done {
                    json!([])
                } else {
                    json!([{"id":"q","item_id":"root","asking_station_id":"s","asked_to":{"kind":"user","id":"owner"},
                    "text":"Which port?","wait":true}])
                })
            }
            ("PUT", "/rest/v1/questions/q/answer") => {
                assert_eq!(
                    serde_json::from_slice::<Value>(body).unwrap(),
                    json!({"answer":"Use 42.\nThanks!"})
                );
                state.store(true, Ordering::Relaxed);
                ok(json!({"id":"q","state":"answered"}))
            }
            _ => panic!("unexpected {method} {uri}"),
        }
    });
    let mut child = matara(&url, &["resume", "order"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"1\nUse 42.\nThanks!\n.\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(answered.load(Ordering::Relaxed));
    assert!(
        stderr.contains("planner asks, and waits for the answer")
            && stderr.contains("Answer to Question 1 sent."),
        "{stderr}"
    );
    assert!(
        stderr.contains("Returned for review.")
            && stderr.contains("app.bundle")
            && stderr.contains("/floors/floor/files/digest"),
        "{stderr}"
    );
}

#[test]
fn shows_the_root_push_back_and_stops() {
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        match uri {
            "/rest/v1/orders/order" => ok(json!({
                "id":"order","root_item_id":"root","state":"pushed_back","title":"Example","revision_id":"rev"
            })),
            "/rest/v1/items/root" => ok(json!({"id":"root","push_back_count":2})),
            "/rest/v1/orders/order/questions?state=open&addressed_to=me&limit=100"
            | "/rest/v1/revisions/rev/stations?limit=100" => ok(json!([])),
            "/rest/v1/orders/order/history?kind=pushed_back&limit=100" => json_response(
                StatusCode::OK,
                json!({
                    "data":[
                        {"work_item_id":"root","detail":{"round":2,"rounds":5,"reasons":"Which port?\nWhat platform?"}},
                        {"work_item_id":"child","detail":{"reasons":"A different issue"}}
                    ],
                    "next_after": null
                }),
            ),
            _ => panic!("unexpected {uri}"),
        }
    });
    let output = matara(&url, &["resume", "order"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    for text in [
        "push back 2 of 5",
        "Which port?",
        "What platform?",
        "matara wo amend order",
    ] {
        assert!(stderr.contains(text), "{stderr}");
    }
    assert!(!stderr.contains("A different issue"), "{stderr}");
}
