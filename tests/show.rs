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
fn shows_a_setup_failure_as_held_with_its_exact_authorized_tail() {
    const TAIL: &str = "preparing tools\n\n  config missing\t☃\n";
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        let path = uri.strip_prefix("/rest/v1/orders/").unwrap_or(uri);
        match path.split_once('/').unwrap_or((path, "")) {
            (id @ ("held" | "private" | "normal"), "") => ok(json!({
                "id": id, "title": "Prepare tools", "state": "in_handoff", "root_item_id": "root",
                "floor_id": "floor", "revision_id": "rev"
            })),
            (id @ ("held" | "private" | "normal"), "items?limit=100") => {
                let mut root = json!({"id": "root", "station_id": "build", "state": "in_handoff", "title": "Prepare tools"});
                if id != "normal" {
                    root["held_kind"] = json!("gave_up");
                    root["held_detail"] = json!("setup failed (exit 17)");
                    root["wanted"] = json!({"value": "idle", "reason": "held_gave_up", "detail": "setup failed (exit 17)"});
                    if id == "held" {
                        root["setup_output"] = json!(TAIL);
                    }
                } else {
                    root["wanted"] = json!({"value": "running"});
                }
                ok(json!([root]))
            }
            _ if uri == "/rest/v1/revisions/rev/stations?limit=100" => {
                ok(json!([{"id": "build", "name": "build"}]))
            }
            _ if uri == "/rest/v1/orders?order=desc&limit=20" => ok(json!([
                {"id": "held", "title": "Prepare tools", "state": "in_handoff", "held_kind": "gave_up"},
                {"id": "normal", "title": "Normal order", "state": "in_handoff", "held_kind": null},
                {"id": "finished", "title": "Finished order", "state": "accepted", "held_kind": "gave_up"}
            ])),
            _ if uri.contains("/floors?")
                || uri.contains("/revisions?")
                || uri.contains("/asks?")
                || uri.contains("/approval-requests?")
                || uri.contains("/history?") =>
            {
                ok(json!([]))
            }
            _ => panic!("unexpected {uri}"),
        }
    });
    let run = |args: &[&str]| {
        let output = matara(&url, args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };

    let text = run(&["show", "held", "-o", "text"]);
    assert!(text.contains("State   Held\n"), "{text}");
    assert!(text.contains("Prepare tools  held · $0.00\n"), "{text}");
    assert!(
        text.contains("held, nobody runs it: its agent gave up (setup failed (exit 17))"),
        "{text}"
    );
    assert!(
        text.contains("    Setup output:\n    preparing tools\n    \n      config missing\t☃\n"),
        "{text}"
    );
    assert!(!text.contains("starting"), "{text}");
    assert!(!text.contains("matara wo retry"), "{text}");
    let watch = run(&["show", "held", "--watch", "-o", "text"]);
    assert!(watch.contains(&text), "{watch}");
    assert!(watch.contains("Stopped watching:"), "{watch}");

    for args in [
        ["show", "held", "-o", "json"].as_slice(),
        &["show", "held", "--watch", "-o", "json"],
    ] {
        let report: Value = serde_json::from_str(&run(args)).unwrap();
        assert_eq!(report["state"], "in_handoff");
        assert_eq!(report["status"], "held");
        assert_eq!(report["items"][0]["status"], "held");
        assert_eq!(report["trouble"][0]["setup_output"], TAIL);
        assert_eq!(report["settled"], true);
    }

    let private: Value = serde_json::from_str(&run(&["show", "private", "-o", "json"])).unwrap();
    assert_eq!(private["status"], "held");
    assert!(private["trouble"][0].get("setup_output").is_none());
    let normal: Value = serde_json::from_str(&run(&["show", "normal", "-o", "json"])).unwrap();
    assert_eq!(normal["state"], "in_handoff");
    assert_eq!(normal["status"], "the Floor is reading the request");
    assert_eq!(
        normal["items"][0]["activity"],
        "starting: no runner has reported yet"
    );
    assert_eq!(normal["trouble"], json!([]));

    let list = run(&["list", "-o", "text"]);
    let states: Vec<_> = list
        .lines()
        .map(|line| line.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(states, ["held", "starting", "done"], "{list}");
    let list: Value = serde_json::from_str(&run(&["list", "-o", "json"])).unwrap();
    assert_eq!(list["work_orders"][0]["state"], "held");
    assert_eq!(list["work_orders"][1]["state"], "in_handoff");
    assert_eq!(list["work_orders"][2]["state"], "accepted");
}

#[test]
fn shows_image_rejection_reasons_and_item_retry_commands_in_show_and_watch() {
    const REASON: &str = "The Station image cannot execute /bin/sh.";
    const CHILD_REASON: &str = "The Station image does not have Git.";
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        match uri {
            "/rest/v1/orders/order" => ok(json!({
                "id": "order", "root_item_id": "root", "title": "Prepare tools",
                "state": "in_work", "floor_id": "floor", "revision_id": "rev"
            })),
            "/rest/v1/orders/order/items?limit=100" => ok(json!([{
                "id": "root", "station_id": "build", "title": "Prepare tools", "state": "in_work",
                "held_kind": "image_incompatible", "held_detail": REASON,
                "wanted": {"value": "idle", "reason": "held_image_incompatible", "detail": REASON},
                "actual": {"value": "image_incompatible", "run": 1, "reason": REASON, "crashes": 0}
            }, {
                "id": "child", "parent_id": "root", "station_id": "build",
                "title": "Build with custom tools", "state": "in_work",
                "held_kind": "image_incompatible", "held_detail": CHILD_REASON,
                "wanted": {"value": "idle", "reason": "held_image_incompatible", "detail": CHILD_REASON}
            }])),
            "/rest/v1/revisions/rev/stations?limit=100" => {
                ok(json!([{"id": "build", "name": "build"}]))
            }
            _ if uri.contains("/floors?")
                || uri.contains("/revisions?")
                || uri.contains("/asks?")
                || uri.contains("/approval-requests?")
                || uri.contains("/history?") =>
            {
                ok(json!([]))
            }
            _ => panic!("unexpected {uri}"),
        }
    });

    for args in [
        ["show", "order", "-o", "text"].as_slice(),
        &["show", "order", "--watch", "-o", "text"],
    ] {
        let output = matara(&url, args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("State   Being worked on\n"), "{text}");
        assert!(
            text.contains(&format!("its Station image is incompatible ({REASON})")),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "its Station image is incompatible ({CHILD_REASON})"
            )),
            "{text}"
        );
        let commands: Vec<_> = text
            .lines()
            .map(str::trim)
            .filter(|line| line.starts_with("matara wo retry "))
            .collect();
        assert_eq!(commands, ["matara wo retry root", "matara wo retry child"]);
    }

    let output = matara(&url, &["show", "order", "-o", "json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let child = &report["trouble"][1];
    assert_eq!(
        *child,
        json!({
            "item": "Build with custom tools",
            "station": "build",
            "what": format!("held, nobody runs it: its Station image is incompatible ({CHILD_REASON}). An explicit retry, amend, reject or cancel by the Station that ordered it clears the hold; the Floor Manager does that, or the API.")
        })
    );
}

#[test]
fn watches_the_tree_until_an_ask_is_addressed_to_the_caller() {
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
            "/rest/v1/orders/order/asks?state=open&limit=100" => ok(json!([
                {"id":"internal","item_id":"child","asking_station_id":"build",
                 "asked_to":{"kind":"station","id":"plan"},"wait":true,"text":"Which branch?"}
            ])),
            "/rest/v1/orders/order/asks?state=open&addressed_to=me&limit=100" => {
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
                    "ask_asked",
                    "ask_answered",
                    "ask_closed",
                    "approval_request_raised",
                    "approval_request_answered",
                    "approval_request_closed",
                ] {
                    assert!(kinds.split(',').any(|requested| requested == kind));
                }
                ok(json!([
                    {"kind":"ask_closed","work_item_id":"root","at":"2026-11-29T12:06:00Z",
                     "actor":{"name":"Planner"},"detail":{"ask_id":"closed"}},
                    {"kind":"ask_answered","work_item_id":"root","at":"2026-11-29T12:05:00Z",
                     "actor":{"name":"Planner"},"detail":{"ask_id":"answered","answer":"Will do."}},
                    {"kind":"ask_asked","work_item_id":"root","at":"2026-11-29T12:04:00Z",
                     "actor":{"name":"Owner"},"detail":{"ask_id":"answered","text":"Use port 42."}},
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
    assert_eq!(rows[1]["needs_you"][0]["kind"], "ask");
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
            "Planner closed an Ask for “Example”.",
            "Planner answered an Ask: Will do.",
            "Owner sent an Ask about “Example”: Use port 42.",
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
