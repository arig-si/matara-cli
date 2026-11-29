//! `matara floor load` and `matara floor export` against a small fake Matara that keeps Floors, Revisions, Station
//! Groups, Stations, Skills and Files in memory.

use std::{
    collections::HashMap,
    path::Path,
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path as UrlPath, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{get, patch, post, put},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Default)]
struct Fake {
    n: u64,
    floors: Vec<Value>,
    revisions: Vec<Value>,
    groups: Vec<Value>,
    stations: Vec<Value>,
    skills: Vec<Value>,
    files: HashMap<String, Vec<u8>>,
    /// `(method, path, Idempotency-Key, body)` of every write received.
    writes: Vec<(String, String, String, Value)>,
    /// `(path, Content-Type)` of every upload.
    uploads: Vec<(String, String)>,
    redirect: bool,
    /// Refuse creating a Station of this name.
    refuse_station: Option<String>,
    /// Store Stations without their `job`, so the read-back differs.
    drop_job: bool,
}

type Shared = Arc<Mutex<Fake>>;

impl Fake {
    fn id(&mut self) -> String {
        self.n += 1;
        format!("01900000-0000-7000-8000-{:012x}", self.n)
    }
}

fn problem(status: StatusCode, detail: &str) -> Response {
    (
        status,
        [("content-type", "application/problem+json")],
        json!({"status": status.as_u16(), "code": "refused", "detail": detail}).to_string(),
    )
        .into_response()
}

fn find(list: &[Value], id: &str) -> Option<usize> {
    list.iter().position(|v| v["id"] == id)
}

fn merge(target: &mut Value, patch: &Value) {
    for (k, v) in patch.as_object().unwrap() {
        target[k] = v.clone();
    }
}

fn tree(f: &Fake, rev: &str) -> Value {
    let mut r = f.revisions[find(&f.revisions, rev).unwrap()].clone();
    let groups: Vec<&Value> = f
        .groups
        .iter()
        .filter(|g| g["floor_revision_id"] == rev)
        .collect();
    let stations: Vec<&Value> = f
        .stations
        .iter()
        .filter(|s| s["floor_revision_id"] == rev)
        .collect();
    r["groups"] = json!(groups);
    r["stations"] = json!(stations);
    r
}

/// Records a write and demands its Idempotency-Key.
#[allow(clippy::result_large_err)]
fn record(
    f: &mut Fake,
    method: &str,
    path: &str,
    h: &HeaderMap,
    body: &Value,
) -> Result<(), Response> {
    let key = h
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if key.is_empty() {
        return Err(problem(
            StatusCode::BAD_REQUEST,
            "an Idempotency-Key is required",
        ));
    }
    f.writes
        .push((method.into(), path.into(), key.into(), body.clone()));
    Ok(())
}

fn authed(h: &HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer mtr_test")
}

async fn list_floors(State(s): State<Shared>, h: HeaderMap) -> Response {
    if !authed(&h) {
        return problem(StatusCode::UNAUTHORIZED, "no");
    }
    let f = s.lock().unwrap();
    if f.redirect {
        return Redirect::temporary("https://elsewhere.example/rest/v1/floors").into_response();
    }
    Json(json!({"data": f.floors, "next_cursor": null})).into_response()
}

async fn create_floor(State(s): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(&mut f, "POST", "/floors", &h, &b) {
        return e;
    }
    let (floor, rev, top) = (f.id(), f.id(), f.id());
    f.groups.push(
        json!({"id": top, "name": b["top_group_name"], "floor_revision_id": rev,
        "parent_group_id": null, "root_station_id": null, "position": 0}),
    );
    f.revisions.push(
        json!({"id": rev, "floor_id": floor, "top_group_id": top, "handoff_rounds": 5,
        "load_on_start": [], "runtime": {}}),
    );
    let out = json!({"id": floor, "name": b["name"], "default_revision_id": rev});
    f.floors.push(out.clone());
    (StatusCode::CREATED, Json(out)).into_response()
}

async fn patch_floor(
    State(s): State<Shared>,
    UrlPath(id): UrlPath<String>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(&mut f, "PATCH", &format!("/floors/{id}"), &h, &b) {
        return e;
    }
    let i = find(&f.floors, &id).unwrap();
    merge(&mut f.floors[i], &b);
    Json(f.floors[i].clone()).into_response()
}

async fn fork(State(s): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(&mut f, "POST", "/floor_revisions", &h, &b) {
        return e;
    }
    let from = b["from_revision_id"].as_str().unwrap().to_owned();
    let Some(i) = find(&f.revisions, &from) else {
        return problem(StatusCode::NOT_FOUND, "no such Revision");
    };
    let new = f.id();
    let mut ids: HashMap<String, String> = HashMap::new();
    let mut rev = f.revisions[i].clone();
    for list in ["groups", "stations"] {
        let source: Vec<Value> = if list == "groups" {
            f.groups.clone()
        } else {
            f.stations.clone()
        };
        for v in source.iter().filter(|v| v["floor_revision_id"] == from) {
            let id = f.id();
            ids.insert(v["id"].as_str().unwrap().to_owned(), id);
        }
    }
    let map = |v: &Value, ids: &HashMap<String, String>| {
        v.as_str().map_or(Value::Null, |s| json!(ids[s]))
    };
    for g in f
        .groups
        .clone()
        .iter()
        .filter(|g| g["floor_revision_id"] == from)
    {
        let mut c = g.clone();
        c["id"] = json!(ids[g["id"].as_str().unwrap()]);
        c["floor_revision_id"] = json!(new);
        c["parent_group_id"] = map(&g["parent_group_id"], &ids);
        c["root_station_id"] = map(&g["root_station_id"], &ids);
        f.groups.push(c);
    }
    for st in f
        .stations
        .clone()
        .iter()
        .filter(|s| s["floor_revision_id"] == from)
    {
        let mut c = st.clone();
        c["id"] = json!(ids[st["id"].as_str().unwrap()]);
        c["floor_revision_id"] = json!(new);
        c["group_id"] = map(&st["group_id"], &ids);
        f.stations.push(c);
    }
    for sk in f
        .skills
        .clone()
        .iter()
        .filter(|s| s["floor_revision_id"] == from)
    {
        let mut c = sk.clone();
        c["id"] = json!(f.id());
        c["floor_revision_id"] = json!(new);
        f.skills.push(c);
    }
    rev["id"] = json!(new);
    rev["top_group_id"] = json!(ids[rev["top_group_id"].as_str().unwrap()]);
    f.revisions.push(rev);
    (StatusCode::CREATED, Json(tree(&f, &new))).into_response()
}

async fn get_revision(State(s): State<Shared>, UrlPath(id): UrlPath<String>) -> Response {
    let f = s.lock().unwrap();
    match find(&f.revisions, &id) {
        Some(_) => Json(tree(&f, &id)).into_response(),
        None => problem(StatusCode::NOT_FOUND, "no such Revision"),
    }
}

async fn patch_revision(
    State(s): State<Shared>,
    UrlPath(id): UrlPath<String>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(&mut f, "PATCH", &format!("/floor_revisions/{id}"), &h, &b) {
        return e;
    }
    let i = find(&f.revisions, &id).unwrap();
    merge(&mut f.revisions[i], &b);
    Json(tree(&f, &id)).into_response()
}

async fn create_group(State(s): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(&mut f, "POST", "/station_groups", &h, &b) {
        return e;
    }
    let parent = b["parent_group_id"].as_str().unwrap();
    let rev = f.groups[find(&f.groups, parent).unwrap()]["floor_revision_id"].clone();
    let g = json!({"id": f.id(), "name": b["name"], "floor_revision_id": rev, "parent_group_id": parent,
        "root_station_id": null, "position": b["position"]});
    f.groups.push(g.clone());
    (StatusCode::CREATED, Json(g)).into_response()
}

async fn patch_group(
    State(s): State<Shared>,
    UrlPath(id): UrlPath<String>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(&mut f, "PATCH", &format!("/station_groups/{id}"), &h, &b) {
        return e;
    }
    let i = find(&f.groups, &id).unwrap();
    merge(&mut f.groups[i], &b);
    Json(f.groups[i].clone()).into_response()
}

async fn delete_group(
    State(s): State<Shared>,
    UrlPath(id): UrlPath<String>,
    h: HeaderMap,
) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(
        &mut f,
        "DELETE",
        &format!("/station_groups/{id}"),
        &h,
        &Value::Null,
    ) {
        return e;
    }
    f.groups.retain(|g| g["id"] != id);
    StatusCode::NO_CONTENT.into_response()
}

async fn create_station(State(s): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(&mut f, "POST", "/stations", &h, &b) {
        return e;
    }
    if f.refuse_station.as_deref() == b["name"].as_str() {
        return problem(StatusCode::UNPROCESSABLE_ENTITY, "refused");
    }
    let gi = find(&f.groups, b["group_id"].as_str().unwrap()).unwrap();
    let rev = f.groups[gi]["floor_revision_id"].clone();
    let mut st = b.clone();
    if f.drop_job {
        st["job"] = Value::Null;
    }
    st["id"] = json!(f.id());
    st["floor_revision_id"] = rev;
    if st["profiles"].is_null() {
        st["profiles"] = json!([]);
    }
    f.stations.push(st.clone());
    if f.groups[gi]["root_station_id"].is_null() {
        f.groups[gi]["root_station_id"] = st["id"].clone();
    }
    (StatusCode::CREATED, Json(st)).into_response()
}

async fn patch_station(
    State(s): State<Shared>,
    UrlPath(id): UrlPath<String>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(&mut f, "PATCH", &format!("/stations/{id}"), &h, &b) {
        return e;
    }
    let i = find(&f.stations, &id).unwrap();
    merge(&mut f.stations[i], &b);
    if f.drop_job {
        f.stations[i]["job"] = Value::Null;
    }
    Json(f.stations[i].clone()).into_response()
}

async fn delete_station(
    State(s): State<Shared>,
    UrlPath(id): UrlPath<String>,
    h: HeaderMap,
) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(
        &mut f,
        "DELETE",
        &format!("/stations/{id}"),
        &h,
        &Value::Null,
    ) {
        return e;
    }
    f.stations.retain(|st| st["id"] != id);
    StatusCode::NO_CONTENT.into_response()
}

async fn list_skills(
    State(s): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let f = s.lock().unwrap();
    let rev = q.get("floor_revision_id");
    let data: Vec<&Value> = f
        .skills
        .iter()
        .filter(|k| Some(k["floor_revision_id"].as_str().unwrap()) == rev.map(String::as_str))
        .collect();
    Json(json!({"data": data, "next_cursor": null}))
}

fn skill_out(f: &Fake, rev: &str, name: &str, sha: &str) -> Value {
    let floor = f.revisions[find(&f.revisions, rev).unwrap()]["floor_id"].clone();
    json!({"id": "", "floor_revision_id": rev, "floor_id": floor, "name": name,
        "archive": {"sha256": sha, "size": f.files[sha].len(), "media_type": "application/gzip"}})
}

async fn create_skill(State(s): State<Shared>, h: HeaderMap, Json(b): Json<Value>) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(&mut f, "POST", "/skills", &h, &b) {
        return e;
    }
    let sha = b["archive_sha256"].as_str().unwrap();
    if !f.files.contains_key(sha) {
        return problem(StatusCode::UNPROCESSABLE_ENTITY, "unknown archive");
    }
    let mut sk = skill_out(
        &f,
        b["floor_revision_id"].as_str().unwrap(),
        b["name"].as_str().unwrap(),
        sha,
    );
    sk["id"] = json!(f.id());
    f.skills.push(sk.clone());
    (StatusCode::CREATED, Json(sk)).into_response()
}

async fn patch_skill(
    State(s): State<Shared>,
    UrlPath(id): UrlPath<String>,
    h: HeaderMap,
    Json(b): Json<Value>,
) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(&mut f, "PATCH", &format!("/skills/{id}"), &h, &b) {
        return e;
    }
    let i = find(&f.skills, &id).unwrap();
    let (rev, name) = (
        f.skills[i]["floor_revision_id"].clone(),
        f.skills[i]["name"].clone(),
    );
    let mut sk = skill_out(
        &f,
        rev.as_str().unwrap(),
        name.as_str().unwrap(),
        b["archive_sha256"].as_str().unwrap(),
    );
    sk["id"] = json!(id);
    f.skills[i] = sk.clone();
    Json(sk).into_response()
}

async fn delete_skill(
    State(s): State<Shared>,
    UrlPath(id): UrlPath<String>,
    h: HeaderMap,
) -> Response {
    let mut f = s.lock().unwrap();
    if let Err(e) = record(&mut f, "DELETE", &format!("/skills/{id}"), &h, &Value::Null) {
        return e;
    }
    f.skills.retain(|k| k["id"] != id);
    StatusCode::NO_CONTENT.into_response()
}

async fn upload(
    State(s): State<Shared>,
    UrlPath((floor, sha)): UrlPath<(String, String)>,
    h: HeaderMap,
    body: Bytes,
) -> Response {
    let got: String = Sha256::digest(&body)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if got != sha {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the content does not hash to the sha256",
        );
    }
    let mut f = s.lock().unwrap();
    let content_type = h
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if let Err(e) = record(
        &mut f,
        "PUT",
        &format!("/floors/{floor}/files/{sha}"),
        &h,
        &Value::Null,
    ) {
        return e;
    }
    f.uploads
        .push((format!("/floors/{floor}/files/{sha}"), content_type));
    f.files.insert(sha.clone(), body.to_vec());
    (
        StatusCode::CREATED,
        Json(json!({"kind": "file", "sha256": sha})),
    )
        .into_response()
}

async fn content(
    State(s): State<Shared>,
    UrlPath((_, sha)): UrlPath<(String, String)>,
) -> Response {
    match s.lock().unwrap().files.get(&sha) {
        Some(b) => b.clone().into_response(),
        None => problem(StatusCode::NOT_FOUND, "no such File"),
    }
}

fn serve() -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(Fake::default()));
    let app = Router::new()
        .route("/rest/v1/floors", get(list_floors).post(create_floor))
        .route("/rest/v1/floors/{id}", patch(patch_floor))
        .route("/rest/v1/floor_revisions", post(fork))
        .route(
            "/rest/v1/floor_revisions/{id}",
            get(get_revision).patch(patch_revision),
        )
        .route("/rest/v1/station_groups", post(create_group))
        .route(
            "/rest/v1/station_groups/{id}",
            patch(patch_group).delete(delete_group),
        )
        .route("/rest/v1/stations", post(create_station))
        .route(
            "/rest/v1/stations/{id}",
            patch(patch_station).delete(delete_station),
        )
        .route("/rest/v1/skills", get(list_skills).post(create_skill))
        .route(
            "/rest/v1/skills/{id}",
            patch(patch_skill).delete(delete_skill),
        )
        .route("/rest/v1/floors/{floor}/files/{sha}", put(upload))
        .route("/rest/v1/floors/{floor}/files/{sha}/content", get(content))
        .with_state(state.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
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
    pull: {always: true}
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

fn read_tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<_> = walkdir::WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| !e.file_type().is_dir())
        .map(|e| {
            let rel = e.path().strip_prefix(root).unwrap().display().to_string();
            let bytes = if e.path_is_symlink() {
                std::fs::read_link(e.path())
                    .unwrap()
                    .display()
                    .to_string()
                    .into_bytes()
            } else {
                std::fs::read(e.path()).unwrap()
            };
            (rel, bytes)
        })
        .collect();
    out.retain(|(rel, _)| rel != "floor.yaml");
    out
}

#[test]
fn loads_into_a_fresh_matara_and_exports_the_same_floor() {
    let (url, s) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());

    let o = load(&url, &root, &[]);
    assert!(o.status.success(), "{}", stderr(&o));
    let done: Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(done["floor"], "Product Development");
    assert_eq!(done["floor_created"], true);
    assert_eq!(done["default"], true);

    {
        let f = s.lock().unwrap();
        // Create the Floor with its top group's name, then fill its first Revision; nothing is forked.
        assert_eq!(f.writes[0].0, "POST");
        assert_eq!(f.writes[0].1, "/floors");
        assert_eq!(
            f.writes[0].3,
            json!({"name": "Product Development", "top_group_name": "product-development"})
        );
        // The new Floor's empty first Revision is forked and filled, and made the default only at the end.
        assert_eq!(
            f.writes
                .iter()
                .filter(|w| w.1 == "/floor_revisions")
                .count(),
            1
        );
        let last = f.writes.last().unwrap();
        assert!(
            last.0 == "PATCH" && last.1.starts_with("/floors/"),
            "{last:?}"
        );
        // Every write has its own Idempotency-Key.
        let keys: std::collections::HashSet<_> = f.writes.iter().map(|w| &w.2).collect();
        assert_eq!(keys.len(), f.writes.len());
        // The Revision's settings, the `runtime` block untouched.
        let (_, _, _, body) = f
            .writes
            .iter()
            .find(|w| w.1.starts_with("/floor_revisions/"))
            .unwrap();
        assert_eq!(
            body,
            &json!({"handoff_rounds": 3, "load_on_start": ["house-rules"],
                "runtime": {"docker": {"image": "example/runner:1", "pull": {"always": true}}}})
        );
        assert_eq!(
            f.revisions[1]["runtime"]["docker"]["image"],
            "example/runner:1"
        );
        // A Skill is uploaded as gzip by its sha256, before the Skill that names it.
        assert_eq!(f.uploads.len(), 1);
        assert_eq!(f.uploads[0].1, "application/gzip");
        let (up, sk) = (
            f.writes.iter().position(|w| w.0 == "PUT").unwrap(),
            f.writes.iter().position(|w| w.1 == "/skills").unwrap(),
        );
        assert!(up < sk && sk < f.writes.iter().position(|w| w.1 == "/stations").unwrap());
        // A Station's text comes from its files, and an absent one clears.
        let build = f.stations.iter().find(|s| s["name"] == "build").unwrap();
        assert_eq!(build["prompt"], "You build.");
        assert_eq!(build["job"], Value::Null);
    }

    let out = dir.path().join("exported");
    let o = matara(
        &url,
        &[
            "floor",
            "export",
            "Product Development",
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(read_tree(&out), read_tree(&root));
    let yaml = std::fs::read_to_string(out.join("floor.yaml")).unwrap();
    assert!(
        yaml.contains("floor: Product Development") && !yaml.contains("revision:"),
        "{yaml}"
    );

    // The exported folder loads again, as a new Revision of the same Floor, and exports to the same folder.
    let o = load(&url, &out, &["--make-default"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let again: Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(again["floor_created"], false);
    assert_eq!(again["floor_id"], done["floor_id"]);
    assert_ne!(again["revision_id"], done["revision_id"]);
    let f = s.lock().unwrap();
    assert_eq!(f.floors.len(), 1);
    assert_eq!(f.floors[0]["default_revision_id"], again["revision_id"]);
    // The Skill's files did not change, so nothing was uploaded or patched again.
    assert_eq!(f.uploads.len(), 1);
    assert!(f.writes.iter().all(|w| !w.1.starts_with("/skills/")));
    drop(f);
    let second = dir.path().join("second");
    let rev = again["revision_id"].as_str().unwrap();
    let o = matara(
        &url,
        &[
            "floor",
            "export",
            "Product Development",
            "--revision",
            rev,
            "--out",
            second.to_str().unwrap(),
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(read_tree(&second), read_tree(&root));
    let strip = |p: &Path| {
        std::fs::read_to_string(p.join("floor.yaml"))
            .unwrap()
            .lines()
            .skip(1)
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(strip(&second), strip(&out));
}

#[test]
fn a_new_revision_is_not_the_default_without_the_flag_and_changes_are_applied() {
    let (url, s) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    let first: Value = serde_json::from_str(&stdout(&load(&url, &root, &[]))).unwrap();

    // Change a prompt, drop a Station and a Skill's file, move a Station to another group, add a group.
    put_file(&root, "stations/manager/prompt.md", "You manage better.\n");
    std::fs::remove_dir_all(root.join("stations/build")).unwrap();
    std::fs::remove_file(root.join("skills/house-rules/scripts/check.sh")).unwrap();
    let yaml = FLOOR_YAML
        .replace("    - name: build\n      position: 1\n", "")
        .replace("      stations:\n        - name: tester\n", "      stations:\n        - name: tester\n        - name: build\n      groups:\n        - name: deep\n          root_station: scout\n          stations: [{name: scout}]\n");
    put_file(&root, "floor.yaml", &yaml);
    put_file(&root, "stations/build/prompt.md", "You build elsewhere.");
    put_file(&root, "stations/scout/prompt.md", "You scout.");

    let o = load(&url, &root, &[]);
    assert!(o.status.success(), "{}", stderr(&o));
    let second: Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(second["default"], false);
    {
        let f = s.lock().unwrap();
        assert_eq!(f.floors[0]["default_revision_id"], first["revision_id"]);
        // The fork came from the default Revision.
        let fork = f
            .writes
            .iter()
            .rev()
            .find(|w| w.1 == "/floor_revisions")
            .unwrap();
        assert_eq!(fork.3, json!({"from_revision_id": first["revision_id"]}));
        assert_eq!(
            f.writes
                .iter()
                .filter(|w| w.0 == "PATCH" && w.1.starts_with("/floors/"))
                .count(),
            1
        ); // the first load only
    }
    let out = dir.path().join("out");
    let rev = second["revision_id"].as_str().unwrap();
    let o = matara(
        &url,
        &[
            "floor",
            "export",
            "Product Development",
            "--revision",
            rev,
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(read_tree(&out), read_tree(&root));
    let text = std::fs::read_to_string(out.join("floor.yaml")).unwrap();
    assert!(
        text.contains("name: deep") && text.contains("name: build"),
        "{text}"
    );

    // The first Revision is as it was.
    let old = dir.path().join("old");
    let o = matara(
        &url,
        &[
            "floor",
            "export",
            "Product Development",
            "--out",
            old.to_str().unwrap(),
        ],
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(
        std::fs::read_to_string(old.join("stations/manager/prompt.md")).unwrap() == "You manage.\n"
    );
}

#[test]
fn refuses_a_folder_in_the_old_shape_before_it_needs_an_address() {
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    put_file(
        &root,
        "floor.yaml",
        &FLOOR_YAML.replace(
            "floor: Product Development\nhandoff_rounds: 3\nload_on_start: [house-rules]\n",
            "floor:\n  name: Product Development\nrevision:\n  handoff_rounds: 3\n",
        ),
    );
    // No address, no token: the folder is refused first.
    let o = Command::new(env!("CARGO_BIN_EXE_matara"))
        .env("MATARA_CONFIG", "/nonexistent/matara.yaml")
        .args(["floor", "load", root.to_str().unwrap()])
        .env_remove("MATARA_URL")
        .env_remove("MATARA_TOKEN")
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("not a valid Floor folder") && stderr(&o).contains("floor.yaml"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn lists_every_problem_of_a_folder_and_sends_nothing() {
    let (url, s) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    put_file(&root, "stations/ghost/prompt.md", "x");
    put_file(&root, "stations/manager/notes.md", "x");
    put_file(&root, "stations/build/job.md", &"j".repeat(501));
    put_file(&root, "skills/Bad_Name/SKILL.md", "x");
    put_file(
        &root,
        "floor.yaml",
        &FLOOR_YAML
            .replace("skills: [house-rules]", "skills: [missing]")
            .replace("recommended: true", "recommended: false")
            .replace("handoff_rounds: 3", "handoff_rounds: -1"),
    );
    let o = load(&url, &root, &[]);
    assert!(!o.status.success());
    let e = stderr(&o);
    for want in [
        "handoff_rounds: an integer >= 0",
        "exactly one must be recommended",
        "\"missing\" has no folder skills/missing/",
        "stations/ghost: no Station of that name",
        "stations/manager/notes.md: only prompt.md and job.md",
        "stations/build/job.md: 501 characters, at most 500",
        "skills/Bad_Name: the Skill name must be a Key",
    ] {
        assert!(e.contains(want), "{want}\n{e}");
    }
    assert!(s.lock().unwrap().writes.is_empty());
}

#[test]
fn refuses_a_skill_that_leaves_its_folder() {
    let (url, s) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../../floor.yaml", root.join("skills/house-rules/out.md"))
            .unwrap();
        let o = load(&url, &root, &[]);
        assert!(!o.status.success());
        assert!(
            stderr(&o).contains("out.md: symlink that points outside"),
            "{}",
            stderr(&o)
        );
        assert!(s.lock().unwrap().writes.is_empty());
    }
}

#[test]
fn does_not_follow_a_redirect() {
    let (url, s) = serve();
    s.lock().unwrap().redirect = true;
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    let o = load(&url, &root, &[]);
    assert!(!o.status.success());
    let e = stderr(&o);
    assert!(
        e.contains("redirects to https://elsewhere.example") && e.contains("--url"),
        "{e}"
    );
}

#[test]
fn refuses_plain_http_except_to_this_machine() {
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    let o = load("http://matara.example.com", &root, &[]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("use https://"), "{}", stderr(&o));
}

#[test]
fn from_revision_needs_a_floor_that_exists_and_export_wants_an_empty_folder() {
    let (url, s) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    let o = load(
        &url,
        &root,
        &["--from-revision", "01900000-0000-7000-8000-0000000000aa"],
    );
    assert!(!o.status.success());
    assert!(stderr(&o).contains("no Floor named"), "{}", stderr(&o));
    assert!(s.lock().unwrap().writes.is_empty());

    assert!(load(&url, &root, &[]).status.success());
    let full = dir.path().join("full");
    put_file(&full, "x", "x");
    let o = matara(
        &url,
        &[
            "floor",
            "export",
            "Product Development",
            "--out",
            full.to_str().unwrap(),
        ],
    );
    assert!(!o.status.success());
    assert!(stderr(&o).contains("not an empty folder"), "{}", stderr(&o));
    let o = matara(
        &url,
        &[
            "floor",
            "export",
            "Nope",
            "--out",
            dir.path().join("o").to_str().unwrap(),
        ],
    );
    assert!(stderr(&o).contains("no Floor is named"), "{}", stderr(&o));
}

fn the_default(f: &Fake) -> Value {
    f.floors[0]["default_revision_id"].clone()
}

#[test]
fn a_failed_load_into_a_new_floor_leaves_the_default_empty_and_a_retry_finishes_it() {
    let (url, s) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    s.lock().unwrap().refuse_station = Some("build".into());
    let o = load(&url, &root, &[]);
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("default Revision is unchanged"),
        "{}",
        stderr(&o)
    );
    let first = {
        let f = s.lock().unwrap();
        let d = the_default(&f);
        assert!(f.stations.iter().all(|st| st["floor_revision_id"] != d));
        assert!(
            f.writes
                .iter()
                .all(|w| w.1 != "/floors/".to_owned() + f.floors[0]["id"].as_str().unwrap())
        );
        d
    };
    s.lock().unwrap().refuse_station = None;
    let o = load(&url, &root, &[]);
    assert!(o.status.success(), "{}", stderr(&o));
    let done: Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(done["floor_created"], false);
    assert_eq!(done["default"], true);
    let f = s.lock().unwrap();
    assert_eq!(f.floors.len(), 1);
    assert_ne!(the_default(&f), first);
    assert_eq!(the_default(&f), done["revision_id"]);
}

#[test]
fn make_default_patches_the_floor_and_its_absence_does_not() {
    let (url, s) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    assert!(load(&url, &root, &[]).status.success());
    let o = load(&url, &root, &["--make-default"]);
    assert!(o.status.success(), "{}", stderr(&o));
    let done: Value = serde_json::from_str(&stdout(&o)).unwrap();
    let f = s.lock().unwrap();
    let patch = f
        .writes
        .iter()
        .rev()
        .find(|w| w.1.starts_with("/floors/") && w.0 == "PATCH")
        .unwrap();
    assert_eq!(patch.3, json!({"default_revision_id": done["revision_id"]}));
}

#[test]
fn a_read_back_that_differs_is_listed_and_not_made_default() {
    let (url, s) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    assert!(load(&url, &root, &[]).status.success());
    let before = the_default(&s.lock().unwrap());
    s.lock().unwrap().drop_job = true;
    let o = load(&url, &root, &["--make-default"]);
    assert!(!o.status.success());
    let e = stderr(&o);
    assert!(
        e.contains("does not match the folder") && e.contains("station manager.job"),
        "{e}"
    );
    assert!(e.contains("default Revision was not changed"), "{e}");
    assert_eq!(the_default(&s.lock().unwrap()), before);
}

#[test]
fn several_floors_with_one_name_are_told_apart_by_id() {
    let (url, s) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    assert!(load(&url, &root, &[]).status.success());
    let dup = {
        let mut f = s.lock().unwrap();
        let mut d = f.floors[0].clone();
        d["id"] = json!(f.id());
        f.floors.push(d.clone());
        d
    };
    let o = load(&url, &root, &[]);
    assert!(
        !o.status.success() && stderr(&o).contains("--floor"),
        "{}",
        stderr(&o)
    );
    let o = load(&url, &root, &["--floor", dup["id"].as_str().unwrap()]);
    assert!(
        o.status.success() || stderr(&o).contains("belongs to another"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn export_writes_nothing_when_a_skill_is_refused() {
    use std::io::Write;
    let (url, s) = serve();
    let dir = tempfile::tempdir().unwrap();
    let root = floor_folder(dir.path());
    assert!(load(&url, &root, &[]).status.success());
    // Replace the Skill's archive with one holding a link out of the folder.
    let gz = flate2::GzBuilder::new().write(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Symlink);
    h.set_size(0);
    tar.append_link(&mut h, "SKILL.md", "../../etc/passwd")
        .unwrap();
    let mut gz = tar.into_inner().unwrap();
    gz.flush().unwrap();
    let bytes = gz.finish().unwrap();
    let sha: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    {
        let mut f = s.lock().unwrap();
        f.files.insert(sha.clone(), bytes);
        f.skills[0]["archive"]["sha256"] = json!(sha);
    }
    let out = dir.path().join("out");
    let o = matara(
        &url,
        &[
            "floor",
            "export",
            "Product Development",
            "--out",
            out.to_str().unwrap(),
        ],
    );
    assert!(!o.status.success());
    assert!(!out.exists(), "{}", stderr(&o));
}
