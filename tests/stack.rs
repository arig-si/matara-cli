//! `matara docker` against a fake `docker` (a script on PATH) and a fake Matara.

use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    http::StatusCode,
    routing::{get, put},
};
use serde_json::{Value, json};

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
    start_matara_with_registry(Arc::default())
}

#[derive(Default)]
struct Registry {
    row: Option<Value>,
    puts: usize,
    deletes: usize,
    lose_reply: bool,
}

fn start_matara_with_registry(registry: Arc<Mutex<Registry>>) -> u16 {
    let port = free_port();
    let app = Router::new()
        .route("/favicon.ico", get(|| async { "ok" }))
        .route(
            "/rest/v1/floors",
            get(|headers| floors(headers, "Bearer mtr_owner_secret", "Bearer mtr_runtime_secret")),
        )
        .route(
            "/runtime/v1/floors",
            get(|headers| floors(headers, "Bearer mtr_runtime_secret", "Bearer mtr_owner_secret")),
        )
        .route("/rest/v1/extensions", get({
            let registry = Arc::clone(&registry);
            move || async move {
                let rows: Vec<_> = registry.lock().unwrap().row.clone().into_iter().collect();
                Json(json!({"data": rows, "next_after": null}))
            }
        }))
        .route("/rest/v1/extensions/{identifier}",
            put({
                let registry = Arc::clone(&registry);
                move |axum::extract::Path(identifier): axum::extract::Path<String>, Json(body): Json<Value>| async move {
                    let mut state = registry.lock().unwrap();
                    state.puts += 1;
                    let row = json!({"identifier": identifier, "address": body["address"], "registered_at": state.puts.to_string()});
                    state.row = Some(row.clone());
                    let mut response = row;
                    response["key"] = json!(format!("registration-key-{}", state.puts));
                    if std::mem::take(&mut state.lose_reply) {
                        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": response["key"]})));
                    }
                    (StatusCode::OK, Json(json!({"data": response})))
                }
            }).delete(move || async move {
                let mut state = registry.lock().unwrap();
                match state.row.take() {
                    Some(row) => {
                        state.deletes += 1;
                        (StatusCode::OK, Json(json!({"data": row})))
                    }
                    None => (StatusCode::NOT_FOUND, Json(json!({}))),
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

/// A list of floors for the token the route is for; 403 for the other kind of token, 401 for any other.
async fn floors(
    headers: axum::http::HeaderMap,
    accepted: &str,
    forbidden: &str,
) -> (StatusCode, Json<Value>) {
    match headers.get("authorization").and_then(|h| h.to_str().ok()) {
        Some(h) if h == accepted => (
            StatusCode::OK,
            Json(json!({"data": [], "next_after": null})),
        ),
        Some(h) if h == forbidden => (
            StatusCode::FORBIDDEN,
            Json(json!({"detail": "another kind of token"})),
        ),
        _ => (
            StatusCode::UNAUTHORIZED,
            Json(json!({"detail": "unauthorized"})),
        ),
    }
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
            echo '{{"Service":"runner-build","State":"running","Health":""}}'
            if [ -f "{d}/extension-running" ]; then
                echo '{{"Service":"extension-github","State":"running","Health":""}}'
            fi ;;
  *" up "*" extension-github") if [ -f "{d}/extension-fails" ]; then
                                  printf '%s\n' "$MATARA_LOCAL_EXTENSION_KEY" "$MATARA_LOCAL_EXTENSION_OWNER_KEY" >&2
                                  exit 1
                              fi
                              case "$*" in
                                  *" -f - "*) cat > "{d}/extension-overlay" ;;
                                  *) rm -f "{d}/extension-overlay" ;;
                              esac
                              touch "{d}/extension-running" "{d}/extension-volume"
                              printf '%s\n' "$MATARA_LOCAL_EXTENSION_KEY" "$MATARA_LOCAL_EXTENSION_OWNER_KEY" "$MATARA_LOCAL_EXTENSION_PUBLIC_URL" "$MATARA_LOCAL_EXTENSION_PORT" > "{d}/extension-environment" ;;
  *" rm "*" extension-github") if [ -f "{d}/extension-remove-fails" ]; then exit 1; fi
                              rm -f "{d}/extension-running" ;;
  *" down "*) rm -f "{d}/extension-running"
              case "$*" in *" --volumes") rm -f "{d}/extension-volume" ;; esac ;;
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
    let local = home.join(".matara/docker");
    let owner_token = local.join("secrets/owner-token");
    let yaml: serde_norway::Value = serde_norway::from_str(&config).unwrap();
    assert!(yaml.get("current").is_none(), "{config}");
    assert!(
        text(&first).contains("matara use docker"),
        "{}",
        text(&first)
    );
    let target = &yaml["targets"]["docker"];
    assert_eq!(
        target["url"].as_str(),
        Some(format!("http://localhost:{port}").as_str())
    );
    assert_eq!(target["token_file"].as_str(), owner_token.to_str());
    assert!(!config.contains("mtr_"), "{config}");
    assert_eq!(mode(&saved), 0o600);
    assert_eq!(mode(&owner_token), 0o600);
    assert_eq!(
        std::fs::read_to_string(&owner_token).unwrap().trim(),
        "mtr_owner_secret"
    );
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
fn up_replaces_the_tokens_matara_refuses() {
    let tmp = tempfile::tempdir().unwrap();
    let port = start_matara();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    let first = matara(&home, &bin, port, &["up"]);
    assert!(first.status.success(), "{}", text(&first));

    let secrets = home.join(".matara/docker/secrets");
    std::fs::write(secrets.join("runtime-token"), "mtr_runtime_revoked\n").unwrap();
    let second = matara(&home, &bin, port, &["up"]);
    assert!(second.status.success(), "{}", text(&second));
    let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert_eq!(calls.matches("bin/first-owner").count(), 1, "{calls}");
    assert_eq!(calls.matches("bin/runtime-token").count(), 2, "{calls}");
    assert_eq!(
        std::fs::read_to_string(secrets.join("runtime-token"))
            .unwrap()
            .trim(),
        "mtr_runtime_secret"
    );

    std::fs::write(secrets.join("owner-token"), "mtr_owner_revoked\n").unwrap();
    let third = matara(&home, &bin, port, &["up"]);
    assert!(third.status.success(), "{}", text(&third));
    let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert_eq!(calls.matches("bin/first-owner").count(), 2, "{calls}");
    assert_eq!(calls.matches("bin/runtime-token").count(), 2, "{calls}");
    assert_eq!(
        std::fs::read_to_string(secrets.join("owner-token"))
            .unwrap()
            .trim(),
        "mtr_owner_secret"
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
    for file in ["owner-password", "owner-token", "runtime-token"] {
        assert!(!home.join(".matara/docker/secrets").join(file).exists());
    }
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
        "current: docker\ntargets:\n  docker:\n    url: http://localhost:1\n    token_file: token\n",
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
    assert!(switch("docker").status.success());
}

#[test]
fn up_does_not_take_over_another_saved_address() {
    let tmp = tempfile::tempdir().unwrap();
    let port = start_matara();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    config_with(
        &home,
        "current: production\ntargets:\n  production:\n    url: https://matara.example.com\n    token_file: production-token\n",
    );
    let o = matara(&home, &bin, port, &["up"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("matara use docker"), "{}", text(&o));
    let config = std::fs::read_to_string(home.join(".config/matara/config.yaml")).unwrap();
    assert!(
        config.contains("current: production") && config.contains("production-token"),
        "{config}"
    );
}

#[test]
fn up_takes_over_the_login_of_a_config_in_the_old_format() {
    let tmp = tempfile::tempdir().unwrap();
    let port = start_matara();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    config_with(
        &home,
        &format!(
            "current: http://localhost:{port}\ndocker: http://localhost:{port}\ntargets:\n  http://localhost:{port}: mtr_owner_secret\n"
        ),
    );
    let o = matara(&home, &bin, port, &["up"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(!text(&o).contains("mtr_"), "{}", text(&o));
    let config = std::fs::read_to_string(home.join(".config/matara/config.yaml")).unwrap();
    assert!(
        config.contains("current: docker") && config.contains("secrets/owner-token"),
        "{config}"
    );
    let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert!(!calls.contains("bin/first-owner"), "{calls}");
    assert_eq!(
        std::fs::read_to_string(home.join(".matara/docker/secrets/owner-token"))
            .unwrap()
            .trim(),
        "mtr_owner_secret"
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
        .env_remove("MATARA_URL")
        .env_remove("MATARA_TOKEN")
        .env_remove("MATARA_CONFIG")
        .env_remove("XDG_CONFIG_HOME")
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
    assert!(matara(&home, &bin, port, &["up"]).status.success());
    let local = home.join(".matara/docker");
    let env = std::fs::read_to_string(local.join("docker.env")).unwrap();
    let older: String = env
        .lines()
        .filter(|l| !l.starts_with("NAME=") && !l.starts_with("PROJECT="))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(local.join("docker.env"), format!("{older}PROJECT=foo\n")).unwrap();
    std::fs::remove_file(tmp.path().join("calls")).unwrap();

    let dir = local.to_str().unwrap();
    let other = matara(&home, &bin, port, &["up", "--name", "bar", "--dir", dir]);
    assert!(
        !other.status.success() && text(&other).contains("Compose project foo"),
        "{}",
        text(&other)
    );
    let again = matara(&home, &bin, port, &["up"]);
    assert!(again.status.success(), "{}", text(&again));
    let other = matara(&home, &bin, port, &["up", "--name", "bar", "--dir", dir]);
    assert!(
        !other.status.success() && text(&other).contains("holds the stack docker"),
        "{}",
        text(&other)
    );
    let status = docker_cmd(&home, &bin, &["status", "--name", "bar", "--dir", dir])
        .output()
        .unwrap();
    assert!(!status.status.success());
    let down = docker_cmd(&home, &bin, &["down"]).output().unwrap();
    assert!(down.status.success(), "{}", text(&down));

    let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert!(
        calls.contains("--project-name foo ") && !calls.contains("--project-name matara-stack"),
        "{calls}"
    );
    let env = std::fs::read_to_string(local.join("docker.env")).unwrap();
    assert!(
        env.contains("PROJECT=foo\n") && env.contains("NAME=docker\n"),
        "{env}"
    );
}

fn config_of(home: &Path) -> serde_norway::Value {
    serde_norway::from_str(
        &std::fs::read_to_string(home.join(".config/matara/config.yaml")).unwrap(),
    )
    .unwrap()
}

fn setting(dir: &Path, key: &str) -> String {
    std::fs::read_to_string(dir.join("docker.env"))
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{key}=")).map(str::to_owned))
        .unwrap_or_default()
}

#[test]
fn named_stacks_live_side_by_side_and_leave_the_selected_target_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    config_with(
        &home,
        "current: production\ntargets:\n  production:\n    url: https://matara.example.com\n    token_file: production-token\n",
    );
    let first = start_matara();
    let o = matara(&home, &bin, first, &["up"]);
    assert!(o.status.success(), "{}", text(&o));
    let second = start_matara();
    let o = matara(&home, &bin, second, &["up", "--name", "acceptance"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("matara use acceptance"), "{}", text(&o));

    let docker = home.join(".matara/docker");
    let acceptance = home.join(".matara/acceptance");
    assert_eq!(setting(&docker, "PROJECT"), "matara-stack");
    assert_eq!(setting(&acceptance, "PROJECT"), "matara-stack-acceptance");
    assert_eq!(setting(&acceptance, "NAME"), "acceptance");
    assert_ne!(
        setting(&docker, "INSTANCE"),
        setting(&acceptance, "INSTANCE")
    );
    let config = config_of(&home);
    assert_eq!(config["current"].as_str(), Some("production"));
    for (name, port, dir) in [
        ("docker", first, &docker),
        ("acceptance", second, &acceptance),
    ] {
        let target = &config["targets"][name];
        assert_eq!(
            target["url"].as_str(),
            Some(format!("http://localhost:{port}").as_str())
        );
        assert_eq!(
            target["token_file"].as_str(),
            dir.join("secrets/owner-token").to_str()
        );
    }

    let ports = (
        setting(&acceptance, "MATARA_PORT"),
        setting(&acceptance, "PROXY_PORT"),
    );
    let again = docker_cmd(&home, &bin, &["up"])
        .env("MATARA_STACK_NAME", "acceptance")
        .env_remove("MATARA_STACK_PORT")
        .env_remove("MATARA_STACK_PROXY_PORT")
        .output()
        .unwrap();
    assert!(again.status.success(), "{}", text(&again));
    assert_eq!(
        ports,
        (
            setting(&acceptance, "MATARA_PORT"),
            setting(&acceptance, "PROXY_PORT")
        )
    );
    let status = docker_cmd(&home, &bin, &["status", "--name", "acceptance"])
        .output()
        .unwrap();
    assert!(
        status.status.success() && text(&status).contains("Stack: acceptance"),
        "{}",
        text(&status)
    );

    let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert!(
        calls.contains("--project-name matara-stack --project-directory")
            && calls.contains("--project-name matara-stack-acceptance --project-directory"),
        "{calls}"
    );
}

#[test]
fn up_refuses_a_bad_name_or_a_taken_port_before_changing_anything() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    for name in ["Acceptance", "a_b", "a.b", ""] {
        let o = matara(&home, &bin, free_port(), &["up", "--name", name]);
        assert!(
            !o.status.success() && text(&o).contains("lowercase letters, digits and hyphens"),
            "{name}: {}",
            text(&o)
        );
    }
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let o = docker_cmd(
        &home,
        &bin,
        &["up", "--name", "third", "--port", &port.to_string()],
    )
    .output()
    .unwrap();
    assert!(
        !o.status.success() && text(&o).contains("--port"),
        "{}",
        text(&o)
    );
    let o = docker_cmd(
        &home,
        &bin,
        &[
            "up",
            "--name",
            "third",
            "--port",
            &free_port().to_string(),
            "--proxy-port",
            &port.to_string(),
        ],
    )
    .output()
    .unwrap();
    assert!(
        !o.status.success() && text(&o).contains("--proxy-port"),
        "{}",
        text(&o)
    );
    assert!(!home.join(".matara").exists());
    assert!(!home.join(".config").exists());
}

#[test]
fn down_removing_the_data_removes_the_folder_and_the_target_of_that_stack_only() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    let first = start_matara();
    assert!(matara(&home, &bin, first, &["up"]).status.success());
    let second = start_matara();
    assert!(
        matara(&home, &bin, second, &["up", "--name", "acceptance"])
            .status
            .success()
    );
    let mut config = std::fs::read_to_string(home.join(".config/matara/config.yaml")).unwrap();
    config.insert_str(0, "current: acceptance\n");
    config_with(&home, &config);

    let down = docker_cmd(
        &home,
        &bin,
        &["down", "--name", "acceptance", "--remove-data", "--yes"],
    )
    .output()
    .unwrap();
    assert!(down.status.success(), "{}", text(&down));
    assert!(!home.join(".matara/acceptance").exists());
    assert!(home.join(".matara/docker/secrets/owner-token").exists());
    let config = config_of(&home);
    assert!(config["targets"].get("acceptance").is_none(), "{config:?}");
    assert!(config["targets"].get("docker").is_some(), "{config:?}");
    assert!(config.get("current").is_none(), "{config:?}");

    let docker = home.join(".matara/docker");
    std::fs::write(docker.join("matara.env"), "X=1\n").unwrap();
    let down = docker_cmd(&home, &bin, &["down", "--remove-data", "--yes"])
        .output()
        .unwrap();
    assert!(
        down.status.success() && text(&down).contains("matara.env"),
        "{}",
        text(&down)
    );
    let left: Vec<_> = std::fs::read_dir(&docker)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, ["matara.env"]);
    assert!(config_of(&home)["targets"].get("docker").is_none());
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

#[test]
fn unknown_catalog_name_is_rejected_before_docker() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_docker(tmp.path());
    for args in [
        ["up", "--extension", "unknown"],
        ["extension", "enable", "unknown"],
        ["extension", "disable", "unknown"],
    ] {
        let output = docker_cmd(tmp.path(), &bin, &args).output().unwrap();
        assert!(!output.status.success());
        assert!(text(&output).contains("available: github"));
    }
    assert!(!tmp.path().join("calls").exists());
}

#[test]
fn invalid_image_overrides_are_rejected_before_docker() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_docker(tmp.path());
    for (args, expected) in [
        (&["up", "--extension-image", "github"][..], "NAME=IMAGE"),
        (&["up", "--extension-image", "github="][..], "NAME=IMAGE"),
        (
            &[
                "extension",
                "enable",
                "github",
                "--extension-image",
                "unknown=local:test",
            ][..],
            "available: github",
        ),
        (
            &[
                "up",
                "--extension-image",
                "github=local:first",
                "--extension-image",
                "github=local:second",
            ][..],
            "more than once",
        ),
    ] {
        let output = docker_cmd(tmp.path(), &bin, args).output().unwrap();
        assert!(!output.status.success());
        assert!(text(&output).contains(expected), "{}", text(&output));
    }
    assert!(!tmp.path().join("calls").exists());
}

#[test]
fn image_overrides_only_apply_to_the_requested_extension_start() {
    let tmp = tempfile::tempdir().unwrap();
    let registry = Arc::new(Mutex::new(Registry::default()));
    let port = start_matara_with_registry(Arc::clone(&registry));
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    let stack = home.join(".matara/docker");
    let overlay = tmp.path().join("extension-overlay");
    let up = |args: &[&str]| {
        let output = matara(&home, &bin, port, args);
        assert!(output.status.success(), "{}", text(&output));
    };
    let enable = |args: &[&str]| {
        let output = docker_cmd(&home, &bin, args).output().unwrap();
        assert!(output.status.success(), "{}", text(&output));
    };
    let check_overlay = |image: &str| {
        let actual: Value =
            serde_norway::from_str(&std::fs::read_to_string(&overlay).unwrap()).unwrap();
        assert_eq!(
            actual,
            json!({"services": {"extension-github": {"image": image}}})
        );
    };
    let saved_files = || {
        [
            "docker.env",
            "secrets/extension-github.json",
            "extensions.yaml",
        ]
        .map(|path| std::fs::read_to_string(stack.join(path)).unwrap())
    };

    up(&[
        "up",
        "--extension",
        "github",
        "--extension-image",
        "github=local/extension:up",
    ]);
    check_overlay("local/extension:up");
    let [settings, state, compose] = saved_files();
    let defaults: serde_norway::Value = serde_norway::from_str(&compose).unwrap();
    assert_eq!(
        defaults["services"]["extension-github"]["image"].as_str(),
        Some("ghcr.io/arig-si/matara-ext-github:latest")
    );
    let saved = [settings, state, compose];
    assert!(saved.iter().all(|text| !text.contains("local/extension")));
    up(&["up"]);
    assert!(!overlay.exists());

    up(&["up", "--extension-image", "github=local/extension:up"]);
    check_overlay("local/extension:up");
    let enable_with_image = [
        "extension",
        "enable",
        "github",
        "--extension-image",
        "github=localhost:5000/extension:enable",
    ];
    enable(&enable_with_image);
    check_overlay("localhost:5000/extension:enable");
    enable(&enable_with_image);
    check_overlay("localhost:5000/extension:enable");
    assert_eq!(saved_files(), saved);
    enable(&["extension", "enable", "github"]);
    assert!(!overlay.exists());
    assert_eq!(saved_files(), saved);
    assert_eq!(registry.lock().unwrap().puts, 1);

    let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert_eq!(
        calls.lines().filter(|call| call.contains(" -f - ")).count(),
        4
    );
    assert!(
        calls
            .lines()
            .filter(|call| call.contains(" -f - "))
            .all(|call| call.ends_with("--no-deps extension-github"))
    );
}

#[test]
fn catalog_lifecycle_reconciles_registration_and_container_and_keeps_data() {
    let tmp = tempfile::tempdir().unwrap();
    let registry = Arc::new(Mutex::new(Registry {
        lose_reply: true,
        ..Registry::default()
    }));
    let port = start_matara_with_registry(Arc::clone(&registry));
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    let local = home.join(".matara/docker");
    let run = |args: &[&str], success| {
        let output = docker_cmd(&home, &bin, args).output().unwrap();
        let out = text(&output);
        assert_eq!(output.status.success(), success, "{out}");
        assert!(!out.contains("registration-key-"), "{out}");
        out
    };

    let first = matara(&home, &bin, port, &["up", "--extension", "github"]);
    assert!(!first.status.success(), "{}", text(&first));
    assert!(text(&first).contains("HTTP 500"));
    assert!(!text(&first).contains("registration-key-"));
    assert_eq!(registry.lock().unwrap().puts, 1);
    assert!(run(&["status"], true).contains("incomplete (registration missing or changed)"));

    let fail = tmp.path().join("extension-fails");
    std::fs::write(&fail, "").unwrap();
    let failed_start = run(&["extension", "enable", "github"], false);
    assert!(failed_start.contains("Docker could not start extension-github"));
    assert!(run(&["status"], true).contains("incomplete (container stopped)"));
    let state = local.join("secrets/extension-github.json");
    assert_eq!(mode(&state), 0o600);
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(state).unwrap()).unwrap();
    let owner = saved["owner_key"].as_str().unwrap();
    assert!(!failed_start.contains(owner));
    std::fs::remove_file(fail).unwrap();

    let up = matara(&home, &bin, port, &["up", "--extension", "github"]);
    assert!(up.status.success(), "{}", text(&up));
    let enable = || run(&["extension", "enable", "github"], true);
    let link = enable();
    assert!(text(&up).contains(link.trim()));
    assert_eq!(enable(), link);
    assert_eq!(registry.lock().unwrap().puts, 2);
    let row = registry.lock().unwrap().row.clone().unwrap();
    assert_eq!(row["identifier"], "si.arig.matara.github");
    assert_eq!(row["address"], "http://extension-github:8080");
    let env = std::fs::read_to_string(tmp.path().join("extension-environment")).unwrap();
    let fields: Vec<_> = env.lines().collect();
    assert_eq!(fields[0], "registration-key-2");
    assert_eq!(fields[1], owner);
    assert_ne!(fields[0], fields[1]);
    assert_eq!(fields[2], format!("http://127.0.0.1:{}", fields[3]));
    assert!(link.contains(&format!("{}/#key={owner}", fields[2])));
    let output = run(&["status"], true);
    assert!(output.contains("Extension github: enabled"));
    assert!(!output.contains(owner));
    let calls = std::fs::read_to_string(tmp.path().join("calls")).unwrap();
    assert!(!calls.contains(owner) && !calls.contains("registration-key-"));
    assert!(calls.lines().any(|call| {
        call.contains("extensions.yaml") && call.contains("--no-deps extension-github")
    }));

    let yaml = std::fs::read_to_string(local.join("extensions.yaml")).unwrap();
    let compose: serde_norway::Value = serde_norway::from_str(&yaml).unwrap();
    let service = &compose["services"]["extension-github"];
    assert_eq!(
        service["image"].as_str(),
        Some("ghcr.io/arig-si/matara-ext-github:latest")
    );
    assert_eq!(
        service["ports"][0].as_str(),
        Some("127.0.0.1:${MATARA_LOCAL_EXTENSION_PORT:-}:8080")
    );
    assert_eq!(
        service["volumes"][0].as_str(),
        Some("extension-github-data:/data")
    );
    assert!(compose["volumes"].get("extension-github-data").is_some());

    let volume = tmp.path().join("extension-volume");
    std::fs::write(&volume, "connected").unwrap();
    run(&["down"], true);
    assert_eq!(std::fs::read_to_string(&volume).unwrap(), "connected");
    assert!(!tmp.path().join("extension-running").exists());
    let restarted = matara(&home, &bin, port, &["up"]);
    assert!(restarted.status.success(), "{}", text(&restarted));
    assert!(!text(&restarted).contains(owner));
    assert!(tmp.path().join("extension-running").exists());
    assert_eq!(registry.lock().unwrap().puts, 2);

    let fail = tmp.path().join("extension-remove-fails");
    std::fs::write(&fail, "").unwrap();
    run(&["extension", "disable", "github"], false);
    assert!(run(&["status"], true).contains("Extension github: disable pending"));
    std::fs::remove_file(fail).unwrap();
    run(&["extension", "disable", "github"], true);
    run(&["extension", "disable", "github"], true);
    assert_eq!(registry.lock().unwrap().deletes, 1);
    assert!(!tmp.path().join("extension-running").exists());
    assert_eq!(std::fs::read_to_string(&volume).unwrap(), "connected");
    assert!(run(&["status"], true).contains("Extension github: disabled"));

    let custom = json!({
        "identifier": "si.arig.matara.github",
        "address": "https://example.test/extension",
        "registered_at": "custom",
    });
    registry.lock().unwrap().row = Some(custom.clone());
    assert!(run(&["extension", "enable", "github"], false).contains("different address"));
    run(&["extension", "disable", "github"], true);
    assert_eq!(registry.lock().unwrap().row.take(), Some(custom));

    enable();
    assert_eq!(registry.lock().unwrap().puts, 3);
    assert_eq!(std::fs::read_to_string(&volume).unwrap(), "connected");
    run(&["extension", "disable", "github"], true);
    run(&["down", "--remove-data", "--yes"], true);
    assert!(!volume.exists());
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

fn json_status(home: &Path, bin: &Path, args: &[&str]) -> (Output, Value) {
    let o = docker_cmd(home, bin, args).output().unwrap();
    let value = serde_json::from_slice(&o.stdout).unwrap_or(Value::Null);
    (o, value)
}

fn ps_says(tmp: &Path, bin: &Path, rows: &[(&str, &str, &str)]) {
    let lines: String = rows
        .iter()
        .map(|(service, state, health)| {
            format!(
                "{}\n",
                json!({"Service": service, "State": state, "Health": health, "ExitCode": 0})
            )
        })
        .collect();
    std::fs::write(tmp.join("ps"), lines).unwrap();
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in *\" ps \"*) /bin/cat '{}' ;; esac\nexit 0\n",
        tmp.join("ps").display()
    );
    std::fs::write(bin.join("docker"), script).unwrap();
}

const ALL_UP: [(&str, &str, &str); 4] = [
    ("matara", "running", ""),
    ("matara-docker", "running", ""),
    ("model-proxy", "running", ""),
    ("postgres", "running", "healthy"),
];

#[test]
fn status_as_json_says_where_the_stack_is_and_whether_it_is_up() {
    let tmp = tempfile::tempdir().unwrap();
    let port = start_matara();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    assert!(matara(&home, &bin, port, &["up"]).status.success());
    start_proxy(proxy_port(port));
    ps_says(tmp.path(), &bin, &ALL_UP);

    let (o, v) = json_status(&home, &bin, &["status", "--output", "json"]);
    assert!(o.status.success(), "{}", text(&o));
    let data = &v["data"];
    assert_eq!(data["stack"], "docker");
    assert_eq!(data["address"], format!("http://localhost:{port}"));
    assert_eq!(data["running"], true);
    assert_eq!(
        data["services"][0],
        json!({"name": "matara", "state": "running", "health": null})
    );
    assert_eq!(data["services"][3]["health"], "healthy");
    assert_eq!(
        data["extensions"],
        json!([{"name": "github", "status": "disabled"}])
    );
    assert_eq!(data["external_model_proxy"], Value::Null);
    assert_eq!(
        data["sign_ins"][0]["accounts"][0]["account"],
        "a@example.com"
    );
    assert_eq!(data["sign_ins"][1]["accounts"][0]["usable"], false);
    let out = text(&o);
    let dir = home.join(".matara/docker");
    for key in [
        "POSTGRES_PASSWORD",
        "SECRET_KEY_BASE",
        "MATARA_SECRETS_KEY",
        "PROXY_KEY",
        "PROXY_MANAGEMENT_KEY",
    ] {
        assert!(!out.contains(&setting(&dir, key)), "{key} is printed");
    }
    assert!(
        !out.contains("mtr_") && !out.contains("web-password"),
        "{out}"
    );

    let before = docker_cmd(&home, &bin, &["status"]).output().unwrap();
    assert!(
        text(&before).starts_with("Stack: docker\n"),
        "{}",
        text(&before)
    );
    let asked = docker_cmd(&home, &bin, &["status", "-o", "text"])
        .output()
        .unwrap();
    assert_eq!(text(&asked), text(&before));
    let early = Command::new(env!("CARGO_BIN_EXE_matara"))
        .args(["--output", "json", "docker", "status"])
        .env("HOME", &home)
        .env("PATH", &bin)
        .output()
        .unwrap();
    assert_eq!(early.stdout, o.stdout, "{}", text(&early));

    let running = |rows: &[(&str, &str, &str)]| {
        ps_says(tmp.path(), &bin, rows);
        let (o, v) = json_status(&home, &bin, &["status", "-o", "json"]);
        assert!(o.status.success(), "{}", text(&o));
        v["data"]["running"].as_bool().unwrap()
    };
    assert!(!running(&ALL_UP[..3]), "a service is missing");
    for (state, health) in [("exited", ""), ("restarting", ""), ("running", "unhealthy")] {
        let mut rows = ALL_UP;
        rows[1] = ("matara-docker", state, health);
        assert!(!running(&rows), "{state} {health}");
    }
    let mut rows = ALL_UP.to_vec();
    rows.push(("runner-build", "exited", ""));
    rows.push(("matara", "exited", ""));
    assert!(running(&rows));

    ps_says(tmp.path(), &bin, &[]);
    let (o, v) = json_status(&home, &bin, &["status", "-o", "json"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(v["data"]["running"], false);
    assert_eq!(v["data"]["address"], format!("http://localhost:{port}"));
    assert_eq!(v["data"]["services"], json!([]));
    assert_eq!(v["data"]["sign_ins"], json!([]));
}

#[test]
fn status_as_json_expects_the_services_the_stack_was_set_up_with() {
    let tmp = tempfile::tempdir().unwrap();
    let port = start_matara();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    let key = tmp.path().join("key");
    std::fs::write(&key, "external-secret\n").unwrap();
    let up = matara(
        &home,
        &bin,
        port,
        &[
            "up",
            "--extension",
            "github",
            "--model-proxy",
            "http://proxy.example.com:8317",
            key.to_str().unwrap(),
        ],
    );
    assert!(up.status.success(), "{}", text(&up));
    let mut rows = vec![
        ("matara", "running", ""),
        ("matara-docker", "running", ""),
        ("postgres", "running", "healthy"),
    ];
    ps_says(tmp.path(), &bin, &rows);
    let (o, v) = json_status(&home, &bin, &["status", "-o", "json"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(v["data"]["running"], false, "the Extension is not running");
    assert_eq!(
        v["data"]["external_model_proxy"],
        "http://proxy.example.com:8317/"
    );
    assert_eq!(v["data"]["sign_ins"], json!([]));
    assert!(!text(&o).contains("external-secret"), "{}", text(&o));

    rows.push(("extension-github", "running", ""));
    ps_says(tmp.path(), &bin, &rows);
    let (_, v) = json_status(&home, &bin, &["status", "-o", "json"]);
    assert_eq!(v["data"]["running"], true);
}

#[test]
fn status_as_json_of_a_missing_stack_fails_as_text_status_does() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_docker(tmp.path());
    let home = tmp.path().join("home");
    let (o, _) = json_status(&home, &bin, &["status", "--name", "nothing", "-o", "json"]);
    let plain = docker_cmd(&home, &bin, &["status", "--name", "nothing"])
        .output()
        .unwrap();
    assert!(!o.status.success() && o.stdout.is_empty(), "{}", text(&o));
    assert!(text(&o).contains("no Matara was set up"), "{}", text(&o));
    assert_eq!(text(&o), text(&plain));
    assert!(!home.join(".matara").exists());
}
