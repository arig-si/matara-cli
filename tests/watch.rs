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
            ("GET", "/rest/v1/approval-requests?work_order_id=order&limit=100") => ok(json!([])),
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
                "root_work_item":{"id":"root","state":"pushed_back","title":"Example"}
            })),
            "/rest/v1/items/root" => ok(json!({"id":"root","push_back_count":2})),
            "/rest/v1/orders/order/asks?state=open&addressed_to=me&limit=100"
            | "/rest/v1/revisions/rev/stations?limit=100"
            | "/rest/v1/approval-requests?work_order_id=order&limit=100" => ok(json!([])),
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
fn answers_the_displayed_approval_while_paused_or_blocked() {
    use std::{
        io::{BufRead, BufReader},
        sync::{atomic::AtomicUsize, mpsc},
        thread,
        time::Duration,
    };

    let phase = Arc::new(AtomicUsize::new(0));
    let server_phase = phase.clone();
    let url = server(move |method, uri, body| {
        let phase = server_phase.load(Ordering::Relaxed);
        let state = match phase {
            0 => "paused",
            3 => "accepted",
            _ => "in_work",
        };
        let mut root = json!({"id":"root","state":state,"title":"Example"});
        if matches!(phase, 1 | 2) {
            root["blockers"] = json!([{"id": "blk_01jd0000000000000000000000", "item_id": "root",
                "reason": "crashes", "detail": "Runner paused", "raised_by": "runtime",
                "raised_at": "2026-11-29T12:00:00Z", "cleared_at": null}]);
        }
        let row = |id| {
            json!({
                "id":id,"work_item_id":"root","station_name":"build","tool_name":"mcp__fixture__record","title":"Record",
                "arguments":serde_json::from_str::<Value>(
                r#"{"items":[{"label":"full nested argument","code":"\u009b","number":123456789012345678901}]}"#
            ).unwrap(),
                "offered_actions":["allow_once","reject"]
            })
        };
        match (method, uri) {
            ("GET", "/rest/v1/orders/order") => ok(json!({
                "id":"order","root_work_item_id":"root","revision_id":"rev","floor_id":"floor",
                "root_work_item": root
            })),
            ("GET", "/rest/v1/items/root") => ok(root),
            ("GET", "/rest/v1/orders/order/items?limit=100") => ok(json!([root])),
            ("GET", "/rest/v1/orders/order/runs?limit=100") => ok(json!([])),
            (
                "GET",
                "/rest/v1/orders/order/asks?state=open&addressed_to=me&limit=100"
                | "/rest/v1/orders/order/asks?state=open&limit=100"
                | "/rest/v1/revisions/rev/stations?limit=100"
                | "/rest/v1/floors?limit=100"
                | "/rest/v1/floors/floor/revisions?limit=100",
            ) => ok(json!([])),
            ("GET", path)
                if path.starts_with("/rest/v1/orders/order/history?")
                    || path.starts_with("/rest/v1/orders/order/approval-history?") =>
            {
                ok(json!([]))
            }
            ("GET", "/rest/v1/approval-requests?work_order_id=order&limit=100") => match phase {
                0 => json_response(
                    StatusCode::OK,
                    json!({
                        "data":[row("original")], "next_after":"original"
                    }),
                ),
                1 | 2 => ok(json!([row("replacement")])),
                _ => ok(json!([])),
            },
            ("GET", "/rest/v1/approval-requests?work_order_id=order&limit=100&after=original") => {
                ok(json!([row("replacement")]))
            }
            ("PUT", "/rest/v1/approval-requests/original/answer") => {
                let body: Value = serde_json::from_slice(body).unwrap();
                if phase == 0 {
                    assert_eq!(body, json!({"action":"allow_for_work_item"}));
                    json_response(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        json!({
                            "errors":{"action":["must be one of: allow_once, reject"]}
                        }),
                    )
                } else {
                    assert_eq!(body, json!({"action":"reject"}));
                    server_phase.store(2, Ordering::Relaxed);
                    json_response(
                        StatusCode::CONFLICT,
                        json!({
                            "errors":{"detail":"ApprovalRequest was already answered"}
                        }),
                    )
                }
            }
            ("PUT", "/rest/v1/approval-requests/replacement/answer") if phase == 2 => {
                assert_eq!(
                    serde_json::from_slice::<Value>(body).unwrap(),
                    json!({"action":"allow_once"})
                );
                server_phase.store(3, Ordering::Relaxed);
                ok(json!({"id":"replacement","state":"answered","action":"allow_once"}))
            }
            _ => panic!("unexpected {method} {uri}"),
        }
    });

    let show = matara(&url, &["show", "order"]).output().unwrap();
    assert!(show.status.success(), "{show:?}");
    let shown = String::from_utf8(show.stdout).unwrap();
    for phrase in [
        "Paused: the budget ran out · waiting for an approval",
        "paused, budget used up · waiting for an approval",
    ] {
        assert!(shown.contains(phrase), "missing {phrase:?} in {shown}");
    }

    let refused = matara(
        &url,
        &["answer-approval", "original", "allow_for_work_item"],
    )
    .output()
    .unwrap();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("must be one of: allow_once, reject")
    );

    let mut child = matara(&url, &["resume", "order"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let wait_for = |phrase: &str| {
        while !rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|e| panic!("did not see {phrase:?}: {e}"))
            .contains(phrase)
        {}
    };
    wait_for("State     paused · waiting for an approval");
    wait_for("[a1] ApprovalRequest original");
    writeln!(input, "a1").unwrap();
    wait_for("Enter one of: allow_once, reject");
    phase.store(1, Ordering::Relaxed);
    wait_for("State     waiting for an approval");
    wait_for("[a1] ApprovalRequest replacement");
    wait_for("The Work Order is blocked: its runner kept crashing (Runner paused)");
    let show = matara(&url, &["show", "order"]).output().unwrap();
    assert!(show.status.success(), "{show:?}");
    let shown = String::from_utf8(show.stdout).unwrap();
    assert!(shown.contains("State   Waiting for an approval"), "{shown}");
    assert!(
        shown.contains("blocked: its runner kept crashing (Runner paused)"),
        "{shown}"
    );
    writeln!(input, "reject").unwrap();
    wait_for("ApprovalRequest was already answered");
    wait_for("[a1] ApprovalRequest replacement");
    writeln!(input, "a1\nallow_once").unwrap();
    wait_for("Answered ApprovalRequest replacement with allow_once");
    wait_for("State     accepted");
    assert!(child.wait().unwrap().success());
}

#[test]
fn stops_at_an_open_root_blocker_with_its_setup_output_and_retry_command() {
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        match uri {
            "/rest/v1/orders/order" => ok(json!({
                "id":"order","root_work_item_id":"root","revision_id":"rev",
                "root_work_item":{"id":"root","state":"in_handoff","title":"Example"}
            })),
            "/rest/v1/items/root/run" => ok(json!({
                "work_item_id":"root","number":1,"setup_output":"config missing"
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
            | "/rest/v1/revisions/rev/stations?limit=100"
            | "/rest/v1/approval-requests?work_order_id=order&limit=100" => ok(json!([])),
            _ => panic!("unexpected {uri}"),
        }
    });
    let output = matara(&url, &["resume", "order"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    for text in [
        "The Work Order is blocked: its agent gave up (setup failed (exit 17))",
        "Setup output:\n  config missing",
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
