mod fixture {
    include!("create/fixture.rs");
}

use axum::http::StatusCode;
use fixture::{json_response, matara, ok, server};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[test]
fn watches_the_tree_until_a_question_is_addressed_to_the_caller() {
    let polls = Arc::new(AtomicUsize::new(0));
    let count = polls.clone();
    let url = server(move |method, uri, _| {
        assert_eq!(method, "GET");
        match uri {
            "/rest/v1/orders/order" => ok(json!({
                "id":"order","title":"Example","state":"in_work","root_item_id":"root",
                "floor_id":"floor","revision_id":"rev","budget_nano":10_000_000_000i64,
                "spent_nano":2_500_000_000i64,"submitted_by":{"kind":"person","id":"owner"}
            })),
            "/rest/v1/orders/order/items?limit=100" => ok(json!([
                {"id":"root","station_id":"plan","state":"in_work","title":"Example","commitment":"A plan"},
                {"id":"child","parent_id":"root","station_id":"build","state":"in_work","title":"Implement it",
                 "actual":{"value":"crashed","crashes":2},"not_responding":{"since":"2026-11-29T12:00:00Z"}}
            ])),
            "/rest/v1/revisions/rev/stations?limit=100" => {
                ok(json!([{"id":"plan","name":"planner"},{"id":"build","name":"build"}]))
            }
            "/rest/v1/floors?limit=100" => ok(json!([{"id":"floor","name":"product"}])),
            "/rest/v1/floors/floor/revisions?limit=100" => ok(json!([{"id":"rev","number":7}])),
            "/rest/v1/orders/order/questions?state=open&limit=100" => ok(json!([
                {"id":"internal","item_id":"child","asking_station_id":"build",
                 "asked_to":{"kind":"station","id":"plan"},"wait":true,"text":"Which branch?"}
            ])),
            "/rest/v1/orders/order/questions?state=open&addressed_to=me&limit=100" => {
                ok(if count.fetch_add(1, Ordering::Relaxed) == 0 {
                    json!([])
                } else {
                    json!([{"id":"q","item_id":"root","asking_station_id":"plan",
                        "asked_to":{"kind":"user","id":"owner"},"wait":true,"text":"Which port?"}])
                })
            }
            "/rest/v1/approval-requests?work_order_id=order&limit=100" => ok(json!([])),
            path if path.starts_with("/rest/v1/orders/order/history?order=desc&limit=8&kind=") => {
                let kinds = path.split_once("&kind=").unwrap().1;
                for kind in [
                    "approval_request_raised",
                    "approval_request_answered",
                    "approval_request_closed",
                ] {
                    assert!(kinds.split(',').any(|requested| requested == kind));
                }
                ok(json!([
                    {"kind":"approval_request_closed","work_item_id":"child","at":"2026-11-29T12:03:00Z",
                     "actor":{"name":"build"},"detail":{"tool_name":"write_file","close_reason":"callback_lost"}},
                    {"kind":"approval_request_answered","work_item_id":"child","at":"2026-11-29T12:02:00Z",
                     "actor":{"name":"owner@example.com"},"detail":{"tool_name":"read_file","action":"allow_for_work_item"}},
                    {"kind":"approval_request_raised","work_item_id":"child","at":"2026-11-29T12:01:00Z",
                     "actor":{"name":"build"},"detail":{"tool_name":"read_file"}},
                    {"kind":"committed","work_item_id":"root","at":"2026-11-29T12:00:00Z",
                     "actor":{"name":"Planner"},"from_state":"in_handoff","to_state":"in_work"}
                ]))
            }
            _ => panic!("unexpected {uri}"),
        }
    });
    let output = matara(&url, &["show", "order", "--watch", "-o", "json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Value> = out
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(polls.load(Ordering::Relaxed), 2);
    assert_eq!(rows[0]["settled"], false);
    assert_eq!(rows[0]["needs_you"], json!([]));
    assert_eq!(rows[0]["status"], "waiting for an answer");
    assert_eq!(rows[1]["settled"], true);
    assert_eq!(rows[1]["commitment"], "A plan");
    assert_eq!(rows[1]["items"][1]["depth"], 1);
    assert_eq!(rows[1]["items"][1]["station"], "build");
    assert_eq!(rows[1]["needs_you"][0]["text"], "Which port?");
    assert_eq!(rows[1]["percent_spent"], 25);
    assert_eq!(rows[1]["trouble"].as_array().unwrap().len(), 2);
    let sentences: Vec<_> = rows[1]["recent"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["sentence"].as_str().unwrap())
        .collect();
    assert_eq!(
        sentences,
        [
            "build closed an approval request for “Implement it” · write_file · callback lost.",
            "owner@example.com answered an approval request for “Implement it” · read_file · Allow for this Work Item.",
            "build requested approval for “Implement it” · read_file.",
            "Planner took on “Example”.",
        ]
    );
}

#[test]
fn lists_a_floor_newest_first_and_follows_native_pages() {
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        let row = |id| json!({"id":id,"title":"Example","state":"in_work","floor_id":"floor"});
        match uri {
            "/rest/v1/floors?limit=100" => ok(json!([{"id":"floor","name":"product"}])),
            "/rest/v1/orders?order=desc&floor_id=floor&limit=100" => json_response(
                StatusCode::OK,
                json!({
                    "data":[row("new")], "next_after":"new"
                }),
            ),
            "/rest/v1/orders?order=desc&floor_id=floor&limit=100&after=new" => {
                ok(json!([row("old")]))
            }
            _ => panic!("unexpected {uri}"),
        }
    });
    let output = matara(&url, &["list", "--floor", "product", "--all", "-o", "json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let out: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(out["work_orders"][0]["id"], "new");
    assert_eq!(out["work_orders"][1]["id"], "old");
    assert_eq!(out["more"], false);
}
