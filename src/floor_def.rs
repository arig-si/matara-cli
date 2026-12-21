//! A Floor definition: one Floor Revision as a folder (`floor.yaml`, `stations/<name>/{prompt,job}.md`,
//! `skills/<name>/`). Read and checked from a folder, written to one, or assembled from Matara.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use serde_norway::Value as Yaml;

use crate::archive::{self, Entry, Files, ignorable};

fn five() -> i64 {
    5
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The keys from `floor.yaml` that Matara uses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloorFile {
    /// The name of the Floor the Revision is loaded into.
    pub floor: String,
    #[serde(default = "five")]
    pub handoff_rounds: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub load_on_start: Vec<String>,
    #[serde(default, skip_serializing_if = "Runtime::is_empty")]
    pub runtime: Runtime,
    pub top_group: Group,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    #[serde(default, skip_serializing_if = "Docker::is_empty")]
    docker: Docker,
}

impl Runtime {
    fn is_empty(&self) -> bool {
        self.docker.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Docker {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image: Option<String>,
}

impl Docker {
    fn is_empty(&self) -> bool {
        self.image.is_none()
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<Worker>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    // Preserve presence through preflight so remote-acp also rejects an explicit empty list.
    #[serde(
        default,
        deserialize_with = "present_yaml",
        skip_serializing_if = "Option::is_none"
    )]
    pub mcp_servers: Option<Yaml>,
    #[serde(
        default,
        deserialize_with = "present_yaml",
        skip_serializing_if = "Option::is_none"
    )]
    pub extensions: Option<Yaml>,
    #[serde(
        default,
        deserialize_with = "present_yaml",
        skip_serializing_if = "Option::is_none"
    )]
    pub setup: Option<Yaml>,
}

fn present_yaml<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Yaml>, D::Error> {
    Yaml::deserialize(d).map(Some)
}

/// How a Station's work is done. `llm` is its one key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Worker {
    pub llm: Llm,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Llm {
    /// One key, the Harness's name, whose value is that Harness's settings.
    pub harness: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbench: Option<Workbench>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workbench {
    #[serde(default)]
    pub requires: BTreeMap<String, String>,
}

impl Worker {
    /// What Matara returns for a Station that declares no `worker`.
    pub fn ducktory() -> Self {
        Worker {
            llm: Llm {
                harness: Map::from_iter([("ducktory".to_owned(), json!({}))]),
                workbench: None,
            },
        }
    }

    /// `None` for what Matara reads as the default: the Ducktory Harness with no requirements.
    pub fn declared(mut self) -> Option<Self> {
        if self
            .llm
            .workbench
            .as_ref()
            .is_some_and(|w| w.requires.is_empty())
        {
            self.llm.workbench = None;
        }
        (self != Self::ducktory()).then_some(self)
    }

    fn problems(&self, at: &str, problems: &mut Vec<String>) {
        if let Some(workbench) = &self.llm.workbench {
            if workbench.requires.len() > 50 {
                problems.push(format!(
                    "{at}.worker.llm.workbench.requires: at most 50 labels"
                ));
            }
            for (name, value) in &workbench.requires {
                if name.is_empty() || name.chars().count() > 100 {
                    problems.push(format!(
                        "{at}.worker.llm.workbench.requires: label name {name:?} must have 1 to 100 characters"
                    ));
                }
                if value.chars().count() > 200 {
                    problems.push(format!(
                        "{at}.worker.llm.workbench.requires.{name}: at most 200 characters"
                    ));
                }
            }
        }
        let harness = &self.llm.harness;
        if harness.len() != 1 {
            problems.push(format!(
                "{at}.worker.llm.harness: expected exactly one key, the Harness's name"
            ));
        }
        for (name, settings) in harness {
            if !is_key(name) {
                problems.push(format!(
                    "{at}.worker.llm.harness: {name:?} is not a Key (lowercase letters, digits and `-`, at most 64)"
                ));
            }
            if !settings.is_object() {
                problems.push(format!(
                    "{at}.worker.llm.harness.{name}: expected a mapping of settings"
                ));
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    pub harness: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub harness_settings: Map<String, Value>,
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

fn read_group(
    g: &mut Group,
    at: &str,
    root: &Path,
    skills: &BTreeSet<&str>,
    station_names: &mut BTreeSet<String>,
    group_names: &mut BTreeSet<String>,
    problems: &mut Vec<String>,
) {
    if !group_names.insert(g.name.clone()) {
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

fn read_text(path: &Path, what: &str, problems: &mut Vec<String>) -> Option<String> {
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
    } else {
        if !station_names.insert(s.name.clone()) {
            problems.push(format!("{at}.name: Station {:?} appears twice", s.name));
        }
        let dir = root.join("stations").join(&s.name);
        let rel = format!("stations/{}", s.name);
        s.prompt = read_text(
            &dir.join("prompt.md"),
            &format!("{rel}/prompt.md"),
            problems,
        );
        s.job = read_text(&dir.join("job.md"), &format!("{rel}/job.md"), problems);
    }
    s.worker = s.worker.take().and_then(Worker::declared);
    if let Some(worker) = &s.worker {
        worker.problems(&format!("Station {:?}", s.name), problems);
    }
    validate_mcp_servers(s, problems);
    validate_extensions_and_setup(s, problems);
    for k in &s.skills {
        if !skills.contains(k.as_str()) {
            problems.push(format!("{at}.skills: {k:?} has no folder skills/{k}/"));
        }
    }
}

pub fn is_extension_identifier(identifier: &str) -> bool {
    let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    identifier.len() <= 253
        && identifier.contains('.')
        && identifier.split('.').all(|label| {
            let bytes = label.as_bytes();
            bytes.len() <= 63
                && bytes.first().copied().is_some_and(alphanumeric)
                && bytes.last().copied().is_some_and(alphanumeric)
                && bytes.iter().all(|&byte| alphanumeric(byte) || byte == b'-')
        })
}

fn is_json_data(value: &Yaml) -> bool {
    match value {
        Yaml::Mapping(map) => map
            .iter()
            .all(|(key, value)| key.is_string() && is_json_data(value)),
        Yaml::Sequence(values) => values.iter().all(is_json_data),
        Yaml::Number(number) => number.as_f64().is_some_and(f64::is_finite),
        Yaml::Tagged(_) => false,
        _ => true,
    }
}

fn validate_extensions_and_setup(station: &mut Station, problems: &mut Vec<String>) {
    let remote = station.profiles.iter().any(|p| p.harness == "remote-acp");
    let name = &station.name;
    match &station.extensions {
        None => {}
        Some(_) if remote => problems.push(format!(
            "Station {name:?}.extensions: omit this field when a Profile uses remote-acp"
        )),
        Some(Yaml::Mapping(map)) if map.is_empty() => station.extensions = None,
        Some(Yaml::Mapping(map)) => {
            for (key, value) in map {
                match key.as_str().filter(|key| is_extension_identifier(key)) {
                    Some(key) if !value.is_mapping() || !is_json_data(value) => problems.push(
                        format!("Station {name:?}.extensions: {key} must have a JSON object with string keys"),
                    ),
                    None => problems.push(format!(
                        "Station {name:?}.extensions: expected a reverse-domain identifier"
                    )),
                    _ => {}
                }
            }
        }
        Some(_) => problems.push(format!("Station {name:?}.extensions: expected a mapping")),
    }
    match &station.setup {
        None => {}
        Some(_) if remote => problems.push(format!(
            "Station {name:?}.setup: omit this field when a Profile uses remote-acp"
        )),
        Some(Yaml::Null) => station.setup = None,
        Some(Yaml::String(script)) if !script.contains('\0') => {}
        Some(_) => problems.push(format!(
            "Station {name:?}.setup: expected a string without NUL, or null"
        )),
    }
}

fn validate_mcp_servers(station: &mut Station, problems: &mut Vec<String>) {
    let Some(servers) = &mut station.mcp_servers else {
        return;
    };
    let at = format!("Station {:?}.mcp_servers", station.name);
    if station.profiles.iter().any(|p| p.harness == "remote-acp") {
        problems.push(format!(
            "{at}: omit this field when a Profile uses remote-acp"
        ));
        return;
    }
    let Yaml::Sequence(servers) = servers else {
        problems.push(format!("{at}: expected a list of server declarations"));
        return;
    };
    if servers.is_empty() {
        station.mcp_servers = None;
        return;
    }
    if station
        .profiles
        .iter()
        .any(|p| !matches!(p.harness.as_str(), "codex" | "claude-code" | "claude_code"))
    {
        problems.push(format!("{at}: requires Codex or Claude Code Profiles"));
    }

    let mut names = BTreeSet::new();
    for (i, server) in servers.iter_mut().enumerate() {
        let at = format!("{at}[{i}]");
        let Yaml::Mapping(server) = server else {
            problems.push(format!("{at}: expected a mapping"));
            continue;
        };
        if server
            .keys()
            .any(|k| !matches!(yaml_str(k), Some("name" | "url" | "headers")))
        {
            problems.push(format!("{at}: expected only name, url and headers"));
        }
        match server.get("name").and_then(yaml_str) {
            Some(name) if is_key(name) && name != "matara" => {
                if !names.insert(name.to_owned()) {
                    problems.push(format!("{at}.name: duplicate server name"));
                }
            }
            _ => problems.push(format!("{at}.name: expected a Key other than matara")),
        }
        if !server
            .get("url")
            .and_then(yaml_str)
            .is_some_and(valid_mcp_url)
        {
            problems.push(format!(
                "{at}.url: expected an absolute HTTP(S) URL without userinfo or a fragment"
            ));
        }
        match server.get("headers") {
            None => {
                server.insert(Yaml::from("headers"), Yaml::Mapping(Default::default()));
            }
            Some(headers) => validate_mcp_headers(headers, &format!("{at}.headers"), problems),
        }
    }
}

fn yaml_str(value: &Yaml) -> Option<&str> {
    match value {
        Yaml::String(text) => Some(text),
        _ => None,
    }
}

fn valid_mcp_url(value: &str) -> bool {
    if value
        .chars()
        .any(|c| c.is_ascii_whitespace() || c.is_control() || c == '\\')
    {
        return false;
    }
    let Some((_, rest)) = value.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty()
        && !authority.contains('@')
        && reqwest::Url::parse(value).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https") && url.has_host() && url.fragment().is_none()
        })
}

fn validate_mcp_headers(headers: &Yaml, at: &str, problems: &mut Vec<String>) {
    let Yaml::Mapping(headers) = headers else {
        problems.push(format!("{at}: expected a mapping"));
        return;
    };
    let mut names = BTreeSet::new();
    for (name, value) in headers {
        let Some(name) = yaml_str(name)
            .filter(|name| reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_ok())
        else {
            problems.push(format!("{at}: expected an HTTP header name"));
            continue;
        };
        let field = format!("{at}.{name}");
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host"
                | "content-length"
                | "transfer-encoding"
                | "connection"
                | "keep-alive"
                | "proxy-connection"
                | "proxy-authenticate"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "upgrade"
                | "mcp-session-id"
                | "mcp-protocol-version"
        ) {
            problems.push(format!("{field}: controlled by the MCP proxy"));
        }
        if !names.insert(lower) {
            problems.push(format!("{field}: duplicate header name"));
        }
        let valid = match value {
            Yaml::String(text) => {
                text.is_ascii()
                    && !text.starts_with([' ', '\t'])
                    && !text.ends_with([' ', '\t'])
                    && text.bytes().all(|b| !b.is_ascii_control() || b == b'\t')
            }
            Yaml::Mapping(reference) if reference.len() == 1 => reference
                .get("secret")
                .and_then(yaml_str)
                .is_some_and(is_key),
            _ => false,
        };
        if !valid {
            problems.push(format!(
                "{field}: expected a single-line ASCII HTTP header value or {{secret: KEY}}"
            ));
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
        let mut dirs = BTreeSet::new();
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
            if item.depth() == 0 {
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
            if kind.is_dir() {
                dirs.insert(rel);
            } else if kind.is_symlink() {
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
        archive::keep_empty_dirs(&mut entries, dirs);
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
        let base = out.join("skills").join(name);
        std::fs::create_dir_all(&base).map_err(|e| io(&base, e))?;
        for (rel, entry) in entries {
            let p = base.join(rel);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
            }
            match entry {
                Entry::Directory => std::fs::create_dir_all(&p).map_err(|e| io(&p, e))?,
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

pub fn text(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn opt_text(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_owned)
}

fn remote_extensions(station: &Value) -> Result<Option<Yaml>, String> {
    station
        .get("extensions")
        .filter(|value| !value.as_object().is_some_and(Map::is_empty))
        // JSON flow syntax preserves string keys and lets YAML parse numbers as scalars.
        .map(|value| serde_norway::from_str(&value.to_string()))
        .transpose()
        .map_err(|_| {
            format!(
                "Station {:?}.extensions: invalid value",
                text(station, "name")
            )
        })
}

/// Assemble a definition from the Revision, its paged topology and its unpacked Skills.
pub fn from_remote(
    floor_name: &str,
    rev: &Value,
    groups: &[Value],
    stations: &[Value],
    skills: BTreeMap<String, Files>,
) -> Result<FloorDef, String> {
    let id = text(rev, "id");
    let station_name: BTreeMap<String, String> = stations
        .iter()
        .map(|s| (text(s, "id"), text(s, "name")))
        .collect();

    let mut st_of: BTreeMap<String, Vec<Station>> = BTreeMap::new();
    for s in stations {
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
        let worker = s
            .get("worker")
            .filter(|value| !value.is_null())
            .cloned()
            .map(serde_json::from_value::<Worker>)
            .transpose()
            .map_err(|e| {
                format!(
                    "Station {:?}: its worker is not as expected: {e}",
                    text(s, "name")
                )
            })?
            .and_then(Worker::declared);
        let mcp_servers = s
            .get("mcp_servers")
            .filter(|value| !value.as_array().is_some_and(Vec::is_empty))
            .map(serde_norway::to_value)
            .transpose()
            .map_err(|_| {
                format!(
                    "Station {:?}.mcp_servers: invalid declaration",
                    text(s, "name")
                )
            })?;
        let mut station = Station {
            name: text(s, "name"),
            position: s["position"].as_i64().unwrap_or(0),
            title: opt_text(s, "title"),
            job: opt_text(s, "job"),
            prompt: opt_text(s, "prompt"),
            profiles,
            worker,
            skills: s
                .get("skills")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|k| k.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            mcp_servers,
            extensions: remote_extensions(s)?,
            setup: match s.get("setup") {
                None | Some(Value::Null) => None,
                Some(Value::String(script)) => Some(Yaml::String(script.clone())),
                Some(_) => {
                    return Err(format!(
                        "Station {:?}.setup: invalid value",
                        text(s, "name")
                    ));
                }
            },
        };
        let mut problems = Vec::new();
        validate_mcp_servers(&mut station, &mut problems);
        validate_extensions_and_setup(&mut station, &mut problems);
        if !problems.is_empty() {
            return Err(problems.join("\n"));
        }
        st_of.entry(text(s, "group_id")).or_default().push(station);
    }
    let mut kids: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for g in groups {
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
    let top = groups
        .iter()
        .find(|g| g["parent_group_id"].is_null())
        .ok_or_else(|| format!("Revision {id}: Matara sent no top group"))?;
    let top_group = build(top, &kids, &mut st_of, &station_name);
    // The REST API stores an open runtime object. Export the settings the folder supports.
    let mut runtime = rev["runtime"].clone();
    if let Some(settings) = runtime.as_object_mut() {
        settings.retain(|name, _| name == "docker");
    }
    if let Some(docker) = runtime.get_mut("docker").and_then(Value::as_object_mut) {
        docker.retain(|name, _| name == "image");
    }
    let runtime = serde_json::from_value(runtime)
        .map_err(|e| format!("Revision {id}: invalid runtime settings: {e}"))?;
    Ok(FloorDef {
        file: FloorFile {
            floor: floor_name.to_owned(),
            handoff_rounds: rev["handoff_rounds"].as_i64().unwrap_or(5),
            load_on_start: serde_json::from_value(
                rev.get("load_on_start").cloned().unwrap_or_default(),
            )
            .unwrap_or_default(),
            runtime,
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
                    format!("station {n}.worker"),
                    &a.worker,
                    &b.worker,
                );
                if a.extensions != b.extensions {
                    out.push(format!("station {n}.extensions: declarations differ"));
                }
                if a.setup != b.setup {
                    out.push(format!("station {n}.setup: scripts differ"));
                }
                if a.mcp_servers != b.mcp_servers {
                    out.push(format!("station {n}.mcp_servers: declarations differ"));
                }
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
