//! Floor commands against the Phoenix REST resource shapes.

use std::{
    collections::BTreeMap,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Default)]
struct Fake {
    next: usize,
    floors: BTreeMap<String, Value>,
    revisions: BTreeMap<String, Value>,
    groups: BTreeMap<String, Value>,
    stations: BTreeMap<String, Value>,
    skills: BTreeMap<(String, String), Vec<u8>>,
    uploads: usize,
    refuse_station: bool,
    secrets: BTreeMap<(String, String), String>,
}

type Shared = Arc<Mutex<Fake>>;

fn page(data: impl Iterator<Item = Value>) -> Response {
    Json(json!({"data": data.collect::<Vec<_>>(), "next_after": null})).into_response()
}

fn resource(data: &Value) -> Response {
    Json(json!({"data": data})).into_response()
}

const TIMESTAMP: &str = "2026-11-30T15:30:00.000000Z";

fn metadata(name: &str) -> Value {
    json!({"name": name, "last_set_at": TIMESTAMP})
}

fn secret_page(uri: &Uri, rows: Vec<Value>) -> Response {
    // Return one row at a time to exercise pagination on tiny fixtures.
    let query = uri.query().unwrap();
    assert!(query.starts_with("limit=100"));
    let after = query.split_once("&after=").map_or("", |(_, cursor)| cursor);
    let mut rest = rows
        .into_iter()
        .filter(|row| row["name"].as_str().unwrap() > after);
    let row = rest.next();
    let next = row
        .as_ref()
        .filter(|_| rest.next().is_some())
        .map(|row| &row["name"]);
    Json(json!({"data": row.iter().collect::<Vec<_>>(), "next_after": next})).into_response()
}

fn digest(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Fake {
    fn id(&mut self) -> String {
        self.next += 1;
        format!("01900000-0000-7000-8000-{:012x}", self.next)
    }

    fn fork(&mut self, source: &str) -> Response {
        let new = self.id();
        let mut revision = self.revisions[source].clone();
        revision["id"] = json!(new);
        let mut topology = vec![];
        let mut ids = BTreeMap::new();
        for (kind, rows) in [("groups", &self.groups), ("stations", &self.stations)] {
            for v in rows.values().filter(|v| v["revision_id"] == source) {
                topology.push((kind, v.clone()));
            }
        }
        for (_, v) in &topology {
            ids.insert(v["id"].as_str().unwrap(), self.id());
        }
        for (kind, value) in &topology {
            let mut row = value.clone();
            row["revision_id"] = json!(new);
            for key in ["id", "group_id", "parent_group_id", "root_station_id"] {
                if let Some(id) = value[key].as_str() {
                    row[key] = json!(ids[id]);
                }
            }
            let id = row["id"].as_str().unwrap().to_owned();
            if *kind == "groups" {
                self.groups.insert(id, row);
            } else {
                self.stations.insert(id, row);
            }
        }
        let skills: Vec<_> = self
            .skills
            .iter()
            .filter(|((revision, _), _)| revision == source)
            .map(|((_, name), data)| ((new.clone(), name.clone()), data.clone()))
            .collect();
        self.skills.extend(skills);
        self.revisions.insert(new, revision.clone());
        resource(&revision)
    }
}

async fn route(
    State(s): State<Shared>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    assert_eq!(headers["authorization"], "Bearer mtr_test");
    assert!(!headers.contains_key("idempotency-key"));
    let mut f = s.lock().unwrap();
    let path: Vec<_> = uri
        .path()
        .trim_start_matches("/rest/v1/")
        .split('/')
        .collect();
    let json_body = || serde_json::from_slice::<Value>(&body).unwrap();
    match (method, path.as_slice()) {
        (Method::GET, ["floors"]) => page(f.floors.values().cloned()),
        (Method::POST, ["floors"]) => {
            let body = json_body();
            let (floor, rev, top) = (f.id(), f.id(), f.id());
            f.groups.insert(
                top.clone(),
                json!({
                    "id": top, "revision_id": rev, "name": body["top_group_name"],
                    "parent_group_id": null, "root_station_id": null, "position": 0
                }),
            );
            f.revisions.insert(rev.clone(), json!({
                "id": rev, "floor_id": floor, "handoff_rounds": 5, "load_on_start": [], "runtime": {}
            }));
            let out = json!({"id": floor, "name": body["name"], "default_revision_id": rev});
            f.floors.insert(floor, out.clone());
            resource(&out)
        }
        (Method::PUT, ["floors", id, "secrets", name]) => {
            assert!(f.floors.contains_key(*id));
            let body = json_body();
            let value = body["value"].as_str().unwrap();
            assert_eq!(body.as_object().unwrap().len(), 1);
            if value.ends_with('\n') {
                assert_eq!(value, "Bearer private-marker\n");
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"errors": {"value": [value]}})),
                )
                    .into_response();
            }
            f.secrets
                .insert((id.to_string(), name.to_string()), value.to_owned());
            // A stray response field must not make the CLI print a value.
            let mut row = metadata(name);
            row["value"] = json!(value);
            resource(&row)
        }
        (Method::DELETE, ["floors", id, "secrets", name]) => {
            assert!(body.is_empty());
            match f.secrets.remove(&(id.to_string(), name.to_string())) {
                Some(_) => resource(&metadata(name)),
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }
        (Method::GET, ["floors", id, "secrets"]) => secret_page(
            &uri,
            f.secrets
                .keys()
                .filter(|(floor, _)| floor == *id)
                .map(|(_, name)| metadata(name))
                .collect(),
        ),
        (Method::GET, ["revisions", id, "secret-references"]) => {
            let floor = f.revisions[*id]["floor_id"].as_str().unwrap();
            let names = ["crm-backup", "crm-token"];
            secret_page(
                &uri,
                names
                    .into_iter()
                    .map(|name| {
                        json!({
                            "name": name,
                            "set": f.secrets.contains_key(&(floor.to_owned(), name.to_owned()))
                        })
                    })
                    .collect(),
            )
        }
        (Method::GET, ["floors", id, "revisions"]) => page(
            f.revisions
                .values()
                .filter(|v| v["floor_id"] == *id)
                .cloned(),
        ),
        (Method::GET, ["revisions", id, kind @ ("groups" | "stations")]) => {
            let rows = if *kind == "groups" {
                &f.groups
            } else {
                &f.stations
            };
            page(rows.values().filter(|v| v["revision_id"] == *id).cloned())
        }
        (Method::POST, ["revisions", id, "fork"]) => f.fork(id),
        (Method::POST, ["revisions", id, "groups"]) => {
            let mut group = json_body();
            let group_id = f.id();
            group["id"] = json!(group_id);
            group["revision_id"] = json!(id);
            group["root_station_id"] = Value::Null;
            f.groups.insert(group_id, group.clone());
            resource(&group)
        }
        (Method::POST, ["revisions", id, "stations"]) => {
            if f.refuse_station {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"detail": "refused"})),
                )
                    .into_response();
            }
            let mut station = json_body();
            assert!(station["mcp_servers"].is_array());
            let sid = f.id();
            station["id"] = json!(sid);
            station["revision_id"] = json!(id);
            let group = f
                .groups
                .get_mut(station["group_id"].as_str().unwrap())
                .unwrap();
            if group["root_station_id"].is_null() {
                group["root_station_id"] = json!(sid);
            }
            f.stations.insert(sid, station.clone());
            resource(&station)
        }
        (Method::PATCH, [kind @ ("floors" | "revisions" | "groups" | "stations"), id]) => {
            let rows = match *kind {
                "floors" => &mut f.floors,
                "revisions" => &mut f.revisions,
                "groups" => &mut f.groups,
                _ => &mut f.stations,
            };
            let patch = json_body();
            if *kind == "stations" {
                if patch.get("profiles").is_some() {
                    assert!(patch["mcp_servers"].is_array());
                } else {
                    assert!(patch.get("mcp_servers").is_none());
                }
            }
            let row = rows.get_mut(*id).unwrap();
            row.as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            resource(row)
        }
        (Method::DELETE, ["groups", id]) => resource(&f.groups.remove(*id).unwrap()),
        (Method::DELETE, ["stations", id]) => {
            for group in f
                .groups
                .values_mut()
                .filter(|g| g["root_station_id"] == *id)
            {
                group["root_station_id"] = Value::Null;
            }
            resource(&f.stations.remove(*id).unwrap())
        }
        (Method::GET, ["revisions", id, "skills"]) => page(
            f.skills
                .iter()
                .filter(|((revision, _), _)| revision == id)
                .map(|((_, name), data)| json!({"name": name, "file_sha256": digest(data)})),
        ),
        (Method::POST, ["revisions", id, "skills"]) => {
            let boundary = headers["content-type"]
                .to_str()
                .unwrap()
                .strip_prefix("multipart/form-data; boundary=")
                .unwrap();
            let data = form_field(&body, boundary, "file").to_vec();
            let name = std::str::from_utf8(form_field(&body, boundary, "name")).unwrap();
            let skill = json!({"name": name, "file_sha256": digest(&data)});
            assert!(
                f.skills
                    .insert((id.to_string(), name.to_owned()), data)
                    .is_none()
            );
            f.uploads += 1;
            resource(&skill)
        }
        (Method::GET, ["revisions", id, "skills", name]) => f.skills
            [&(id.to_string(), name.to_string())]
            .clone()
            .into_response(),
        (Method::DELETE, ["revisions", id, "skills", name]) => {
            for s in f.stations.values().filter(|s| s["revision_id"] == *id) {
                assert!(!s["skills"].as_array().unwrap().contains(&json!(name)));
            }
            f.skills
                .remove(&(id.to_string(), name.to_string()))
                .unwrap();
            resource(&json!({"name": name}))
        }
        (method, path) => panic!("unexpected request {method} {path:?}"),
    }
}

fn form_field<'a>(body: &'a [u8], boundary: &str, name: &str) -> &'a [u8] {
    fn find(haystack: &[u8], needle: &[u8]) -> usize {
        haystack
            .windows(needle.len())
            .position(|w| w == needle)
            .unwrap()
    }
    let field = format!("name=\"{name}\"");
    let rest = &body[find(body, field.as_bytes())..];
    let content = &rest[find(rest, b"\r\n\r\n") + 4..];
    &content[..find(content, format!("\r\n--{boundary}").as_bytes())]
}

fn serve() -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(Fake::default()));
    let app = Router::new().fallback(route).with_state(state.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                tx.send(listener.local_addr().unwrap()).unwrap();
                axum::serve(listener, app).await.unwrap();
            });
    });
    (format!("http://{}", rx.recv().unwrap()), state)
}

fn matara_command(url: &str, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_matara"));
    command
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args(args)
        .env("MATARA_URL", url)
        .env("MATARA_TOKEN", "mtr_test");
    command
}

fn matara(url: &str, args: &[&str]) -> Output {
    matara_command(url, args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn put_file(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

const FLOOR_YAML: &str = "\
floor: Product Development
handoff_rounds: 3
load_on_start: [house-rules]
runtime:
  docker:
    image: example/runner:1
top_group:
  name: product-development
  root_station: manager
  stations:
    - name: manager
      title: Manager
      profiles:
        - name: default
          harness: claude-code
          harness_settings: {subagents: false}
          model: opus
          effort: high
          when: Real work
          cost_hint: high
          recommended: true
      skills: [house-rules]
      mcp_servers:
        - name: crm
          url: http://host.docker.internal:8787/mcp
          headers:
            Authorization: {secret: crm-token}
            X-Tenant: acme
    - name: build
      position: 1
  groups:
    - name: qa
      position: 1
      root_station: tester
      stations:
        - name: tester
";

/// A Floor folder with a Skill holding an executable script and a link.
fn floor_folder(dir: &Path) -> std::path::PathBuf {
    let root = dir.join("floor");
    put_file(&root, "floor.yaml", FLOOR_YAML);
    put_file(&root, "stations/manager/prompt.md", "You manage.\n");
    put_file(&root, "stations/manager/job.md", "Manages the Work Order");
    put_file(&root, "stations/build/prompt.md", "You build.");
    put_file(&root, "skills/house-rules/SKILL.md", "# Rules\n");
    put_file(&root, "skills/house-rules/scripts/check.sh", "#!/bin/sh\n");
    std::fs::create_dir_all(root.join("skills/house-rules/empty/child")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let d = root.join("skills/house-rules");
        std::fs::set_permissions(
            d.join("scripts/check.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        symlink("SKILL.md", d.join("rules.md")).unwrap();
    }
    root
}

fn load(url: &str, root: &Path, extra: &[&str]) -> Output {
    let mut args = vec!["floor", "load", root.to_str().unwrap()];
    args.extend_from_slice(extra);
    matara(url, &args)
}

fn success(o: Output) -> Value {
    assert!(o.status.success(), "{}", stderr(&o));
    serde_json::from_str(&stdout(&o)).unwrap()
}

fn export(url: &str, out: &Path, revision: Option<&str>) -> Value {
    let mut args = vec![
        "floor",
        "export",
        "Product Development",
        "--out",
        out.to_str().unwrap(),
    ];
    if let Some(id) = revision {
        args.extend_from_slice(&["--revision", id]);
    }
    success(matara(url, &args))
}

#[test]
fn loads_into_a_fresh_matara_and_exports_the_same_floor() {
    let (url, state) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    let first = success(load(&url, &root, &[]));
    assert_eq!(first["floor_created"], true);
    assert_eq!(first["default"], true);

    let out = dir.path().join("exported");
    assert_eq!(
        export(&url, &out, None)["revision_id"],
        first["revision_id"]
    );
    let yaml = std::fs::read_to_string(out.join("floor.yaml")).unwrap();
    for key in [
        "image: example/runner:1",
        "load_on_start:",
        "subagents: false",
        "name: qa",
        "root_station: manager",
        "secret: crm-token",
        "X-Tenant: acme",
    ] {
        assert!(yaml.contains(key), "{yaml}");
    }
    for removed in ["pull:", "floor_services:"] {
        assert!(!yaml.contains(removed), "{yaml}");
    }
    assert_eq!(yaml.matches("mcp_servers:").count(), 1);
    assert!(out.join("skills/house-rules/empty/child").is_dir());
    for path in [
        "stations/manager/job.md",
        "stations/build/prompt.md",
        "skills/house-rules/SKILL.md",
        "skills/house-rules/scripts/check.sh",
    ] {
        assert_eq!(
            std::fs::read(out.join(path)).unwrap(),
            std::fs::read(root.join(path)).unwrap()
        );
    }

    let again = success(load(&url, &out, &["--make-default"]));
    assert_eq!(again["default"], true);
    assert_eq!(again["floor_created"], false);
    assert_ne!(again["revision_id"], first["revision_id"]);
    assert_eq!(state.lock().unwrap().uploads, 1);
    assert_eq!(
        export(&url, &dir.path().join("default"), None)["revision_id"],
        again["revision_id"]
    );
}

#[test]
fn a_new_revision_is_not_the_default_without_the_flag_and_changes_are_applied() {
    let (url, state) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    let first = success(load(&url, &root, &[]));

    put_file(&root, "stations/manager/prompt.md", "You manage better.\n");
    put_file(&root, "skills/house-rules/SKILL.md", "# Updated rules\n");
    let yaml = replace_mcp_servers("")
        .replace("harness: claude-code", "harness: remote-acp")
        .replace("          harness_settings: {subagents: false}\n", "")
        .replace("    - name: build\n      position: 1\n", "")
        .replace(
            "        - name: tester\n",
            "        - name: tester\n        - name: build\n",
        );
    put_file(&root, "floor.yaml", &yaml);
    let second = success(load(&url, &root, &[]));
    assert_eq!(second["default"], false);
    let out = dir.path().join("changed");
    export(&url, &out, second["revision_id"].as_str());
    assert!(
        !std::fs::read_to_string(out.join("floor.yaml"))
            .unwrap()
            .contains("mcp_servers:")
    );
    assert_eq!(
        std::fs::read_to_string(out.join("skills/house-rules/SKILL.md")).unwrap(),
        "# Updated rules\n"
    );
    assert_eq!(
        std::fs::read_to_string(out.join("stations/manager/prompt.md")).unwrap(),
        "You manage better.\n"
    );
    assert_eq!(state.lock().unwrap().uploads, 2);
    assert_eq!(
        export(&url, &dir.path().join("default"), None)["revision_id"],
        first["revision_id"]
    );
}

#[test]
fn a_failed_load_into_a_new_floor_leaves_the_default_empty_and_a_retry_finishes_it() {
    let (url, state) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());

    state.lock().unwrap().refuse_station = true;
    let failed = load(&url, &root, &[]);
    assert!(!failed.status.success());
    assert!(stderr(&failed).contains("the default Revision is unchanged"));
    let initial =
        state.lock().unwrap().floors.values().next().unwrap()["default_revision_id"].clone();
    state.lock().unwrap().refuse_station = false;

    let loaded = success(load(&url, &root, &[]));
    assert_eq!(loaded["floor_created"], false);
    assert_eq!(loaded["default"], true);
    assert_ne!(loaded["revision_id"], initial);
}

#[test]
fn rejects_a_folder_for_an_undeclared_station_and_sends_nothing() {
    let (url, state) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    put_file(&root, "stations/ghost/prompt.md", "x");
    let o = load(&url, &root, &[]);
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("stations/ghost: no Station"),
        "{}",
        stderr(&o)
    );
    assert_eq!(state.lock().unwrap().next, 0);
}

fn replace_mcp_servers(replacement: &str) -> String {
    let (before, mcp_and_rest) = FLOOR_YAML.split_once("      mcp_servers:").unwrap();
    let (_, after) = mcp_and_rest.split_once("    - name: build").unwrap();
    format!("{before}{replacement}    - name: build{after}")
}

#[test]
fn rejects_invalid_mcp_declarations_before_connecting() {
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    let default_url = "http://host.docker.internal:8787/mcp";
    let default_ref = "{secret: crm-token}";
    for (yaml, field) in [
        (
            FLOOR_YAML.replace("name: crm", "name: matara"),
            "mcp_servers[0].name",
        ),
        (
            FLOOR_YAML.replace(default_url, "http://user@localhost/mcp"),
            "mcp_servers[0].url",
        ),
        (
            FLOOR_YAML.replace("X-Tenant: acme", "authorization: acme"),
            "mcp_servers[0].headers",
        ),
        (
            FLOOR_YAML.replace("X-Tenant: acme", "X-Tenant: 42"),
            "mcp_servers[0].headers",
        ),
        (
            FLOOR_YAML.replace("X-Tenant: acme", "X-Tenant: private-marker-café"),
            "mcp_servers[0].headers.X-Tenant",
        ),
        (
            FLOOR_YAML.replace("X-Tenant: acme", "Mcp-Session-Id: acme"),
            "mcp_servers[0].headers",
        ),
        (
            FLOOR_YAML.replace(default_ref, "{secret: crm-token, value: private-marker}"),
            "mcp_servers[0].headers",
        ),
        (
            FLOOR_YAML.replace("harness: claude-code", "harness: remote-acp"),
            "mcp_servers",
        ),
        (
            replace_mcp_servers("      mcp_servers: []\n")
                .replace("harness: claude-code", "harness: remote-acp"),
            "mcp_servers",
        ),
        (
            replace_mcp_servers("      mcp_servers: null\n"),
            "mcp_servers",
        ),
        (
            FLOOR_YAML.replace(default_url, &format!("!tag {default_url}")),
            "mcp_servers[0].url",
        ),
    ] {
        put_file(&root, "floor.yaml", &yaml);
        let out = load("unusable-address", &root, &[]);
        let error = stderr(&out);
        assert!(!out.status.success());
        assert!(
            error.contains("Station \"manager\"") && error.contains(field),
            "{error}"
        );
        assert!(!error.contains("private-marker"), "{error}");
    }
}

fn secret_input(url: &str, input: &[u8]) -> Output {
    let mut child = matara_command(
        url,
        &[
            "floor",
            "secret",
            "set",
            "Product Development",
            "crm-token",
            "--stdin",
        ],
    )
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn manages_floor_secrets_and_pages_through_named_status() {
    let (url, state) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    let yaml = FLOOR_YAML.replace(
        "X-Tenant: acme",
        "X-Tenant: acme\n            X-Fallback: {secret: crm-backup}",
    );
    put_file(&root, "floor.yaml", &yaml);
    let loaded = success(load(&url, &root, &[]));
    let floor = "Product Development";
    let id = loaded["floor_id"].as_str().unwrap();
    let revision = loaded["revision_id"].as_str().unwrap();

    let status = matara(&url, &["floor", "secret", "status", floor, "-o", "text"]);
    assert!(status.status.success(), "{}", stderr(&status));
    assert_eq!(stdout(&status), "crm-backup\tmissing\ncrm-token\tmissing\n");

    let first = secret_input(&url, "Bearer abc\tdef".as_bytes());
    assert_eq!(success(first)["data"], metadata("crm-token"));
    assert_eq!(
        state.lock().unwrap().secrets[&(id.into(), "crm-token".into())],
        "Bearer abc\tdef"
    );

    let secret = dir.path().join("header");
    std::fs::write(&secret, "Bearer replacement").unwrap();
    let file = secret.to_str().unwrap();
    let replace = matara(
        &url,
        &[
            "floor",
            "secret",
            "set",
            id,
            "crm-token",
            "--file",
            file,
            "-o",
            "text",
        ],
    );
    assert!(replace.status.success(), "{}", stderr(&replace));
    assert_eq!(stdout(&replace), format!("crm-token\t{TIMESTAMP}\n"));
    assert_eq!(
        state.lock().unwrap().secrets[&(id.into(), "crm-token".into())],
        "Bearer replacement"
    );
    success(matara(
        &url,
        &["floor", "secret", "set", id, "crm-backup", "--file", file],
    ));

    let list = success(matara(&url, &["floor", "secret", "list", id]));
    assert_eq!(
        list,
        json!({"data": [metadata("crm-backup"), metadata("crm-token")]})
    );
    let status = success(matara(
        &url,
        &["floor", "secret", "status", floor, "--revision", revision],
    ));
    assert_eq!(
        status,
        json!({"data": [
            {"name": "crm-backup", "set": true},
            {"name": "crm-token", "set": true}
        ]})
    );
    let wrong = matara(
        &url,
        &[
            "floor",
            "secret",
            "status",
            floor,
            "--revision",
            "unrelated",
        ],
    );
    assert!(!wrong.status.success() && stderr(&wrong).contains("has no Revision"));

    let deleted = success(matara(
        &url,
        &["floor", "secret", "delete", id, "crm-token"],
    ));
    assert_eq!(deleted, json!({"data": metadata("crm-token")}));
    let missing = matara(&url, &["floor", "secret", "delete", id, "crm-token"]);
    assert!(
        !missing.status.success() && stderr(&missing).contains("404"),
        "{}",
        stderr(&missing)
    );
    let status = matara(&url, &["floor", "secret", "status", floor, "-o", "text"]);
    assert!(status.status.success(), "{}", stderr(&status));
    assert_eq!(stdout(&status), "crm-backup\tset\ncrm-token\tmissing\n");
}

#[test]
fn secret_input_failures_do_not_print_values() {
    let (url, state) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    success(load(&url, &root, &[]));

    let newline = secret_input(&url, b"Bearer private-marker\n");
    assert!(
        stderr(&newline).contains("422") && stderr(&newline).contains("value"),
        "{}",
        stderr(&newline)
    );
    let non_ascii = secret_input(&url, "Bearer private-marker-é".as_bytes());
    assert!(
        stderr(&non_ascii).contains("value:") && stderr(&non_ascii).contains("ASCII"),
        "{}",
        stderr(&non_ascii)
    );
    let invalid_utf8 = secret_input(&url, b"private-marker\xff");
    assert!(
        stderr(&invalid_utf8).contains("value:") && stderr(&invalid_utf8).contains("ASCII"),
        "{}",
        stderr(&invalid_utf8)
    );

    let cmd = ["floor", "secret", "set", "Product Development", "crm-token"];
    let outcomes = [
        newline,
        non_ascii,
        invalid_utf8,
        matara(&url, &[&cmd[..], &["--stdin", "private-marker"]].concat()),
        matara(&url, &[&cmd[..], &["--stdin=private-marker"]].concat()),
        matara(
            &url,
            &[&cmd[..], &["--stdin", "-o", "private-marker"]].concat(),
        ),
        matara(&url, &[&cmd[..], &["--stdin", "--file", "unused"]].concat()),
        matara(&url, &cmd),
    ];
    for outcome in outcomes {
        assert!(!outcome.status.success());
        assert!(stdout(&outcome).is_empty());
        assert!(
            !stderr(&outcome).contains("private-marker"),
            "{}",
            stderr(&outcome)
        );
    }
    assert!(state.lock().unwrap().secrets.is_empty());
}
