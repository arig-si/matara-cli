//! `matara docker` against a fake `docker` (a script on PATH) and a fake Matara.

use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::Mutex,
};

use axum::{Json, Router, http::StatusCode, routing::get};
use serde_json::json;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The fake Matara, listening on a free port a moment after this returns: `up` refuses a port that is taken, and
/// waits for Matara to answer.
fn start_matara() -> u16 {
    let port = free_port();
    let app = Router::new()
        .route("/favicon.ico", get(|| async { "ok" }))
        .route(
            "/rest/v1/floors",
            get(|headers: axum::http::HeaderMap| async move {
                match headers.get("authorization").and_then(|h| h.to_str().ok()) {
                    Some("Bearer mtr_owner_secret" | "Bearer mtr_runtime_secret") => (
                        StatusCode::OK,
                        Json(json!({"data": [], "next_after": null})),
                    ),
                    _ => (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"detail": "unauthorized"})),
                    ),
                }
            }),
        );
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            let l = tokio::net::TcpListener::bind(("127.0.0.1", port))
                .await
                .unwrap();
            axum::serve(l, app).await.unwrap();
        });
    });
    port
}

/// A Docker stub that records commands and returns release credentials.
fn fake_docker(dir: &Path) -> PathBuf {
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = format!(
        r#"#!/bin/sh
PATH=/usr/bin:/bin
echo "$@" >> "{d}/calls"
case "$*" in
  *" bin/first-owner "*) printf '%s\n' 'Email: owner@example.com' 'Password: web-password' 'Token: mtr_owner_secret' ;;
  *"bin/runtime-token "*) printf '%s\n' 'mtr_runtime_secret' ;;
  *" ps "*) echo '{{"Service":"matara","State":"running","Health":""}}'
            echo '{{"Service":"runner-build","State":"running","Health":""}}' ;;
  *" run "*) if [ -f "{d}/run-output" ]; then cat "{d}/run-output"; fi
             if [ -f "{d}/run-hangs" ]; then exec sleep 30; fi
             if [ -f "{d}/run-fails" ]; then echo "Error response from daemon: pull access denied for model-proxy" >&2; exit 1; fi ;;
esac
exit 0
"#,
        d = dir.display()
    );
    let path = bin.join("docker");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

fn matara(home: &Path, path: &Path, port: u16, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_matara"))
        .args(["docker"])
        .args(args)
        .args([
            "--port",
            &port.to_string(),
            "--proxy-port",
            &proxy_port(port).to_string(),
        ])
        .env("HOME", home)
        .env("PATH", path)
        .env_remove("MATARA_URL")
        .env_remove("MATARA_TOKEN")
        .env_remove("MATARA_CONFIG")
        .env_remove("XDG_CONFIG_HOME")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

/// A proxy port for each Matara port, the same one every time it is asked.
fn proxy_port(matara_port: u16) -> u16 {
    static PORTS: Mutex<Vec<(u16, u16)>> = Mutex::new(Vec::new());
    let mut ports = PORTS.lock().unwrap();
    if let Some((_, p)) = ports.iter().find(|(port, _)| *port == matara_port) {
        return *p;
    }
    let p = free_port();
    ports.push((matara_port, p));
    p
}

#[test]
fn up_saves_the_token_privately_and_twice_changes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let port = start_matara();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");

    let first = matara(&home, &bin, port, &["up"]);
    assert!(first.status.success(), "{}", text(&first));
    assert!(
        !text(&first).contains("mtr_"),
        "a token was printed: {}",
        text(&first)
    );

    let saved = home.join(".config/matara/config.yaml");
    let config = std::fs::read_to_string(&saved).unwrap();
    assert!(
        config.contains(&format!("http://localhost:{port}")) && config.contains("mtr_owner_secret")
    );
    assert_eq!(mode(&saved), 0o600);
    let local = home.join(".matara/docker");
    let compose = std::fs::read_to_string(local.join("compose.yaml")).unwrap();
    let yaml: serde_norway::Value = serde_norway::from_str(&compose).unwrap();
    let services = yaml["services"].as_mapping().unwrap();
    for (name, service) in services {
        if cfg!(target_os = "linux") && name.as_str() == Some("matara") {
            assert_eq!(
                service["extra_hosts"][0].as_str(),
                Some("host.docker.internal:host-gateway")
            );
        } else {
            assert!(service.get("extra_hosts").is_none());
        }
    }
    assert_eq!(mode(&local), 0o700);
    assert_eq!(mode(&local.join("docker.env")), 0o600);
    assert!(
        std::fs::read_to_string(local.join("docker.env"))
            .unwrap()
            .contains("INSTANCE=stack-")
    );
    let runtime_token = local.join("secrets/runtime-token");
    assert_eq!(mode(&runtime_token), 0o600);
    assert_eq!(
        std::fs::read_to_string(runtime_token).unwrap().trim(),
        "mtr_runtime_secret"
    );
    let password = local.join("secrets/owner-password");
    assert_eq!(mode(&password), 0o600);
    assert_eq!(std::fs::read_to_string(password).unwrap(), "web-password");
    // The proxy key runners use is the one in the proxy's config.
    let key = std::fs::read_to_string(local.join("secrets/proxy-key")).unwrap();
    assert!(
        std::fs::read_to_string(local.join("config/cliproxy.yaml"))
            .unwrap()
            .contains(&key)
    );

    let second = docker_cmd(
        &home,
        &bin,
        &["up", "--proxy-port", &proxy_port(port).to_string()],
    )
    .env_remove("MATARA_STACK_PORT")
    .env_remove("MATARA_CONFIG")
    .env_remove("XDG_CONFIG_HOME")
    .output()
    .unwrap();
    assert!(second.status.success(), "{}", text(&second));
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), config);
    let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert_eq!(calls.matches("bin/first-owner").count(), 1, "{calls}");
    assert_eq!(calls.matches("bin/runtime-token").count(), 1, "{calls}");
    assert!(
        calls.find("bin/runtime-token").unwrap() < calls.find("--no-deps matara-docker").unwrap()
    );
}

#[test]
fn down_keeps_the_data_unless_asked_and_deleting_needs_a_yes() {
    let tmp = tempfile::tempdir().unwrap();
    let port = start_matara();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    assert!(matara(&home, &bin, port, &["up"]).status.success());

    let down = Command::new(env!("CARGO_BIN_EXE_matara"))
        .args(["docker", "down"])
        .env("HOME", &home)
        .env("PATH", &bin)
        .output()
        .unwrap();
    assert!(down.status.success(), "{}", text(&down));
    let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert!(
        calls.contains(" down") && !calls.contains("--volumes"),
        "{calls}"
    );

    let refused = Command::new(env!("CARGO_BIN_EXE_matara"))
        .args(["docker", "down", "--remove-data"])
        .env("HOME", &home)
        .env("PATH", &bin)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        !refused.status.success() && text(&refused).contains("--yes"),
        "{}",
        text(&refused)
    );

    let yes = Command::new(env!("CARGO_BIN_EXE_matara"))
        .args(["docker", "down", "--remove-data", "--yes"])
        .env("HOME", &home)
        .env("PATH", &bin)
        .output()
        .unwrap();
    assert!(yes.status.success());
    assert!(
        std::fs::read_to_string(tmp.path().join("calls"))
            .unwrap()
            .contains("--volumes")
    );
}

#[test]
fn without_docker_it_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let o = matara(&tmp.path().join("home"), tmp.path(), 18080, &["up"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("Docker is not installed"), "{}", text(&o));
}

#[test]
fn matara_and_the_model_proxy_are_bound_to_loopback() {
    let compose = include_str!("../src/stack/templates/compose.yaml");
    let proxy = include_str!("../src/stack/templates/compose-proxy.yaml");
    let published: Vec<_> = compose
        .lines()
        .chain(proxy.lines())
        .filter(|l| l.trim_start().starts_with("- \"") && l.contains(':'))
        .map(str::trim)
        .collect();
    assert_eq!(
        published,
        [
            r#"- "127.0.0.1:${MATARA_PORT}:4000""#,
            r#"- "127.0.0.1:${PROXY_PORT}:8317""#,
        ]
    );
}

fn config_with(home: &Path, text: &str) {
    let path = home.join(".config/matara/config.yaml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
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
        "current: http://localhost:1\ndocker: http://localhost:1\ntargets:\n  http://localhost:1: mtr_secret\n",
    );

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

    // `matara use` switches only to an address that has a token.
    let switch = |to: &str| {
        Command::new(env!("CARGO_BIN_EXE_matara"))
            .args(["use", to])
            .env("HOME", &home)
            .env_remove("MATARA_CONFIG")
            .env_remove("XDG_CONFIG_HOME")
            .output()
            .unwrap()
    };
    assert!(!switch(&url).status.success());
    assert!(switch("http://localhost:1/").status.success());
}

#[test]
fn up_does_not_take_over_another_saved_address() {
    let tmp = tempfile::tempdir().unwrap();
    let port = start_matara();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    config_with(
        &home,
        "current: https://matara.example.com\ntargets:\n  https://matara.example.com: mtr_remote\n",
    );
    let o = matara(&home, &bin, port, &["up"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        text(&o).contains(&format!("matara use http://localhost:{port}")),
        "{}",
        text(&o)
    );
    let config = std::fs::read_to_string(home.join(".config/matara/config.yaml")).unwrap();
    assert!(
        config.contains("current: https://matara.example.com") && config.contains("mtr_remote"),
        "{config}"
    );
}

#[test]
fn a_port_in_use_or_a_folder_that_is_not_ours_stops_up_with_the_flag_to_change() {
    let tmp = tempfile::tempdir().unwrap();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let bin = fake_docker(tmp.path());
    let o = matara(&tmp.path().join("home"), &bin, port, &["up"]);
    assert!(
        !o.status.success()
            && text(&o).contains(&format!("port {port} is already in use"))
            && text(&o).contains("--port"),
        "{}",
        text(&o)
    );

    let full = tmp.path().join("full");
    std::fs::create_dir_all(&full).unwrap();
    std::fs::write(full.join("mine.txt"), "x").unwrap();
    let o = matara(
        &tmp.path().join("home"),
        &bin,
        free_port(),
        &["up", "--dir", full.to_str().unwrap()],
    );
    assert!(
        !o.status.success() && text(&o).contains("not empty"),
        "{}",
        text(&o)
    );
    assert_eq!(std::fs::read_dir(&full).unwrap().count(), 1);
}

/// A management API of the proxy that says Claude is signed in and Codex's sign-in expired.
fn start_proxy(port: u16) {
    let app = Router::new().route(
        "/v8/management/credentials",
        get(|headers: axum::http::HeaderMap| async move {
            if headers.get("authorization").is_none() {
                return (StatusCode::UNAUTHORIZED, Json(json!({"error": "no key"})));
            }
            (
                StatusCode::OK,
                Json(json!({"files": [
                    {"provider": "claude", "email": "a@example.com", "status": "active"},
                    {"provider": "codex", "email": "b@example.com", "status": "expired"},
                ]})),
            )
        }),
    );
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
    std::thread::sleep(std::time::Duration::from_millis(300));
}

#[test]
fn status_and_login_use_the_proxy_and_open_the_sign_in_port_only_for_the_login() {
    let tmp = tempfile::tempdir().unwrap();
    let port = start_matara();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    assert!(matara(&home, &bin, port, &["up"]).status.success());
    let compose = std::fs::read_to_string(home.join(".matara/docker/compose.yaml")).unwrap();
    assert!(
        !compose.contains("54545") && !compose.contains("1455"),
        "the sign-in ports are published all the time"
    );
    start_proxy(proxy_port(port));

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_matara"))
            .args(["docker"])
            .args(args)
            .env("HOME", &home)
            .env("PATH", &bin)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let status = run(&["status"]);
    let out = text(&status);
    assert!(out.contains(&format!("Address: http://localhost:{port}")));
    assert!(
        out.contains("signed in as a@example.com") && out.contains("needs a new sign-in: expired"),
        "{out}"
    );
    assert!(!out.contains("not signed in"), "{out}");

    let calls_before = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    let noop = run(&["login", "claude"]);
    assert!(text(&noop).contains("Nothing to do"), "{}", text(&noop));
    assert!(text(&noop).contains(&format!("http://localhost:{port}")));
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("calls")).unwrap(),
        calls_before
    );

    let login = run(&["login", "claude", "--force"]);
    assert!(login.status.success(), "{}", text(&login));
    let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert!(
        calls.contains("-T --name matara-stack-login-")
            && calls.contains("-p 127.0.0.1:54545:54545 model-proxy")
            && calls.contains("-claude-login -no-browser"),
        "{calls}"
    );
}

const PROXY_OUTPUT: &str = "CLIProxyAPI Version: v8.1.1\n[2026-01-01 12:07:29] [info ] banner\nTo authenticate from a remote machine, an SSH tunnel may be required.\n========\n  ssh -L 54545:127.0.0.1:54545 root@203.0.113.9 -p 22\n========\nVisit the following URL to continue authentication:\nhttps://claude.example.com/oauth/authorize?client_id=x&code=true\nWaiting for Claude authentication callback...\n";

fn up_with_proxy(tmp: &Path) -> (PathBuf, PathBuf) {
    let port = start_matara();
    let bin = fake_docker(tmp);
    let home = tmp.join("home");
    assert!(matara(&home, &bin, port, &["up"]).status.success());
    start_proxy(proxy_port(port));
    (home, bin)
}

fn docker_cmd(home: &Path, bin: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_matara"));
    c.arg("docker")
        .args(args)
        .env("HOME", home)
        .env("PATH", bin)
        .stdin(Stdio::null());
    c
}

#[test]
fn login_shows_the_address_and_the_result_and_nothing_else_of_the_proxys_output() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, bin) = up_with_proxy(tmp.path());
    std::fs::write(tmp.path().join("run-output"), PROXY_OUTPUT).unwrap();
    let o = docker_cmd(&home, &bin, &["login", "claude", "--force"])
        .output()
        .unwrap();
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("https://claude.example.com/oauth/authorize?client_id=x&code=true\n"),
        "{out}"
    );
    assert!(
        out.contains("paste the callback URL")
            && out.contains("Signed in to claude as a@example.com."),
        "{out}"
    );
    for hidden in [
        "203.0.113.9",
        "ssh -L",
        "CLIProxyAPI Version",
        "[info",
        "Waiting for",
    ] {
        assert!(!out.contains(hidden), "{hidden} was shown: {out}");
    }
}

#[test]
fn ctrl_c_during_login_cancels_with_130_and_removes_the_helper() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, bin) = up_with_proxy(tmp.path());
    std::fs::write(tmp.path().join("run-hangs"), "").unwrap();
    for (signal, label) in [("-INT", "Ctrl-C"), ("-TERM", "SIGTERM")] {
        let mut child = docker_cmd(&home, &bin, &["login", "claude", "--force"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1500));
        Command::new("kill")
            .args([signal, &child.id().to_string()])
            .status()
            .unwrap();
        let status = child.wait().unwrap();
        assert_eq!(status.code(), Some(130), "{label}");
        let mut err = String::new();
        std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err).unwrap();
        assert!(err.contains("Sign-in cancelled"), "{label}: {err}");
        let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
        assert!(
            calls.contains("rm --force matara-stack-login-"),
            "{label}: {calls}"
        );
    }
}

#[test]
fn down_removes_what_matara_docker_started_and_status_lists_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, bin) = up_with_proxy(tmp.path());
    let status = docker_cmd(&home, &bin, &["status"]).output().unwrap();
    assert!(text(&status).contains("runner-build"), "{}", text(&status));
    let down = docker_cmd(&home, &bin, &["down", "--remove-data", "--yes"])
        .output()
        .unwrap();
    assert!(down.status.success(), "{}", text(&down));
    let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert!(
        calls.contains("stop matara-docker") && calls.contains("down --remove-orphans --volumes"),
        "{calls}"
    );
}

#[test]
fn an_install_keeps_the_project_it_was_made_with() {
    let tmp = tempfile::tempdir().unwrap();
    let port = start_matara();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    assert!(
        matara(&home, &bin, port, &["up", "--project", "foo"])
            .status
            .success()
    );

    // A plain down acts on foo, and never on the default project.
    let down = docker_cmd(&home, &bin, &["down", "--remove-data", "--yes"])
        .output()
        .unwrap();
    assert!(down.status.success(), "{}", text(&down));
    // A plain up keeps foo; another project for the same install is refused.
    let again = matara(&home, &bin, port, &["up"]);
    assert!(again.status.success(), "{}", text(&again));
    let other = matara(&home, &bin, port, &["up", "--project", "bar"]);
    assert!(
        !other.status.success() && text(&other).contains("cannot be used as project bar"),
        "{}",
        text(&other)
    );
    let status = docker_cmd(&home, &bin, &["status", "--project", "bar"])
        .output()
        .unwrap();
    assert!(!status.status.success());

    let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert!(
        calls.contains("--project-name foo")
            && !calls.contains("--project-name matara-stack")
            && !calls.contains("--project-name bar"),
        "{calls}"
    );
    let env = std::fs::read_to_string(home.join(".matara/docker/docker.env")).unwrap();
    assert!(env.contains("PROJECT=foo"), "{env}");
}

#[test]
fn a_failed_login_shows_what_the_helper_said() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, bin) = up_with_proxy(tmp.path());
    std::fs::write(tmp.path().join("run-fails"), "").unwrap();
    std::fs::write(tmp.path().join("run-output"), "[2026-01-01 12:00:00] [info ] starting\nVisit the following URL to continue authentication:\nhttps://claude.example.com/oauth/authorize?x=1&y=2\n").unwrap();
    let o = docker_cmd(&home, &bin, &["login", "claude", "--force"])
        .output()
        .unwrap();
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(
        out.contains("pull access denied")
            && out.contains("[2026-01-01 12:00:00] [info ] starting"),
        "{out}"
    );
    assert!(
        out.contains("https://claude.example.com/oauth/authorize?x=1&y=2"),
        "{out}"
    );
}
