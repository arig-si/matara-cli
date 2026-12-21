//! `matara floor export` and `matara floor load`: a Floor Revision out of Matara as a folder, and a folder into
//! Matara as a new Revision.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use reqwest::{
    Method,
    blocking::multipart::{Form, Part},
};
use serde_json::{Value, json};

use crate::{
    api::{Client, encode},
    archive::{self, Files},
    cli::{ExportArgs, LoadArgs, Output},
    create::{Sourced, find_floor},
    floor_def::{self, FloorDef, diff, is_key, text},
    term::printable,
};

fn write(
    client: &Client,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    client
        .write(method.clone(), path, body.as_ref())
        .map(|(_, mut response)| response["data"].take())
        .map_err(|e| format!("{method} {path}: {e}"))
}

fn list(client: &Client, path: &str) -> Result<Vec<Value>, String> {
    client.list(path).map_err(|e| format!("GET {path}: {e}"))
}

pub(crate) fn revision(client: &Client, floor_id: &str, id: &str) -> Result<Option<Value>, String> {
    Ok(list(client, &format!("/floors/{floor_id}/revisions"))?
        .into_iter()
        .find(|revision| revision["id"] == id))
}

struct Topology {
    groups: Vec<Value>,
    stations: Vec<Value>,
}

impl Topology {
    fn read(client: &Client, id: &str) -> Result<Self, String> {
        Ok(Self {
            groups: list(client, &format!("/revisions/{id}/station-groups"))?,
            stations: list(client, &format!("/revisions/{id}/stations"))?,
        })
    }

    fn definition(
        &self,
        client: &Client,
        floor_name: &str,
        rev: &Value,
    ) -> Result<FloorDef, String> {
        let id = text(rev, "id");
        let mut skills = BTreeMap::new();
        for skill in list(client, &format!("/revisions/{id}/skills"))? {
            let name = text(&skill, "name");
            let data = skill_archive(client, &id, &name)?;
            if archive::sha256_hex(&data) != skill["file_sha256"] {
                return Err(format!(
                    "Skill {name:?}: the archive does not hash to its sha256"
                ));
            }
            let files = archive::unpack(&data).map_err(|e| format!("Skill {name:?}: {e}"))?;
            skills.insert(name, files);
        }
        floor_def::from_remote(floor_name, rev, &self.groups, &self.stations, skills)
    }
}

fn skill_archive(client: &Client, revision_id: &str, name: &str) -> Result<Vec<u8>, String> {
    client
        .get_bytes(&format!("/revisions/{revision_id}/skills/{}", encode(name)))
        .map_err(|e| format!("Skill {name:?}: reading its archive: {e}"))
}

/// Reads and checks a Floor folder, before any address or token is needed.
pub fn read(dir: &Path) -> Result<FloorDef, String> {
    floor_def::read_directory(dir).map_err(|problems| {
        let mut m = format!("{}: not a valid Floor folder:", dir.display());
        for p in problems {
            m.push_str(&format!("\n  - {}", printable(&p)));
        }
        m
    })
}

// ------------------------------------------------------------------ export

pub fn export(client: &Client, args: &ExportArgs, output: Output) -> Result<(), String> {
    let out = &args.out;
    if out.exists() && std::fs::read_dir(out).map_or(true, |mut d| d.next().is_some()) {
        return Err(format!("--out {}: not an empty folder", out.display()));
    }
    let floor = find_floor(
        client,
        &Sourced {
            value: args.floor.clone(),
            from: "the Floor argument".to_owned(),
        },
    )?;
    let rev_id = args
        .revision
        .clone()
        .unwrap_or(floor.default_revision_id.clone());
    let rev = revision(client, &floor.id, &rev_id)?.ok_or_else(|| {
        format!(
            "Floor {:?} has no Revision {rev_id}",
            printable(&floor.name)
        )
    })?;
    let def = Topology::read(client, &rev_id)?.definition(client, &floor.name, &rev)?;
    let bad = def
        .stations()
        .keys()
        .map(|n| n.to_string())
        .chain(def.skills.keys().cloned())
        .find(|n| !is_key(n));
    if let Some(name) = bad {
        return Err(format!(
            "Matara sent the name {:?}, which is not a Key, so it will not become a folder name",
            printable(&name)
        ));
    }
    let header = format!(
        "Floor {}, Revision {rev_id}, exported by matara; load it with `matara floor load`",
        printable(&floor.name).replace(['\n', '\t'], " ")
    );
    floor_def::write_directory(&def, out, &header)?;
    eprintln!(
        "Exported Revision {rev_id} of {} to {}.",
        printable(&floor.name),
        out.display()
    );
    match output {
        Output::Json => println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "floor_id": floor.id,
                "revision_id": rev_id,
                "out": out.display().to_string(),
            }))
            .unwrap_or_default()
        ),
        Output::Text => println!("{}", out.display()),
    }
    Ok(())
}

// ------------------------------------------------------------------ load

pub fn load(
    client: &Client,
    args: &LoadArgs,
    want: &FloorDef,
    output: Output,
) -> Result<(), String> {
    let name = want.file.floor.as_str();
    let all = list(client, "/floors")?;
    let named: Vec<&Value> = match &args.floor {
        Some(id) => all.iter().filter(|f| text(f, "id") == *id).collect(),
        None => all.iter().filter(|f| text(f, "name") == name).collect(),
    };

    // The Floor, whether this load made it, and the Revision to fork. A new Floor's first Revision is empty; it is
    // forked like any other, so a load never changes what the default Revision holds until it has succeeded.
    let (floor_id, created, base, own_default) = match named.as_slice() {
        [] if args.floor.is_some() => {
            return Err(format!(
                "--floor: no Floor has the id {}",
                printable(args.floor.as_deref().unwrap_or_default())
            ));
        }
        [] => {
            if args.from_revision.is_some() {
                return Err(format!(
                    "--from-revision: there is no Floor named {:?} to take a Revision from",
                    printable(name)
                ));
            }
            let floor = write(
                client,
                Method::POST,
                "/floors",
                Some(json!({"name": name, "top_group_name": want.file.top_group.name})),
            )?;
            eprintln!("Created Floor {} ({})", printable(name), text(&floor, "id"));
            (
                text(&floor, "id"),
                true,
                text(&floor, "default_revision_id"),
                true,
            )
        }
        [one] => match &args.from_revision {
            Some(r) => (text(one, "id"), false, r.clone(), false),
            None => (
                text(one, "id"),
                false,
                text(one, "default_revision_id"),
                true,
            ),
        },
        many => {
            let mut m = format!(
                "{} Floors are named {:?}; pass the id of the one to load into with --floor:",
                many.len(),
                printable(name)
            );
            for f in many {
                m.push_str(&format!("\n  {}", printable(&text(f, "id"))));
            }
            return Err(m);
        }
    };
    if !own_default && revision(client, &floor_id, &base)?.is_none() {
        return Err(format!(
            "--from-revision: Floor {:?} has no Revision {base}",
            printable(name)
        ));
    }
    let base_tree = Topology::read(client, &base)?;
    let unloaded = own_default && base_tree.stations.is_empty();
    let recreate = plan_load(want, &base_tree)?;
    eprintln!(
        "Forking Revision {base}{}",
        if own_default {
            " (the Floor's default)"
        } else {
            ""
        }
    );
    let tree = write(
        client,
        Method::POST,
        &format!("/revisions/{base}/fork"),
        None,
    )?;
    let rev_id = text(&tree, "id");
    eprintln!("Revision {rev_id}");
    let stopped = |e: String| {
        let more = if created {
            "; the Floor exists with an empty default Revision, and loading again finishes it"
        } else {
            ""
        };
        format!(
            "loading stopped at Revision {rev_id} (unfrozen, not the default, nothing refers to it; the default Revision is unchanged{more}): {e}"
        )
    };

    let fork = Topology::read(client, &rev_id).map_err(stopped)?;
    let saved = fill(client, &rev_id, &fork, want, &recreate).map_err(stopped)?;
    let got = Topology::read(client, &rev_id)
        .and_then(|current| current.definition(client, name, &saved))
        .map_err(stopped)?;
    let problems = diff(want, &got);
    if !problems.is_empty() {
        let mut m = format!(
            "Revision {rev_id} was created but does not match the folder ({} differences):",
            problems.len()
        );
        for p in &problems {
            m.push_str(&format!("\n  - {}", printable(p)));
        }
        m.push_str("\nThe Floor's default Revision was not changed.");
        return Err(m);
    }
    let default = if args.make_default || unloaded {
        write(
            client,
            Method::PATCH,
            &format!("/floors/{floor_id}"),
            Some(json!({"default_revision_id": rev_id})),
        )
        .map_err(stopped)?;
        eprintln!("Made it the Floor's default Revision.");
        true
    } else {
        false
    };
    eprintln!("Loaded Revision {rev_id} into {}.", printable(name));
    match output {
        Output::Json => println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "floor_id": floor_id,
                "floor": name,
                "floor_created": created,
                "revision_id": rev_id,
                "default": default,
            }))
            .unwrap_or_default()
        ),
        Output::Text => println!("floor {floor_id}\nrevision {rev_id}"),
    }
    Ok(())
}

/// Decide which Stations need to be recreated to change groups. A group
/// whose Root leaves needs its replacement in place before the Root can go.
fn plan_load(want: &FloorDef, base: &Topology) -> Result<BTreeSet<String>, String> {
    let top = base
        .groups
        .iter()
        .find(|g| g["parent_group_id"].is_null())
        .ok_or("Matara sent no top group")?;
    if want.file.top_group.name != text(top, "name") {
        return Err(format!(
            "the top group is named {:?} in Matara and {:?} in the folder; Matara cannot rename it",
            printable(&text(top, "name")),
            want.file.top_group.name
        ));
    }
    let group_names: BTreeMap<String, String> = base
        .groups
        .iter()
        .map(|g| (text(g, "id"), text(g, "name")))
        .collect();
    let wanted = want.stations();
    let mut recreate: BTreeSet<String> = base
        .stations
        .iter()
        .filter_map(|station| {
            let name = text(station, "name");
            let (_, group) = wanted.get(name.as_str())?;
            (group_names.get(&text(station, "group_id"))?.as_str() != *group).then_some(name)
        })
        .collect();

    for (group, _) in want.all_groups() {
        if !group
            .root_station
            .as_ref()
            .is_some_and(|root| recreate.contains(root))
        {
            continue;
        }
        let Some(current) = base.groups.iter().find(|g| g["name"] == group.name) else {
            continue;
        };
        let old_root = base
            .stations
            .iter()
            .find(|s| s["id"] == current["root_station_id"]);
        let leaving = old_root.is_some_and(|s| {
            let name = text(s, "name");
            !wanted.contains_key(name.as_str()) || recreate.contains(&name)
        });
        if leaving {
            // Empty the group so its old Root can be removed before its
            // replacement is freed from another group.
            let own = base
                .stations
                .iter()
                .filter(|s| s["group_id"] == current["id"]);
            recreate.extend(
                own.map(|s| text(s, "name"))
                    .filter(|n| wanted.contains_key(n.as_str())),
            );
        }
    }
    Ok(recreate)
}

/// Omit absent declarations unless a forked Station needs them cleared.
fn station_fields(s: &floor_def::Station, current: Option<&Value>) -> Value {
    let mut fields = json!({
        "title": s.title,
        "job": s.job,
        "prompt": s.prompt,
        "profiles": s.profiles,
        "worker": s.worker.clone().unwrap_or_else(floor_def::Worker::ducktory),
        "mcp_servers": s.mcp_servers.as_ref().map_or_else(|| json!([]), |servers| json!(servers)),
        "skills": s.skills,
        "position": s.position,
    });
    if let Some(extensions) = &s.extensions {
        fields["extensions"] = json!(extensions);
    } else if current
        .and_then(|station| station["extensions"].as_object())
        .is_some_and(|extensions| !extensions.is_empty())
    {
        fields["extensions"] = json!({});
    }
    if let Some(setup) = &s.setup {
        fields["setup"] = json!(setup);
    } else if current.is_some_and(|station| !station["setup"].is_null()) {
        fields["setup"] = Value::Null;
    }
    fields
}

/// What changes while the Stations and groups are made right.
struct Tree {
    stations: BTreeMap<String, Value>,
    group_ids: BTreeMap<String, String>,
    /// The Root Station id of each group, by name.
    roots: BTreeMap<String, Option<String>>,
}

fn fill(
    client: &Client,
    rev_id: &str,
    fork: &Topology,
    want: &FloorDef,
    recreate: &BTreeSet<String>,
) -> Result<Value, String> {
    let settings = write(
        client,
        Method::PATCH,
        &format!("/revisions/{rev_id}"),
        Some(json!({
            "handoff_rounds": want.file.handoff_rounds,
            "load_on_start": want.file.load_on_start,
            "runtime": want.file.runtime,
        })),
    )?;
    fill_skills(client, rev_id, &fork.stations, &want.skills)?;

    let groups = &fork.groups;
    let mut t = Tree {
        stations: fork
            .stations
            .iter()
            .map(|s| (text(s, "name"), s.clone()))
            .collect(),
        group_ids: groups
            .iter()
            .map(|g| (text(g, "name"), text(g, "id")))
            .collect(),
        roots: groups
            .iter()
            .map(|g| {
                (
                    text(g, "name"),
                    g["root_station_id"].as_str().map(str::to_owned),
                )
            })
            .collect(),
    };
    let existing_groups: BTreeMap<String, &Value> =
        groups.iter().map(|g| (text(g, "name"), g)).collect();

    // Groups, parents first.
    for (g, parent) in want.all_groups() {
        let parent_id = parent.and_then(|name| t.group_ids.get(name));
        if let Some(current) = existing_groups.get(&g.name) {
            if current["position"] != g.position || current["parent_group_id"] != json!(parent_id) {
                write(
                    client,
                    Method::PATCH,
                    &format!("/station-groups/{}", t.group_ids[&g.name]),
                    Some(json!({"position": g.position, "parent_group_id": parent_id})),
                )?;
            }
        } else {
            let made = write(
                client,
                Method::POST,
                &format!("/revisions/{rev_id}/station-groups"),
                Some(json!({"name": g.name, "parent_group_id": parent_id, "position": g.position})),
            )?;
            t.group_ids.insert(g.name.clone(), text(&made, "id"));
            t.roots.insert(g.name.clone(), None);
            eprintln!("group {}: created", g.name);
        }
    }

    // Stations. One that changes group is deleted (below) and created again in the new one.
    let wanted = want.stations();
    let create =
        |t: &mut Tree, name: &str, s: &floor_def::Station, gname: &str| -> Result<(), String> {
            let mut body = station_fields(s, None);
            body["name"] = json!(name);
            body["group_id"] = json!(t.group_ids[gname]);
            let made = write(
                client,
                Method::POST,
                &format!("/revisions/{rev_id}/stations"),
                Some(body),
            )?;
            if t.roots.get(gname).is_some_and(Option::is_none) {
                t.roots.insert(gname.to_owned(), Some(text(&made, "id"))); // the first Station of a group becomes its Root
            }
            t.stations.insert(name.to_owned(), made);
            eprintln!("station {name}: created");
            Ok(())
        };
    for (name, (s, gname)) in &wanted {
        if recreate.contains(*name) {
            continue;
        }
        match t.stations.get(*name) {
            Some(cur) => {
                write(
                    client,
                    Method::PATCH,
                    &format!("/stations/{}", text(cur, "id")),
                    Some(station_fields(s, Some(cur))),
                )?;
            }
            None => create(&mut t, name, s, gname)?,
        }
    }

    let set_roots = |t: &mut Tree, skip: &BTreeSet<String>| -> Result<(), String> {
        for (g, _) in want.all_groups() {
            let Some(r) = g.root_station.as_ref().filter(|r| !skip.contains(*r)) else {
                continue;
            };
            let Some(want_id) = t.stations.get(r).map(|s| text(s, "id")) else {
                continue;
            };
            if t.roots.get(&g.name).and_then(Option::as_ref) != Some(&want_id) {
                write(
                    client,
                    Method::PATCH,
                    &format!("/station-groups/{}", t.group_ids[&g.name]),
                    Some(json!({"root_station_id": want_id})),
                )?;
                t.roots.insert(g.name.clone(), Some(want_id));
            }
        }
        Ok(())
    };
    // New Roots first, so that the old ones can go (Matara refuses deleting a Root whose group has others).
    set_roots(&mut t, recreate)?;
    // What the folder no longer has, non-root Stations before root ones.
    let root_ids: BTreeSet<String> = t.roots.values().flatten().cloned().collect();
    let mut gone: Vec<String> = t
        .stations
        .keys()
        .filter(|n| !wanted.contains_key(n.as_str()) || recreate.contains(*n))
        .cloned()
        .collect();
    gone.sort_by_key(|n| root_ids.contains(&text(&t.stations[n], "id")));
    for name in gone {
        let sid = text(&t.stations.remove(&name).unwrap_or_default(), "id");
        write(client, Method::DELETE, &format!("/stations/{sid}"), None)?;
        for root in t.roots.values_mut() {
            if root.as_deref() == Some(sid.as_str()) {
                *root = None;
            }
        }
        eprintln!("station {name}: deleted");
    }
    // Stations that changed group, now that their names are free.
    for name in recreate {
        let (s, gname) = wanted[name.as_str()];
        create(&mut t, name, s, gname)?;
        if fork
            .stations
            .iter()
            .any(|s| s["name"] == name.as_str() && s["group_id"] != t.group_ids[gname])
        {
            eprintln!("station {name}: moved to group {gname}");
        }
    }
    set_roots(&mut t, &BTreeSet::new())?;
    // The API pages groups by parent ID, so sort removed groups by depth
    // before deleting them. Matara only deletes empty groups.
    let kept: BTreeSet<&str> = want
        .all_groups()
        .into_iter()
        .map(|(g, _)| g.name.as_str())
        .collect();
    let parents: BTreeMap<&str, Option<&str>> = groups
        .iter()
        .filter_map(|g| Some((g["id"].as_str()?, g["parent_group_id"].as_str())))
        .collect();
    let mut removed: Vec<_> = groups
        .iter()
        .filter(|g| !kept.contains(text(g, "name").as_str()))
        .collect();
    removed.sort_by_key(|g| {
        let mut depth = 0;
        let mut parent = g["parent_group_id"].as_str();
        while let Some(id) = parent {
            depth += 1;
            parent = parents.get(id).copied().flatten();
        }
        std::cmp::Reverse(depth)
    });
    for group in removed {
        write(
            client,
            Method::DELETE,
            &format!("/station-groups/{}", text(group, "id")),
            None,
        )?;
        eprintln!("group {}: deleted", text(group, "name"));
    }
    Ok(settings)
}

fn fill_skills(
    client: &Client,
    revision_id: &str,
    stations: &[Value],
    wanted: &BTreeMap<String, Files>,
) -> Result<(), String> {
    let path = format!("/revisions/{revision_id}/skills");
    let existing: BTreeMap<String, Value> = list(client, &path)?
        .into_iter()
        .map(|skill| (text(&skill, "name"), skill))
        .collect();

    let mut upload = BTreeMap::new();
    let mut remove: BTreeSet<&str> = existing
        .keys()
        .filter(|name| !wanted.contains_key(*name))
        .map(String::as_str)
        .collect();
    for (name, files) in wanted {
        let data = archive::pack(files)?;
        if let Some(skill) = existing.get(name) {
            if archive::sha256_hex(&data) == skill["file_sha256"]
                || skill_archive(client, revision_id, name)
                    .ok()
                    .and_then(|data| archive::unpack(&data).ok())
                    .is_some_and(|have| &have == files)
            {
                continue;
            }
            remove.insert(name);
        }
        upload.insert(name, data);
    }

    // Matara only deletes unassigned Skills. Stations get their final lists
    // later, after their updated archives have been uploaded.
    for station in stations {
        let assigned: Vec<_> = station["skills"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let kept: Vec<_> = assigned
            .iter()
            .filter(|name| !remove.contains(**name))
            .collect();
        if kept.len() != assigned.len() {
            write(
                client,
                Method::PATCH,
                &format!("/stations/{}", text(station, "id")),
                Some(json!({"skills": kept})),
            )?;
        }
    }
    for name in remove {
        write(
            client,
            Method::DELETE,
            &format!("{path}/{}", encode(name)),
            None,
        )?;
        if !wanted.contains_key(name) {
            eprintln!("skill {name}: deleted");
        }
    }
    for (name, data) in upload {
        let file = Part::bytes(data)
            .file_name(format!("{name}.tar.gz"))
            .mime_str("application/gzip")
            .map_err(|e| e.to_string())?;
        let form = Form::new().part("file", file).text("name", name.to_owned());
        client
            .upload(&path, form)
            .map_err(|e| format!("Skill {name:?}: uploading its archive: {e}"))?;
        let action = if existing.contains_key(name) {
            "updated"
        } else {
            "created"
        };
        eprintln!("skill {name}: {action}");
    }
    Ok(())
}
