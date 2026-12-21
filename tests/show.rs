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

fn run(item: &str, number: u32, value: &str, reason: Option<&str>, crashes: u32) -> Value {
    json!({"work_item_id": item, "number": number, "session": null, "heard": null, "not_responding": null,
        "silences": 0, "parked_since": null,
        "state": {"value": value, "run": 1, "since": "2026-11-29T12:00:00Z", "reason": reason,
            "waiting_for": null, "crashes": crashes}})
}

#[test]
fn shows_a_setup_failure_as_blocked_with_its_exact_authorized_tail() {
    const TAIL: &str = "preparing tools\n\n  config missing\t☃\n";
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        let path = uri.strip_prefix("/rest/v1/orders/").unwrap_or(uri);
        match path.split_once('/').unwrap_or((path, "")) {
            (id @ ("blocked" | "private" | "normal"), "") => {
                let mut root = json!({"id": "root", "station_id": "build", "state": "in_handoff",
                    "title": "Prepare tools", "blockers": []});
                if id != "normal" {
                    root["blockers"] =
                        json!([blocker("root", "gave_up", "setup failed (exit 17)")]);
                }
                ok(json!({
                    "id": id, "root_work_item_id": "root", "root_work_item": root,
                    "floor_id": "floor", "revision_id": "rev"
                }))
            }
            (id @ ("blocked" | "private" | "normal"), "items?limit=100") => {
                let mut root = json!({"id": "root", "station_id": "build", "state": "in_handoff",
                    "title": "Prepare tools", "blockers": []});
                if id != "normal" {
                    root["blockers"] =
                        json!([blocker("root", "gave_up", "setup failed (exit 17)")]);
                }
                ok(json!([root]))
            }
            (id @ ("blocked" | "private" | "normal"), "runs?limit=100") => {
                if id == "blocked" {
                    let mut run = run("root", 1, "running", None, 0);
                    run["setup_output"] = json!(TAIL);
                    ok(json!([run]))
                } else {
                    ok(json!([]))
                }
            }
            _ if uri == "/rest/v1/revisions/rev/stations?limit=100" => {
                ok(json!([{"id": "build", "name": "build"}]))
            }
            _ if uri == "/rest/v1/orders?order=desc&limit=20" => ok(json!([
                {"id": "blocked", "root_work_item": {"title": "Prepare tools", "state": "in_handoff",
                    "blockers": [blocker("root", "gave_up", "")]}},
                {"id": "normal", "root_work_item": {"title": "Normal order", "state": "in_handoff",
                    "blockers": []}},
                {"id": "finished", "root_work_item": {"title": "Finished order", "state": "accepted",
                    "blockers": [blocker("root", "gave_up", "")]}}
            ])),
            _ if uri.contains("/floors?")
                || uri.contains("/revisions?")
                || uri.contains("/asks?")
                || uri.contains("/approval-requests?")
                || uri.contains("/history?")
                || uri.contains("/approval-history?") =>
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
    assert!(
        text.contains("    Setup output:\n    preparing tools\n    \n      config missing\t☃\n"),
        "{text}"
    );
    assert!(!text.contains("starting"), "{text}");
    let report: Value = serde_json::from_str(&run(&["show", "blocked", "-o", "json"])).unwrap();
    assert_eq!(report["state"], "in_handoff");
    assert_eq!(report["status"], "blocked");
    assert_eq!(report["items"][0]["status"], "blocked");
    assert_eq!(report["trouble"][0]["setup_output"], TAIL);
    assert_eq!(report["settled"], false);

    let private: Value = serde_json::from_str(&run(&["show", "private", "-o", "json"])).unwrap();
    assert_eq!(private["status"], "blocked");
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
    assert_eq!(states, ["blocked", "starting", "done"], "{list}");
    let list: Value = serde_json::from_str(&run(&["list", "-o", "json"])).unwrap();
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
                    "blockers": [blocker("root", "image_incompatible", REASON)]}
            })),
            "/rest/v1/orders/order/runs?limit=100" => ok(json!([run(
                "root",
                1,
                "image_incompatible",
                Some(REASON),
                0
            )])),
            "/rest/v1/orders/order/items?limit=100" => ok(json!([{
                "id": "root", "station_id": "build", "title": "Prepare tools", "state": "in_work",
                "blockers": [blocker("root", "image_incompatible", REASON)]
            }, {
                "id": "child", "parent_id": "root", "station_id": "build",
                "title": "Build with custom tools", "state": "in_work",
                "blockers": [blocker("child", "image_incompatible", CHILD_REASON)]
            }])),
            "/rest/v1/revisions/rev/stations?limit=100" => {
                ok(json!([{"id": "build", "name": "build"}]))
            }
            _ if uri.contains("/floors?")
                || uri.contains("/revisions?")
                || uri.contains("/asks?")
                || uri.contains("/approval-requests?")
                || uri.contains("/history?")
                || uri.contains("/approval-history?") =>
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
                 "blockers":[]},
                {"id":"child","parent_id":"root","station_id":"build","state":"in_work","title":"Implement it",
                 "blockers":[]}
            ])),
            "/rest/v1/orders/order/runs?limit=100" => ok(json!([
                {"work_item_id":"child","number":1,"session":null,"heard":null,"silences":1,
                 "parked_since":null,
                 "state":{"value":"crashed","run":1,"crashes":2,"reason":null,
                    "waiting_for":null,"since":"2026-11-29T12:00:00Z"},
                 "not_responding":{"run":1,"since":"2026-11-29T12:00:00Z","heard_at":null}}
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
            "/rest/v1/approval-requests?work_order_id=order&limit=100" => ok(json!([])),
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
            "/rest/v1/orders/order/approval-history?order=desc&limit=50" => ok(json!([
                {"seq":3,"kind":"approval_request_closed","work_item_id":"child","at":"2026-11-29T12:03:00Z",
                 "actor":{"kind":"system","id":null},"detail":{"tool_name":"write_file","close_reason":"callback_lost"}},
                {"seq":2,"kind":"approval_request_answered","work_item_id":"child","at":"2026-11-29T12:02:00Z",
                 "actor":{"kind":"user","id":"owner"},"detail":{"tool_name":"read_file","action":"allow_for_work_item"}},
                {"seq":1,"kind":"approval_request_raised","work_item_id":"child","at":"2026-11-29T12:01:00Z",
                 "actor":{"kind":"station","id":"build"},"detail":{"tool_name":"read_file"}}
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
    assert_eq!(report["percent_spent"], 25);
    assert_eq!(report["trouble"].as_array().unwrap().len(), 2);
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
            "Matara closed an approval request for “Implement it” · write_file · callback lost.",
            "owner@example.com answered an approval request for “Implement it” · read_file · Allow for this Work Item.",
            "build requested approval for “Implement it” · read_file.",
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
                "root_work_item":{"title":"Example","state":"in_work","blockers":[]}})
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
