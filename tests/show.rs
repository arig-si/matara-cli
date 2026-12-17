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

fn blocker(item_id: &str, reason: &str, detail: &str) -> Value {
    json!({"id": "blk_01jd0000000000000000000000", "item_id": item_id, "reason": reason,
        "detail": detail, "raised_by": "runtime", "raised_at": "2026-11-29T12:00:00Z",
        "cleared_at": null})
}

fn run(number: u32, value: &str, reason: Option<&str>, crashes: u32) -> Value {
    json!({"number": number, "session": null, "heard": null, "not_responding": null,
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
            (id @ ("blocked" | "private" | "normal"), "") => ok(json!({
                "id": id, "title": "Prepare tools", "state": "in_handoff", "root_item_id": "root",
                "blocked": id != "normal",
                "floor_id": "floor", "revision_id": "rev"
            })),
            (id @ ("blocked" | "private" | "normal"), "items?limit=100") => {
                let mut root = json!({"id": "root", "station_id": "build", "state": "in_handoff",
                    "title": "Prepare tools", "blockers": [], "run": null});
                if id != "normal" {
                    root["blockers"] =
                        json!([blocker("root", "gave_up", "setup failed (exit 17)")]);
                    if id == "blocked" {
                        root["setup_output"] = json!(TAIL);
                    }
                }
                ok(json!([root]))
            }
            _ if uri == "/rest/v1/revisions/rev/stations?limit=100" => {
                ok(json!([{"id": "build", "name": "build"}]))
            }
            _ if uri == "/rest/v1/orders?order=desc&limit=20" => ok(json!([
                {"id": "blocked", "title": "Prepare tools", "state": "in_handoff", "blocked": true},
                {"id": "normal", "title": "Normal order", "state": "in_handoff", "blocked": false},
                {"id": "finished", "title": "Finished order", "state": "accepted", "blocked": true}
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
    assert!(
        text.contains(
            "  build, “Prepare tools” is blocked: its agent gave up\n    Run: matara wo retry root\n"
        ),
        "{text}"
    );
    assert_eq!(text.matches("matara wo retry").count(), 1, "{text}");
    let watch = run(&["show", "blocked", "--watch", "-o", "text"]);
    assert!(watch.contains(&text), "{watch}");
    assert!(watch.contains("Stopped watching:"), "{watch}");

    for args in [
        ["show", "blocked", "-o", "json"].as_slice(),
        &["show", "blocked", "--watch", "-o", "json"],
    ] {
        let report: Value = serde_json::from_str(&run(args)).unwrap();
        assert_eq!(report["state"], "in_handoff");
        assert_eq!(report["status"], "blocked");
        assert_eq!(report["items"][0]["status"], "blocked");
        assert_eq!(report["trouble"][0]["setup_output"], TAIL);
        assert_eq!(report["settled"], true);
    }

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
fn shows_image_rejection_reasons_and_item_retry_commands_in_show_and_watch() {
    const REASON: &str = "The Station image cannot execute /bin/sh.";
    const CHILD_REASON: &str = "The Station image does not have Git.";
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        match uri {
            "/rest/v1/orders/order" => ok(json!({
                "id": "order", "root_item_id": "root", "title": "Prepare tools",
                "state": "in_work", "floor_id": "floor", "revision_id": "rev", "blocked": true
            })),
            "/rest/v1/orders/order/items?limit=100" => ok(json!([{
                "id": "root", "station_id": "build", "title": "Prepare tools", "state": "in_work",
                "blockers": [blocker("root", "image_incompatible", REASON)],
                "run": run(1, "image_incompatible", Some(REASON), 0)
            }, {
                "id": "child", "parent_id": "root", "station_id": "build",
                "title": "Build with custom tools", "state": "in_work",
                "blockers": [blocker("child", "image_incompatible", CHILD_REASON)],
                "run": null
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
            .filter_map(|line| line.strip_prefix("Run: "))
            .collect();
        assert_eq!(commands, ["matara wo retry root", "matara wo retry child"]);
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
    assert_eq!(
        report["needs_you"][1],
        json!({
            "kind": "blocker",
            "what": "build, “Build with custom tools” is blocked: its Station image is incompatible",
            "text": "Fix the image before retrying.",
            "command": "matara wo retry child"
        })
    );
}

#[test]
fn stops_at_a_blocked_child_and_drops_what_an_older_run_reported() {
    let url = server(|method, uri, _| {
        assert_eq!(method, "GET");
        match uri {
            "/rest/v1/orders/order" => ok(json!({
                "id": "order", "root_item_id": "root", "title": "Example", "state": "in_work",
                "floor_id": "floor", "revision_id": "rev", "blocked": false
            })),
            "/rest/v1/orders/order/items?limit=100" => ok(json!([
                {"id": "root", "station_id": "build", "title": "Example", "state": "in_work",
                    "blockers": [], "run": run(2, "crashed", Some("exit 1"), 1)},
                {"id": "child", "parent_id": "root", "station_id": "build",
                    "title": "Implement it", "state": "in_work",
                    "blockers": [blocker("child", "crashes", "crashed 3 times"),
                        blocker("child", "gave_up", "stuck")],
                    "run": run(1, "crashed", Some("exit 1"), 3)}
            ])),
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
    let output = matara(&url, &["show", "order", "--watch", "-o", "json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["settled"], true);
    assert_eq!(
        report["needs_you"],
        json!([{
            "kind": "blocker",
            "what": "build, “Implement it” is blocked: its runner kept crashing, and its agent gave up",
            "text": null,
            "command": "matara wo retry child"
        }])
    );
    let trouble = report["trouble"].as_array().unwrap();
    assert_eq!(trouble.len(), 2, "{report}");
    assert!(
        trouble
            .iter()
            .all(|t| t["what"].as_str().unwrap().starts_with("blocked: ")),
        "{report}"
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
                "spent_nano":2_500_000_000i64,"submitted_by":{"kind":"user","id":"owner"}
            })),
            "/rest/v1/orders/order/items?limit=100" => ok(json!([
                {"id":"root","station_id":"plan","state":"in_work","title":"Example","commitment":"A plan",
                 "blockers":[],"run":null},
                {"id":"child","parent_id":"root","station_id":"build","state":"in_work","title":"Implement it",
                 "blockers":[],"run":{"number":1,"session":null,"heard":null,"silences":1,
                    "parked_since":null,
                    "state":{"value":"crashed","run":1,"crashes":2,"reason":null,
                        "waiting_for":null,"since":"2026-11-29T12:00:00Z"},
                    "not_responding":{"run":1,"since":"2026-11-29T12:00:00Z","heard_at":null}}}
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
            "/rest/v1/orders/order/history?order=desc&limit=50" => ok(json!([
                {"kind":"ask_closed","work_item_id":"root","at":"2026-11-29T12:06:00Z",
                 "actor":{"name":"Matara"},"detail":{"ask_id":"other","reason":"accepted"}},
                {"kind":"ask_answered","work_item_id":"root","at":"2026-11-29T12:05:00Z",
                 "actor":{"name":"owner@example.com"},"answer":"Configured port 42.","detail":{"ask_id":"earlier"}},
                {"kind":"ask_asked","work_item_id":"root","at":"2026-11-29T12:04:00Z",
                 "actor":{"name":"Planner"},"ask_text":"Use port 42.","detail":{"ask_id":"earlier"}},
                {"kind":"approval_request_closed","work_item_id":"child","at":"2026-11-29T12:03:00Z",
                 "actor":{"name":"build"},"detail":{"tool_name":"write_file","close_reason":"callback_lost"}},
                {"kind":"approval_request_answered","work_item_id":"child","at":"2026-11-29T12:02:00Z",
                 "actor":{"name":"owner@example.com"},"detail":{"tool_name":"read_file","action":"allow_for_work_item"}},
                {"kind":"approval_request_raised","work_item_id":"child","at":"2026-11-29T12:01:00Z",
                 "actor":{"name":"build"},"detail":{"tool_name":"read_file"}},
                {"kind":"committed","work_item_id":"root","at":"2026-11-29T12:00:00Z",
                 "actor":{"name":"Planner"},"from_state":"in_handoff","to_state":"in_work"}
            ])),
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
            "owner@example.com answered an Ask: Configured port 42.",
            "Planner made an Ask about “Example”: Use port 42.",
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
