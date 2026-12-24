//! Saved targets: which Matara and token a command uses.

use std::{
    path::Path,
    process::{Command, Output},
    sync::{Arc, Mutex},
};

use axum::{Json, Router};
use serde_json::json;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn config_with(home: &Path, text: &str) {
    let path = home.join(".config/matara/config.yaml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn start_counting_matara() -> (String, Arc<Mutex<Vec<String>>>) {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let port = free_port();
    let app = Router::new().fallback({
        let seen = Arc::clone(&seen);
        move |headers: axum::http::HeaderMap| async move {
            let auth = headers
                .get("authorization")
                .and_then(|h| h.to_str().ok())
                .unwrap_or("")
                .to_owned();
            seen.lock().unwrap().push(auth);
            Json(json!({"data": [], "next_after": null}))
        }
    });
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(async move {
                let l = tokio::net::TcpListener::bind(("127.0.0.1", port))
                    .await
                    .unwrap();
                axum::serve(l, app).await.unwrap();
            });
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    (format!("http://127.0.0.1:{port}"), seen)
}

#[test]
fn a_saved_token_is_never_sent_to_another_address() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    other.set_nonblocking(true).unwrap();
    let url = format!("http://127.0.0.1:{}", other.local_addr().unwrap().port());
    config_with(
        &home,
        "current: a\ntargets:\n  a:\n    url: http://localhost:1\n    token_file: token\n",
    );
    std::fs::write(home.join(".config/matara/token"), "mtr_secret\n").unwrap();

    let o = Command::new(env!("CARGO_BIN_EXE_matara"))
        .args(["wo", "resume", "x", "--url", &url])
        .env("HOME", &home)
        .env_remove("MATARA_TOKEN")
        .env_remove("MATARA_URL")
        .env_remove("MATARA_CONFIG")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap();
    assert!(
        !o.status.success() && text(&o).contains("no access token for"),
        "{}",
        text(&o)
    );
    assert!(
        other.accept().is_err(),
        "something connected to the other address"
    );

    // `matara use` switches only to a saved target.
    let switch = |to: &str| {
        Command::new(env!("CARGO_BIN_EXE_matara"))
            .args(["use", to])
            .env("HOME", &home)
            .env_remove("MATARA_CONFIG")
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap()
    };
    assert!(!switch("elsewhere").status.success());
    assert!(switch("a").status.success());
}

#[test]
fn target_picks_a_saved_target_for_one_command() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let (a, seen_a) = start_counting_matara();
    let (b, seen_b) = start_counting_matara();
    config_with(
        &home,
        &format!(
            "current: a\ntargets:\n  a:\n    url: {a}\n    token_file: a-token\n  b:\n    url: {b}\n    token_file: b-token\n"
        ),
    );
    std::fs::write(home.join(".config/matara/a-token"), "mtr_a\n").unwrap();
    std::fs::write(home.join(".config/matara/b-token"), "mtr_b\n").unwrap();
    let config = std::fs::read_to_string(home.join(".config/matara/config.yaml")).unwrap();
    let run = |args: &[&str], target_env: Option<&str>| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_matara"));
        c.args(["wo", "list", "-o", "json"])
            .args(args)
            .env("HOME", &home)
            .env_remove("MATARA_URL")
            .env_remove("MATARA_TOKEN")
            .env_remove("MATARA_CONFIG")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("MATARA_TARGET")
            .env_remove("MATARA_FLOOR");
        if let Some(t) = target_env {
            c.env("MATARA_TARGET", t);
        }
        c.output().unwrap()
    };
    let count = |seen: &Arc<Mutex<Vec<String>>>, token: &str| {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|t| *t == &format!("Bearer {token}"))
            .count()
    };

    let o = run(&["--target", "b"], None);
    assert!(o.status.success(), "{}", text(&o));
    assert!(count(&seen_b, "mtr_b") > 0 && seen_a.lock().unwrap().is_empty());
    let o = run(&[], Some("b"));
    assert!(o.status.success(), "{}", text(&o));
    assert!(seen_a.lock().unwrap().is_empty());
    let o = run(&["--target", "a"], Some("b"));
    assert!(o.status.success(), "{}", text(&o));
    assert!(count(&seen_a, "mtr_a") > 0);
    let before = seen_a.lock().unwrap().len();
    let o = run(&["--url", &b], Some("a"));
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(seen_a.lock().unwrap().len(), before);

    let o = run(&["--target", "a", "--url", &b], None);
    assert!(
        !o.status.success() && text(&o).contains("not both"),
        "{}",
        text(&o)
    );
    let o = run(&["--target", "nope"], None);
    assert!(
        !o.status.success() && text(&o).contains("no target \"nope\""),
        "{}",
        text(&o)
    );
    assert_eq!(
        std::fs::read_to_string(home.join(".config/matara/config.yaml")).unwrap(),
        config
    );
}
