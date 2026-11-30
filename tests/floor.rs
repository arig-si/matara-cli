//! Floor commands against the Phoenix REST resource shapes.

use std::{
    collections::BTreeMap,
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
}

type Shared = Arc<Mutex<Fake>>;

fn page(data: impl Iterator<Item = Value>) -> Response {
    Json(json!({"data": data.collect::<Vec<_>>(), "next_after": null})).into_response()
}

fn resource(data: &Value) -> Response {
    Json(json!({"data": data})).into_response()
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
            let row = rows.get_mut(*id).unwrap();
            row.as_object_mut()
                .unwrap()
                .extend(json_body().as_object().unwrap().clone());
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

fn matara(url: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args(args)
        .env("MATARA_URL", url)
        .env("MATARA_TOKEN", "mtr_test")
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
    ] {
        assert!(yaml.contains(key), "{yaml}");
    }
    for removed in ["pull:", "floor_services:"] {
        assert!(!yaml.contains(removed), "{yaml}");
    }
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
    let yaml = FLOOR_YAML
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
