mod fixture {
    include!("create/fixture.rs");
}

use axum::http::StatusCode;
use fixture::{json_response, matara, ok, server};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

#[test]
fn sends_root_actions_even_when_the_snapshot_has_a_different_state() {
    let url = server(|method, uri, body| match (method, uri) {
        ("GET", "/rest/v1/orders/order") => ok(json!({
            "id":"order","root_work_item_id":"root",
            "root_work_item":{"id":"root","title":"Example","state":"in_work",
                "budget_nano":1_000_000_000,"spent_nano":0}
        })),
        ("GET", "/rest/v1/items/root") => ok(json!({"id":"root","state":"in_work","attempt":1})),
        ("POST", path) => {
            let body = serde_json::from_slice::<Value>(body).unwrap();
            match path {
                "/rest/v1/items/root/accept" => {
                    assert_eq!(body, json!({}));
                    ok(json!({"id":"root","state":"accepted"}))
                }
                "/rest/v1/items/root/reject" => {
                    assert_eq!(body, json!({"reason":"Please fix it.\n"}));
                    json_response(
                        StatusCode::CONFLICT,
                        json!({"errors":{"detail":"State conflict"}}),
                    )
                }
                "/rest/v1/items/root/amend" => {
                    assert_eq!(
                        body,
                        json!({"reply":"Use 42.","title":"New Title","request":"Please fix it.\n"})
                    );
                    ok(json!({"id":"root","state":"in_handoff"}))
                }
                "/rest/v1/items/root/cancel" => {
                    assert_eq!(body, json!({"reason":"No longer needed"}));
                    ok(json!({"id":"root","state":"cancelled"}))
                }
                _ => panic!("unexpected {method} {path}"),
            }
        }
        _ => panic!("unexpected {method} {uri}"),
    });
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("reason.md");
    fs::write(&file, "Please fix it.\n").unwrap();
    let file = file.to_str().unwrap();
    for (args, state) in [
        (vec!["accept", "order", "--yes"], "accepted"),
        (
            vec![
                "amend",
                "order",
                "--reply",
                "Use 42.",
                "--title",
                "New Title",
                "--request-file",
                file,
                "--yes",
            ],
            "in_handoff",
        ),
        (
            vec!["cancel", "order", "--reason", "No longer needed", "--yes"],
            "cancelled",
        ),
    ] {
        let out = matara(&url, &args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["state"],
            state
        );
    }
    let rejected = matara(&url, &["reject", "order", "--reason-file", file, "--yes"])
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("State conflict"));
}

fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn downloads_and_clones_a_returned_bundle_for_the_selected_round() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("origin");
    fs::create_dir(&source).unwrap();
    git(&source, &["init", "-b", "main"]);
    fs::write(source.join("README.md"), "Delivered.\n").unwrap();
    git(&source, &["add", "README.md"]);
    git(
        &source,
        &[
            "-c",
            "user.email=test@example.com",
            "-c",
            "user.name=Test",
            "commit",
            "-m",
            "Result",
        ],
    );
    git(&source, &["bundle", "create", "app.bundle", "HEAD", "main"]);
    let bundle = fs::read(source.join("app.bundle")).unwrap();
    let digest: String = Sha256::digest(&bundle)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    let url = server(move |method, uri, _| {
        assert_eq!(method, "GET");
        match uri {
            "/rest/v1/orders/order" => ok(json!({"root_work_item_id":"root","floor_id":"floor",
                    "root_work_item":{"state":"in_review"}})),
            "/rest/v1/orders/order/history?kind=returned&limit=100" => ok(json!([
                {"work_item_id":"root","attempt":1,"result":"First delivery.","detail":{"attachments":[
                    {"label":"app.bundle","file":{"sha256":digest}}, {"label":"docs","url":"https://example.com/"}
                ]}},
                {"work_item_id":"root","attempt":2,"result":"Second delivery.","detail":{}},
                {"work_item_id":"child","attempt":1,"result":"Ignore child delivery.","detail":{}}
            ])),
            path if path == format!("/rest/v1/floors/floor/files/{digest}") => {
                (StatusCode::OK, bundle.clone().into())
            }
            _ => panic!("unexpected {uri}"),
        }
    });
    let out = dir.path().join("result");
    let output = matara(
        &url,
        &[
            "download",
            "order",
            "--round",
            "1",
            "--out",
            out.to_str().unwrap(),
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
    assert_eq!(result["message"], "First delivery.");
    assert_eq!(result["links"][0]["url"], "https://example.com/");
    assert!(out.join("app.bundle").is_file());
    assert_eq!(
        fs::read_to_string(out.join("app/README.md")).unwrap(),
        "Delivered.\n"
    );
}
