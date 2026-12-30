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
    answer_from_watch(false);
}

#[test]
fn displays_the_existing_answer_and_resumes_after_a_conflict() {
    answer_from_watch(true);
}

fn answer_from_watch(conflict: bool) {
    let answered = Arc::new(AtomicBool::new(false));
    let state = answered.clone();
    let url = server(move |method, uri, body| {
        let done = state.load(Ordering::Relaxed);
        match (method, uri) {
            ("GET", "/rest/v1/orders/order") => ok(json!({
                "id":"order","root_work_item_id":"root","revision_id":"rev","floor_id":"floor",
                "root_work_item":{"id":"root","title":"Example",
                    "state": if done { "in_review" } else { "in_work" },
                    "spent_nano":1_000_000_000i64,"budget_nano":5_000_000_000i64},
                "submitted_by":{"kind":"user","id":"owner"}
            })),
            ("GET", "/rest/v1/items/root") => ok(if done {
                json!({"id":"root","result":"Done.","returned_attachments":[{"label":"app.bundle","file_sha256":"digest"}]})
            } else {
                json!({"id":"root"})
            }),
            ("GET", "/rest/v1/revisions/rev/stations?limit=100") => {
                ok(json!([{"id":"s","name":"planner"}]))
            }
            ("GET", "/rest/v1/orders/order/asks?state=open&addressed_to=me&limit=100") => {
                ok(if done {
                    json!([])
                } else {
                    json!([{"id":"q","item_id":"root","asking_station_id":"s","asked_to":{"kind":"user","id":"owner"},
                    "text":"Which port?","wait":true}])
                })
            }
            ("PUT", "/rest/v1/asks/q/answer") => {
                assert_eq!(
                    serde_json::from_slice::<Value>(body).unwrap(),
                    json!({"answer":"Use 42.\nThanks!"})
                );
                if conflict {
                    json_response(
                        StatusCode::CONFLICT,
                        json!({"errors":{"detail":"Ask was already answered"}}),
                    )
                } else {
                    state.store(true, Ordering::Relaxed);
                    ok(json!({"id":"q","state":"answered"}))
                }
            }
            ("GET", "/rest/v1/orders/order/asks?state=answered&limit=100") if conflict => {
                state.store(true, Ordering::Relaxed);
                ok(json!([
                    {"id":"other","ask_id":"q","answer":"This answer belongs to a different Ask."},
                    {"id":"q","answer":"Use 17.\nAlready deployed."}
                ]))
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
        stderr.contains("planner asks, and waits for the answer"),
        "{stderr}"
    );
    if conflict {
        assert!(
            stderr.contains("Ask 1 was already answered:\n    Use 17.\n    Already deployed.")
                && stderr.contains("Your answer to Ask 1 was:\n    Use 42.\n    Thanks!"),
            "{stderr}"
        );
        assert!(
            !stderr.contains("This answer belongs to a different Ask."),
            "{stderr}"
        );
    } else {
        assert!(stderr.contains("Answer to Ask 1 sent."), "{stderr}");
    }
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
                "id":"order","root_work_item_id":"root","revision_id":"rev",
                "root_work_item":{"id":"root","state":"pushed_back","title":"Example",
                    "budget_nano":1_000_000_000,"spent_nano":0}
            })),
            "/rest/v1/items/root" => ok(json!({"id":"root","push_back_count":2})),
            "/rest/v1/orders/order/asks?state=open&addressed_to=me&limit=100"
            | "/rest/v1/revisions/rev/stations?limit=100" => ok(json!([])),
            "/rest/v1/orders/order/history?kind=pushed_back&limit=100" => json_response(
                StatusCode::OK,
                json!({
                    "data":[
                        {"work_item_id":"root","reasons":"Which port?\nWhat platform?","detail":{"round":2,"rounds":5}},
                        {"work_item_id":"child","reasons":"A different issue","detail":{}}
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

#[test]
fn stops_at_an_open_root_blocker_with_its_retry_command() {
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        match uri {
            "/rest/v1/orders/order" => ok(json!({
                "id":"order","root_work_item_id":"root","revision_id":"rev",
                "root_work_item":{"id":"root","state":"in_handoff","title":"Example",
                    "budget_nano":1_000_000_000,"spent_nano":0}
            })),
            "/rest/v1/items/root" => ok(json!({"id":"root",
                "blockers":[
                    {"id":"blk_01jd0000000000000000000000","item_id":"root","reason":"gave_up",
                        "detail":"setup failed (exit 17)","raised_by":"runtime",
                        "raised_at":"2026-11-29T12:00:00Z","cleared_at":null},
                    {"id":"blk_01jd0000000000000000000001","item_id":"root","reason":"crashes",
                        "detail":null,"raised_by":"runtime",
                        "raised_at":"2026-11-29T12:01:00Z","cleared_at":null}]})),
            "/rest/v1/orders/order/asks?state=open&addressed_to=me&limit=100"
            | "/rest/v1/revisions/rev/stations?limit=100" => ok(json!([])),
            _ => panic!("unexpected {uri}"),
        }
    });
    let output = matara(&url, &["resume", "order"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    for text in [
        "The Work Order is blocked: its agent gave up (setup failed (exit 17))",
        "The Work Order is blocked: its runner kept crashing",
    ] {
        assert!(stderr.contains(text), "{stderr}");
    }
    assert_eq!(
        stderr.matches("matara wo retry root").count(),
        1,
        "{stderr}"
    );
}

#[test]
fn answers_an_ask_by_id_and_reports_json_success() {
    let url = server(|method, uri, body| {
        assert_eq!((method, uri), ("PUT", "/rest/v1/asks/ask-1/answer"));
        assert_eq!(
            serde_json::from_slice::<Value>(body).unwrap(),
            json!({"answer":"Use port 42."})
        );
        ok(json!({"id":"ask-1","state":"answered"}))
    });
    let output = matara(
        &url,
        &["answer", "ask-1", "--text", "Use port 42.", "-o", "json"],
    )
    .output()
    .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({"ask_id":"ask-1","answered":true})
    );

    let help = matara(&url, &["answer", "--help"]).output().unwrap();
    assert!(help.status.success(), "{help:?}");
    assert!(String::from_utf8_lossy(&help.stdout).contains("<ASK_ID>"));
}
