mod fixture {
    include!("create/fixture.rs");
}

use axum::http::StatusCode;
use fixture::{json_response, matara, ok, server};
use serde_json::{Value, json};

fn blocker(item_id: &str, reason: &str, detail: &str) -> Value {
    json!({"id": "blk_01jd0000000000000000000000", "item_id": item_id, "reason": reason,
        "detail": detail, "raised_by": "runtime", "raised_at": "2026-11-29T12:00:00Z",
        "cleared_at": null})
}

#[test]
fn shows_a_setup_failure_as_blocked() {
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        let path = uri.strip_prefix("/rest/v1/orders/").unwrap_or(uri);
        match path.split_once('/').unwrap_or((path, "")) {
            (id @ ("blocked" | "normal"), "") => {
                let mut root = json!({"id": "root", "station_id": "build", "state": "in_handoff",
                    "title": "Prepare tools", "budget_nano": 1_000_000_000, "spent_nano": 0, "blockers": []});
                if id != "normal" {
                    root["blockers"] =
                        json!([blocker("root", "gave_up", "setup failed (exit 17)")]);
                }
                ok(json!({
                    "id": id, "root_work_item_id": "root", "root_work_item": root,
                    "floor_id": "floor", "revision_id": "rev"
                }))
            }
            (id @ ("blocked" | "normal"), "items?limit=100") => {
                let mut root = json!({"id": "root", "station_id": "build", "state": "in_handoff",
                    "title": "Prepare tools", "own_spend_nano": 0, "blockers": []});
                if id != "normal" {
                    root["blockers"] =
                        json!([blocker("root", "gave_up", "setup failed (exit 17)")]);
                }
                ok(json!([root]))
            }
            _ if uri == "/rest/v1/revisions/rev/stations?limit=100" => {
                ok(json!([{"id": "build", "name": "build"}]))
            }
            _ if uri == "/rest/v1/orders?order=desc&limit=20" => ok(json!([
                {"id": "blocked", "root_work_item": {"title": "Prepare tools", "state": "in_handoff",
                    "budget_nano": 1_000_000_000, "spent_nano": 0, "blockers": [blocker("root", "gave_up", "")]}},
                {"id": "normal", "root_work_item": {"title": "Normal order", "state": "in_handoff",
                    "budget_nano": 1_000_000_000, "spent_nano": 0, "blockers": []}},
                {"id": "finished", "root_work_item": {"title": "Finished order", "state": "accepted",
                    "budget_nano": 1_000_000_000, "spent_nano": 0, "blockers": [blocker("root", "gave_up", "")]}}
            ])),
            _ if uri.contains("/floors?")
                || uri.contains("/revisions?")
                || uri.contains("/asks?")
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

    let text = run(&["show", "blocked", "-o", "text"]);
    assert!(text.contains("State   Blocked\n"), "{text}");
    assert!(text.contains("Prepare tools  blocked · $0.00\n"), "{text}");
    assert!(
        text.contains("blocked: its agent gave up (setup failed (exit 17))"),
        "{text}"
    );
    let report: Value = serde_json::from_str(&run(&["show", "blocked", "-o", "json"])).unwrap();
    assert_eq!(report["state"], "in_handoff");
    assert_eq!(report["status"], "blocked");
    assert_eq!(report["items"][0]["status"], "blocked");
    assert_eq!(report["settled"], false);

    let normal: Value = serde_json::from_str(&run(&["show", "normal", "-o", "json"])).unwrap();
    assert_eq!(normal["state"], "in_handoff");
    assert_eq!(normal["status"], "the Floor is reading the request");
    assert_eq!(normal["trouble"], json!([]));

    let list = run(&["list", "-o", "text"]);
    let states: Vec<_> = list
        .lines()
        .map(|line| line.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(states, ["blocked", "starting", "done"], "{list}");
    let list: Value = serde_json::from_str(&run(&["list", "-o", "json"])).unwrap();
    assert_eq!(list["work_orders"][0]["spent_nano"], 0);
    assert_eq!(list["work_orders"][0]["state"], "blocked");
    assert_eq!(list["work_orders"][1]["state"], "in_handoff");
    assert_eq!(list["work_orders"][2]["state"], "accepted");
}

#[test]
fn shows_image_rejection_reasons_of_each_item() {
    const REASON: &str = "The Station image cannot execute /bin/sh.";
    const CHILD_REASON: &str = "The Station image does not have Git.";
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        match uri {
            "/rest/v1/orders/order" => ok(json!({
                "id": "order", "root_work_item_id": "root", "floor_id": "floor", "revision_id": "rev",
                "root_work_item": {"id": "root", "title": "Prepare tools", "state": "in_work",
                    "budget_nano": 1_000_000_000, "spent_nano": 0, "blockers": [blocker("root", "image_incompatible", REASON)]}
            })),
            "/rest/v1/orders/order/items?limit=100" => ok(json!([{
                "id": "root", "station_id": "build", "title": "Prepare tools", "state": "in_work",
                "own_spend_nano": 0, "blockers": [blocker("root", "image_incompatible", REASON)]
            }, {
                "id": "child", "parent_id": "root", "station_id": "build",
                "title": "Build with custom tools", "state": "in_work",
                "own_spend_nano": 0, "blockers": [blocker("child", "image_incompatible", CHILD_REASON)]
            }])),
            "/rest/v1/revisions/rev/stations?limit=100" => {
                ok(json!([{"id": "build", "name": "build"}]))
            }
            _ if uri.contains("/floors?")
                || uri.contains("/revisions?")
                || uri.contains("/asks?")
                || uri.contains("/history?") =>
            {
                ok(json!([]))
            }
            _ => panic!("unexpected {uri}"),
        }
    });

    {
        let output = matara(&url, &["show", "order", "-o", "text"])
            .output()
            .unwrap();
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
    }

    let output = matara(&url, &["show", "order", "-o", "json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let child = &report["trouble"][1];
    assert_eq!(child["item"], "Build with custom tools");
    let what = child["what"].as_str().unwrap();
    assert!(
        what.starts_with(&format!(
            "blocked: its Station image is incompatible ({CHILD_REASON}), since "
        )),
        "{what}"
    );
}

#[test]
fn shows_the_tree_and_the_latest_events() {
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        match uri {
            "/rest/v1/orders/order" => ok(json!({
                "id":"order","root_work_item_id":"root","floor_id":"floor","revision_id":"rev",
                "root_work_item":{"id":"root","title":"Example","state":"in_work","blockers":[],
                    "budget_nano":10_000_000_000i64,"spent_nano":2_500_000_000i64},
                "submitted_by":{"kind":"user","id":"owner"}
            })),
            "/rest/v1/orders/order/items?limit=100" => ok(json!([
                {"id":"root","station_id":"plan","state":"in_work","title":"Example","commitment":"A plan",
                 "own_spend_nano":0, "blockers":[]},
                {"id":"child","parent_id":"root","station_id":"build","state":"in_work","title":"Implement it",
                 "own_spend_nano":2_500_000_000i64, "blockers":[blocker("child", "agent_exited", "The agent exited.")]}
            ])),
            "/rest/v1/users/owner" => {
                ok(json!({"id":"owner","email":"owner@example.com","role":"owner"}))
            }
            "/rest/v1/revisions/rev/stations?limit=100" => {
                ok(json!([{"id":"plan","name":"planner"},{"id":"build","name":"build"}]))
            }
            "/rest/v1/floors?limit=100" => ok(json!([{"id":"floor","name":"product"}])),
            "/rest/v1/floors/floor/revisions?limit=100" => ok(json!([{"id":"rev","number":7}])),
            "/rest/v1/orders/order/asks?state=open&limit=100" => ok(json!([
                {"id":"internal","item_id":"child","asking_station_id":"build",
                 "asked_to":{"kind":"station","id":"plan"},"wait":true,"text":"Which branch?"}
            ])),
            "/rest/v1/orders/order/history?order=desc&limit=50" => ok(json!([
                {"seq":4,"kind":"ask_closed","work_item_id":"root","at":"2026-11-29T12:06:00Z",
                 "actor":{"kind":"system","id":null},"detail":{"ask_id":"other","reason":"accepted"}},
                {"seq":3,"kind":"ask_answered","work_item_id":"root","at":"2026-11-29T12:05:00Z",
                 "actor":{"kind":"user","id":"owner"},"answer":"Configured port 42.","detail":{"ask_id":"earlier"}},
                {"seq":2,"kind":"ask_asked","work_item_id":"root","at":"2026-11-29T12:04:00Z",
                 "actor":{"kind":"station","id":"plan"},"ask_text":"Use port 42.","detail":{"ask_id":"earlier"}},
                {"seq":1,"kind":"committed","work_item_id":"root","at":"2026-11-29T12:00:00Z",
                 "actor":{"kind":"station","id":"plan"},"from_state":"in_handoff","to_state":"in_work"}
            ])),
            _ => panic!("unexpected {uri}"),
        }
    });
    let output = matara(&url, &["show", "order", "-o", "json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["settled"], false);
    assert_eq!(report["status"], "waiting for an answer");
    assert_eq!(report["commitment"], "A plan");
    assert_eq!(report["items"][1]["depth"], 1);
    assert_eq!(report["items"][1]["station"], "build");
    assert_eq!(report["items"][1]["own_spend_nano"], 2_500_000_000i64);
    assert_eq!(report["percent_spent"], 25);
    assert_eq!(report["trouble"].as_array().unwrap().len(), 1);
    let sentences: Vec<_> = report["recent"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["sentence"].as_str().unwrap())
        .collect();
    assert_eq!(
        sentences,
        [
            "owner@example.com answered an Ask: Configured port 42.",
            "planner made an Ask about “Example”: Use port 42.",
            "planner took on “Example”.",
        ]
    );
}

#[test]
fn lists_a_floor_newest_first_and_follows_native_pages() {
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        let row = |id| {
            json!({"id":id,"floor_id":"floor",
                "root_work_item":{"title":"Example","state":"in_work","blockers":[],
                    "budget_nano":1_000_000_000,"spent_nano":0}})
        };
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

#[test]
fn reports_invalid_amounts_instead_of_showing_zero() {
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        match uri {
            "/rest/v1/orders?order=desc&limit=20" => ok(json!([{
                "root_work_item": {"budget_nano": 1.5, "spent_nano": 0}
            }])),
            "/rest/v1/orders/order" => ok(json!({
                "root_work_item_id": "root", "revision_id": "rev", "floor_id": "floor",
                "root_work_item": {"state": "accepted", "budget_nano": 1, "spent_nano": 0}
            })),
            "/rest/v1/orders/order/items?limit=100" => ok(json!([{"id": "root"}])),
            "/rest/v1/orders/bad" => ok(json!({
                "root_work_item_id": "root", "revision_id": "rev",
                "root_work_item": {"state": "in_review", "budget_nano": 1, "spent_nano": "0"}
            })),
            "/rest/v1/items/root" => ok(json!({"id": "root"})),
            _ => ok(json!([])),
        }
    });

    for (args, field) in [
        (vec!["show", "order"], "own_spend_nano"),
        (vec!["list"], "budget_nano"),
        (vec!["list", "-o", "json"], "budget_nano"),
        (vec!["resume", "bad"], "spent_nano"),
        (vec!["accept", "bad", "--yes"], "spent_nano"),
    ] {
        let out = matara(&url, &args).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?}");
        assert!(
            err.contains(field) && !err.contains("$0.00"),
            "{args:?}: {err}"
        );
        assert!(out.stdout.is_empty(), "{args:?}");
    }
}
