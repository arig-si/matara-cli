//! A Floor definition: one Floor Revision as a folder (`floor.yaml`, `stations/<name>/{prompt,job}.md`,
//! `skills/<name>/`). Read and checked from a folder, written to one, read from Matara, and compared.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{
    api::Client,
    archive::{self, Entry, Files, ignorable, sha256_hex},
};

pub const MAX_PROMPT: usize = 10_000;
pub const MAX_JOB: usize = 500;
pub const MAX_TITLE: usize = 200;
const MAX_JSON: usize = 65_536;

fn five() -> i64 {
    5
}

fn no_object() -> Value {
    Value::Object(Map::new())
}

fn is_no_object(v: &Value) -> bool {
    v.as_object().is_some_and(Map::is_empty)
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// What `floor.yaml` says. Every key is Matara's own name for it; an unknown key is an error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloorFile {
    /// The name of the Floor the Revision is loaded into.
    pub floor: String,
    #[serde(default = "five")]
    pub handoff_rounds: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub load_on_start: Vec<String>,
    /// Settings of the components that run the Floor, by component name, stored on the Revision as they are.
    #[serde(default = "no_object", skip_serializing_if = "is_no_object")]
    pub runtime: Value,
    pub top_group: Group,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub name: String,
    #[serde(default)]
    pub position: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_station: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stations: Vec<Station>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<Group>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Station {
    pub name: String,
    #[serde(default)]
    pub position: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// From `stations/<name>/job.md`.
    #[serde(skip)]
    pub job: Option<String>,
    /// From `stations/<name>/prompt.md`.
    #[serde(skip)]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<Profile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    pub harness: String,
    #[serde(default = "no_object", skip_serializing_if = "is_no_object")]
    pub harness_settings: Value,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub when: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_hint: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub recommended: bool,
}

/// A Floor Revision: `floor.yaml`, the Stations' texts and the Skills' files.
#[derive(Debug, Clone, PartialEq)]
pub struct FloorDef {
    pub file: FloorFile,
    pub skills: BTreeMap<String, Files>,
}

impl Group {
    fn sorted(&self) -> Vec<&Group> {
        let mut v: Vec<&Group> = self.groups.iter().collect();
        v.sort_by(|a, b| (a.position, &a.name).cmp(&(b.position, &b.name)));
        v
    }

    /// `(group, parent group name)`, depth first, parents first.
    fn walk<'a>(&'a self, parent: Option<&'a str>, out: &mut Vec<(&'a Group, Option<&'a str>)>) {
        out.push((self, parent));
        for g in self.sorted() {
            g.walk(Some(&self.name), out);
        }
    }
}

impl FloorDef {
    pub fn all_groups(&self) -> Vec<(&Group, Option<&str>)> {
        let mut out = Vec::new();
        self.file.top_group.walk(None, &mut out);
        out
    }

    /// Each Station with the name of its group.
    pub fn stations(&self) -> BTreeMap<&str, (&Station, &str)> {
        self.all_groups()
            .into_iter()
            .flat_map(|(g, _)| {
                g.stations
                    .iter()
                    .map(move |s| (s.name.as_str(), (s, g.name.as_str())))
            })
            .collect()
    }
}

/// A Key: `^[a-z][a-z0-9-]*$`, at most 64 characters.
pub fn is_key(k: &str) -> bool {
    k.len() <= 64
        && k.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && k.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

// ------------------------------------------------------------------ reading a folder

/// Reads and checks a Floor folder. The error lists every problem found.
pub fn read_directory(root: &Path) -> Result<FloorDef, Vec<String>> {
    let yaml = root.join("floor.yaml");
    if !yaml.is_file() {
        return Err(vec![format!("{}: floor.yaml is missing", root.display())]);
    }
    let text = std::fs::read(&yaml)
        .map_err(|e| vec![format!("floor.yaml: {e}")])
        .and_then(|b| String::from_utf8(b).map_err(|_| vec!["floor.yaml: not UTF-8".to_owned()]))?;
    let mut file: FloorFile =
        serde_norway::from_str(&text).map_err(|e| vec![format!("floor.yaml: {e}")])?;

    let mut problems = Vec::new();
    let skills = read_skills(root, &mut problems);
    check_file(&file, &mut problems);
    let skill_names: BTreeSet<&str> = skills.keys().map(String::as_str).collect();
    let mut station_names = BTreeSet::new();
    let mut group_names = BTreeSet::new();
    read_group(
        &mut file.top_group,
        "top_group",
        root,
        &skill_names,
        &mut station_names,
        &mut group_names,
        &mut problems,
    );

    let dir = root.join("stations");
    if dir.exists() {
        match sorted_children(&dir) {
            Err(e) => problems.push(format!("stations: {e}")),
            Ok(children) => {
                for (name, path) in children {
                    if ignorable(&name) {
                        continue;
                    }
                    let kind = std::fs::symlink_metadata(&path).map(|m| m.file_type());
                    if !kind.as_ref().is_ok_and(|k| k.is_dir()) {
                        problems.push(format!(
                            "stations/{name}: only station folders belong under stations/"
                        ));
                    } else if !station_names.contains(&name) {
                        problems.push(format!(
                            "stations/{name}: no Station of that name in floor.yaml"
                        ));
                    } else if let Ok(files) = sorted_children(&path) {
                        for (f, fpath) in files {
                            let plain =
                                std::fs::symlink_metadata(&fpath).is_ok_and(|m| m.is_file());
                            if !ignorable(&f)
                                && (!matches!(f.as_str(), "prompt.md" | "job.md") || !plain)
                            {
                                problems.push(format!(
                                    "stations/{name}/{f}: only prompt.md and job.md belong here"
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    if problems.is_empty() {
        Ok(FloorDef { file, skills })
    } else {
        Err(problems)
    }
}

fn sorted_children(dir: &Path) -> std::io::Result<Vec<(String, std::path::PathBuf)>> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        v.push((e.file_name().to_string_lossy().into_owned(), e.path()));
    }
    v.sort();
    Ok(v)
}

fn check_file(f: &FloorFile, problems: &mut Vec<String>) {
    if f.floor.trim().is_empty() {
        problems.push("floor: the name of the Floor to load into is required".to_owned());
    }
    if f.handoff_rounds < 0 {
        problems.push("handoff_rounds: an integer >= 0".to_owned());
    }
    let distinct: BTreeSet<&String> = f.load_on_start.iter().collect();
    if f.load_on_start.len() > 25
        || distinct.len() != f.load_on_start.len()
        || !f.load_on_start.iter().all(|k| is_key(k))
    {
        problems.push("load_on_start: a list of at most 25 distinct Keys".to_owned());
    }
    check_object("runtime", &f.runtime, problems);
}

fn check_object(what: &str, v: &Value, problems: &mut Vec<String>) {
    if !v.is_object() {
        problems.push(format!("{what}: an object"));
    } else if v.to_string().len() > MAX_JSON {
        problems.push(format!("{what}: more than {MAX_JSON} bytes as JSON"));
    }
}

fn read_group(
    g: &mut Group,
    at: &str,
    root: &Path,
    skills: &BTreeSet<&str>,
    station_names: &mut BTreeSet<String>,
    group_names: &mut BTreeSet<String>,
    problems: &mut Vec<String>,
) {
    if !is_key(&g.name) {
        problems.push(format!(
            "{at}.name: a Key (lowercase letters, digits and `-`, at most 64)"
        ));
    } else if !group_names.insert(g.name.clone()) {
        problems.push(format!("{at}.name: group {:?} appears twice", g.name));
    }
    for (i, s) in g.stations.iter_mut().enumerate() {
        read_station(
            s,
            &format!("{at}.stations[{i}]"),
            root,
            skills,
            station_names,
            problems,
        );
    }
    let own: BTreeSet<&str> = g.stations.iter().map(|s| s.name.as_str()).collect();
    match &g.root_station {
        None if !g.stations.is_empty() => problems.push(format!(
            "{at}: root_station is required because the group has Stations"
        )),
        Some(r) if !own.contains(r.as_str()) => problems.push(format!(
            "{at}.root_station: {r:?} is not a Station of this group"
        )),
        _ => {}
    }
    for (i, sub) in g.groups.iter_mut().enumerate() {
        read_group(
            sub,
            &format!("{at}.groups[{i}]"),
            root,
            skills,
            station_names,
            group_names,
            problems,
        );
    }
}

fn read_text(path: &Path, limit: usize, what: &str, problems: &mut Vec<String>) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() {
        problems.push(format!("{what}: not a regular file"));
        return None;
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            problems.push(format!("{what}: {e}"));
            return None;
        }
    };
    let Ok(text) = String::from_utf8(bytes) else {
        problems.push(format!("{what}: not UTF-8"));
        return None;
    };
    let n = text.chars().count();
    if n > limit {
        problems.push(format!("{what}: {n} characters, at most {limit}"));
    }
    Some(text)
}

fn read_station(
    s: &mut Station,
    at: &str,
    root: &Path,
    skills: &BTreeSet<&str>,
    station_names: &mut BTreeSet<String>,
    problems: &mut Vec<String>,
) {
    if !is_key(&s.name) {
        problems.push(format!(
            "{at}.name: a Key (lowercase letters, digits and `-`, at most 64)"
        ));
    } else if station_names.contains(&s.name) {
        problems.push(format!("{at}.name: Station {:?} appears twice", s.name));
    }
    station_names.insert(s.name.clone());
    if s.title
        .as_ref()
        .is_some_and(|t| t.chars().count() > MAX_TITLE)
    {
        problems.push(format!("{at}.title: at most {MAX_TITLE} characters"));
    }
    // A name that is not a Key could point anywhere: its files are not read.
    if is_key(&s.name) {
        let dir = root.join("stations").join(&s.name);
        let rel = format!("stations/{}", s.name);
        s.prompt = read_text(
            &dir.join("prompt.md"),
            MAX_PROMPT,
            &format!("{rel}/prompt.md"),
            problems,
        );
        s.job = read_text(
            &dir.join("job.md"),
            MAX_JOB,
            &format!("{rel}/job.md"),
            problems,
        );
    }
    let mut seen = BTreeSet::new();
    for (i, p) in s.profiles.iter().enumerate() {
        let w = format!("{at}.profiles[{i}]");
        for (k, v, lim) in [
            ("name", &p.name, 64),
            ("harness", &p.harness, 64),
            ("model", &p.model, 200),
            ("when", &p.when, 500),
        ] {
            if v.is_empty() || v.chars().count() > lim {
                problems.push(format!(
                    "{w}.{k}: required, a string of at most {lim} characters"
                ));
            }
        }
        if !p.name.is_empty() && !is_key(&p.name) {
            problems.push(format!("{w}.name: a Key"));
        }
        if !seen.insert(&p.name) {
            problems.push(format!(
                "{w}.name: {:?} appears twice in this Station",
                p.name
            ));
        }
        for (k, v, lim) in [("effort", &p.effort, 32), ("cost_hint", &p.cost_hint, 200)] {
            if v.as_ref().is_some_and(|v| v.chars().count() > lim) {
                problems.push(format!(
                    "{w}.{k}: null or a string of at most {lim} characters"
                ));
            }
        }
        check_object(
            &format!("{w}.harness_settings"),
            &p.harness_settings,
            problems,
        );
    }
    if !s.profiles.is_empty() && s.profiles.iter().filter(|p| p.recommended).count() != 1 {
        problems.push(format!("{at}.profiles: exactly one must be recommended"));
    }
    let distinct: BTreeSet<&String> = s.skills.iter().collect();
    if s.skills.len() > 100 || distinct.len() != s.skills.len() {
        problems.push(format!(
            "{at}.skills: a list of at most 100 distinct Skill names"
        ));
    }
    for k in &s.skills {
        if !skills.contains(k.as_str()) {
            problems.push(format!("{at}.skills: {k:?} has no folder skills/{k}/"));
        }
    }
}

fn read_skills(root: &Path, problems: &mut Vec<String>) -> BTreeMap<String, Files> {
    let mut out = BTreeMap::new();
    let dir = root.join("skills");
    if !dir.exists() {
        return out;
    }
    let children = match sorted_children(&dir) {
        Ok(c) if dir.is_dir() => c,
        _ => {
            problems.push("skills: not a directory".to_owned());
            return out;
        }
    };
    for (name, folder) in children {
        if ignorable(&name) {
            continue;
        }
        let w = format!("skills/{name}");
        if !std::fs::symlink_metadata(&folder).is_ok_and(|m| m.is_dir()) {
            problems.push(format!("{w}: only Skill folders belong under skills/"));
            continue;
        }
        if !is_key(&name) {
            problems.push(format!("{w}: the Skill name must be a Key"));
        }
        let mut entries = Files::new();
        let mut total = 0u64;
        for item in walkdir::WalkDir::new(&folder)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !ignorable(&e.file_name().to_string_lossy()))
        {
            let item = match item {
                Ok(i) => i,
                Err(e) => {
                    problems.push(format!("{w}: {e}"));
                    continue;
                }
            };
            let kind = item.file_type();
            if kind.is_dir() {
                continue;
            }
            let rel = item
                .path()
                .strip_prefix(&folder)
                .unwrap_or(item.path())
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if kind.is_symlink() {
                match std::fs::read_link(item.path()) {
                    Ok(t) => {
                        entries.insert(rel, Entry::Link(t.to_string_lossy().into_owned()));
                    }
                    Err(e) => problems.push(format!("{w}/{rel}: {e}")),
                }
            } else if kind.is_file() {
                match std::fs::read(item.path()) {
                    Ok(data) => {
                        total += data.len() as u64;
                        entries.insert(
                            rel,
                            Entry::File {
                                data,
                                exec: is_executable(item.path()),
                            },
                        );
                    }
                    Err(e) => problems.push(format!("{w}/{rel}: {e}")),
                }
            } else {
                problems.push(format!("{w}/{rel}: not a regular file"));
            }
        }
        problems.extend(
            archive::check(&entries)
                .into_iter()
                .map(|p| format!("{w}: {p}")),
        );
        if total > archive::MAX_BYTES {
            problems.push(format!(
                "{w}: {total} bytes, at most {}",
                archive::MAX_BYTES
            ));
        }
        out.insert(name, entries);
    }
    out
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_: &Path) -> bool {
    false
}

// ------------------------------------------------------------------ writing a folder

/// Writes the definition into `out`, which is new or empty.
pub fn write_directory(def: &FloorDef, out: &Path, header: &str) -> Result<(), String> {
    let io = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    // Everything is checked before the first file is written.
    for (name, entries) in &def.skills {
        let problems = archive::check(entries);
        if !problems.is_empty() {
            return Err(format!(
                "Skill {name:?} would write outside its folder: {}",
                problems.join("; ")
            ));
        }
    }
    std::fs::create_dir_all(out).map_err(|e| io(out, e))?;
    let yaml = serde_norway::to_string(&def.file).map_err(|e| format!("floor.yaml: {e}"))?;
    let path = out.join("floor.yaml");
    std::fs::write(&path, format!("# {header}\n{yaml}")).map_err(|e| io(&path, e))?;
    for (s, _) in def.stations().into_values() {
        let dir = out.join("stations").join(&s.name);
        for (file, text) in [("prompt.md", &s.prompt), ("job.md", &s.job)] {
            if let Some(text) = text {
                std::fs::create_dir_all(&dir).map_err(|e| io(&dir, e))?;
                std::fs::write(dir.join(file), text.as_bytes())
                    .map_err(|e| io(&dir.join(file), e))?;
            }
        }
    }
    for (name, entries) in &def.skills {
        let problems = archive::check(entries);
        if !problems.is_empty() {
            return Err(format!(
                "Skill {name:?} would write outside its folder: {}",
                problems.join("; ")
            ));
        }
        let base = out.join("skills").join(name);
        std::fs::create_dir_all(&base).map_err(|e| io(&base, e))?;
        for (rel, entry) in entries {
            let p = base.join(rel);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
            }
            match entry {
                Entry::Link(target) => symlink(target, &p).map_err(|e| io(&p, e))?,
                Entry::File { data, exec } => {
                    std::fs::write(&p, data).map_err(|e| io(&p, e))?;
                    set_executable(&p, *exec).map_err(|e| io(&p, e))?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn symlink(target: &str, at: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

#[cfg(not(unix))]
fn symlink(_: &str, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "symbolic links are not supported on this system",
    ))
}

#[cfg(unix)]
fn set_executable(p: &Path, exec: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        p,
        std::fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 }),
    )
}

#[cfg(not(unix))]
fn set_executable(_: &Path, _: bool) -> std::io::Result<()> {
    Ok(())
}

// ------------------------------------------------------------------ reading a Revision from Matara

fn text(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn opt_text(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_owned)
}

/// The Revision as a definition: its tree (`GET /floor_revisions/{id}`, already read as `rev`) and its Skills with
/// their archives.
pub fn from_remote(client: &Client, floor_name: &str, rev: &Value) -> Result<FloorDef, String> {
    let id = text(rev, "id");
    let list = |k: &str| {
        rev.get(k)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let (groups, stations) = (list("groups"), list("stations"));
    let station_name: BTreeMap<String, String> = stations
        .iter()
        .map(|s| (text(s, "id"), text(s, "name")))
        .collect();

    let mut st_of: BTreeMap<String, Vec<Station>> = BTreeMap::new();
    for s in &stations {
        if s.get("prompt").is_none() {
            return Err(format!(
                "Station {:?}: the token may not read prompts (Matara left the field out)",
                text(s, "name")
            ));
        }
        let profiles = s
            .get("profiles")
            .cloned()
            .map(serde_json::from_value::<Vec<Profile>>)
            .transpose()
            .map_err(|e| {
                format!(
                    "Station {:?}: its profiles are not as expected: {e}",
                    text(s, "name")
                )
            })?
            .unwrap_or_default();
        st_of.entry(text(s, "group_id")).or_default().push(Station {
            name: text(s, "name"),
            position: s["position"].as_i64().unwrap_or(0),
            title: opt_text(s, "title"),
            job: opt_text(s, "job"),
            prompt: opt_text(s, "prompt"),
            profiles,
            skills: s
                .get("skills")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|k| k.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
        });
    }
    let mut kids: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for g in &groups {
        if let Some(p) = g.get("parent_group_id").and_then(Value::as_str) {
            kids.entry(p.to_owned()).or_default().push(g);
        }
    }
    fn build(
        g: &Value,
        kids: &BTreeMap<String, Vec<&Value>>,
        st_of: &mut BTreeMap<String, Vec<Station>>,
        station_name: &BTreeMap<String, String>,
    ) -> Group {
        let id = text(g, "id");
        let mut stations = st_of.remove(&id).unwrap_or_default();
        stations.sort_by(|a, b| (a.position, &a.name).cmp(&(b.position, &b.name)));
        let mut groups: Vec<Group> = kids
            .get(&id)
            .into_iter()
            .flatten()
            .map(|k| build(k, kids, st_of, station_name))
            .collect();
        groups.sort_by(|a, b| (a.position, &a.name).cmp(&(b.position, &b.name)));
        Group {
            name: text(g, "name"),
            position: g["position"].as_i64().unwrap_or(0),
            root_station: g
                .get("root_station_id")
                .and_then(Value::as_str)
                .and_then(|r| station_name.get(r).cloned()),
            stations,
            groups,
        }
    }
    let top_id = text(rev, "top_group_id");
    let top = groups
        .iter()
        .find(|g| text(g, "id") == top_id)
        .ok_or_else(|| format!("Revision {id}: Matara sent no top group"))?;
    let top_group = build(top, &kids, &mut st_of, &station_name);

    let mut skills = BTreeMap::new();
    let found = client
        .list(&format!("/skills?floor_revision_id={id}"))
        .map_err(|e| format!("listing the Skills of Revision {id}: {e}"))?;
    for sk in found {
        let (name, sha) = (text(&sk, "name"), text(&sk["archive"], "sha256"));
        let data = client
            .get_bytes(&format!(
                "/floors/{}/files/{sha}/content",
                text(&sk, "floor_id")
            ))
            .map_err(|e| format!("Skill {name:?}: reading its archive: {e}"))?;
        if sha256_hex(&data) != sha {
            return Err(format!(
                "Skill {name:?}: the archive does not hash to its sha256"
            ));
        }
        skills.insert(
            name.clone(),
            archive::unpack(&data).map_err(|e| format!("Skill {name:?}: {e}"))?,
        );
    }
    Ok(FloorDef {
        file: FloorFile {
            floor: floor_name.to_owned(),
            handoff_rounds: rev["handoff_rounds"].as_i64().unwrap_or(5),
            load_on_start: serde_json::from_value(
                rev.get("load_on_start").cloned().unwrap_or_default(),
            )
            .unwrap_or_default(),
            runtime: rev
                .get("runtime")
                .cloned()
                .filter(Value::is_object)
                .unwrap_or_else(no_object),
            top_group,
        },
        skills,
    })
}

// ------------------------------------------------------------------ comparing

fn short<T: Serialize + ?Sized>(v: &T) -> String {
    let t = serde_json::to_string(v).unwrap_or_default();
    if t.chars().count() <= 160 {
        t
    } else {
        format!("{}...", t.chars().take(157).collect::<String>())
    }
}

fn cmp<T: PartialEq + Serialize + ?Sized>(out: &mut Vec<String>, what: String, a: &T, b: &T) {
    if a != b {
        out.push(format!(
            "{what}: the folder has {}, Matara has {}",
            short(a),
            short(b)
        ));
    }
}

/// Every difference between what the folder says (`want`) and what Matara holds (`got`), field by field.
pub fn diff(want: &FloorDef, got: &FloorDef) -> Vec<String> {
    let mut out = Vec::new();
    cmp(
        &mut out,
        "handoff_rounds".into(),
        &want.file.handoff_rounds,
        &got.file.handoff_rounds,
    );
    cmp(
        &mut out,
        "load_on_start".into(),
        &want.file.load_on_start,
        &got.file.load_on_start,
    );
    cmp(
        &mut out,
        "runtime".into(),
        &want.file.runtime,
        &got.file.runtime,
    );
    let groups = |d: &FloorDef| -> BTreeMap<String, (i64, Option<String>, Option<String>)> {
        d.all_groups()
            .into_iter()
            .map(|(g, p)| {
                (
                    g.name.clone(),
                    (g.position, g.root_station.clone(), p.map(str::to_owned)),
                )
            })
            .collect()
    };
    let (wg, gg) = (groups(want), groups(got));
    for n in wg.keys().chain(gg.keys()).collect::<BTreeSet<_>>() {
        match (wg.get(n), gg.get(n)) {
            (Some(_), None) => out.push(format!("group {n}: in the folder, missing in Matara")),
            (None, Some(_)) => out.push(format!("group {n}: in Matara, not in the folder")),
            (Some(a), Some(b)) => {
                cmp(&mut out, format!("group {n}.parent"), &a.2, &b.2);
                cmp(&mut out, format!("group {n}.position"), &a.0, &b.0);
                cmp(&mut out, format!("group {n}.root_station"), &a.1, &b.1);
            }
            (None, None) => {}
        }
    }
    let (ws, gs) = (want.stations(), got.stations());
    for n in ws.keys().chain(gs.keys()).collect::<BTreeSet<_>>() {
        match (ws.get(n), gs.get(n)) {
            (Some(_), None) => out.push(format!("station {n}: in the folder, missing in Matara")),
            (None, Some(_)) => out.push(format!("station {n}: in Matara, not in the folder")),
            (Some((a, ga)), Some((b, gb))) => {
                cmp(&mut out, format!("station {n}.group"), ga, gb);
                cmp(
                    &mut out,
                    format!("station {n}.position"),
                    &a.position,
                    &b.position,
                );
                cmp(&mut out, format!("station {n}.title"), &a.title, &b.title);
                cmp(&mut out, format!("station {n}.job"), &a.job, &b.job);
                cmp(
                    &mut out,
                    format!("station {n}.prompt"),
                    &a.prompt,
                    &b.prompt,
                );
                cmp(
                    &mut out,
                    format!("station {n}.profiles"),
                    &a.profiles,
                    &b.profiles,
                );
                cmp(
                    &mut out,
                    format!("station {n}.skills"),
                    &a.skills,
                    &b.skills,
                );
            }
            (None, None) => {}
        }
    }
    for n in want
        .skills
        .keys()
        .chain(got.skills.keys())
        .collect::<BTreeSet<_>>()
    {
        match (want.skills.get(n), got.skills.get(n)) {
            (Some(_), None) => out.push(format!("skill {n}: in the folder, missing in Matara")),
            (None, Some(_)) => out.push(format!("skill {n}: in Matara, not in the folder")),
            (Some(a), Some(b)) => {
                for rel in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
                    match (a.get(rel), b.get(rel)) {
                        (Some(_), None) => {
                            out.push(format!("skill {n}/{rel}: in the folder, missing in Matara"))
                        }
                        (None, Some(_)) => {
                            out.push(format!("skill {n}/{rel}: in Matara, not in the folder"))
                        }
                        (Some(x), Some(y)) if x != y => {
                            out.push(format!("skill {n}/{rel}: content or mode differs"))
                        }
                        _ => {}
                    }
                }
            }
            (None, None) => {}
        }
    }
    out
}
