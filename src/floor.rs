//! `matara floor export` and `matara floor load`: a Floor Revision out of Matara as a folder, and a folder into
//! Matara as a new Revision.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use reqwest::Method;
use serde_json::{Value, json};

use crate::{
    api::{Client, Payload},
    archive::{self, Files},
    cli::{ExportArgs, LoadArgs, Output},
    create::{Sourced, find_floor},
    floor_def::{self, FloorDef, Group, diff, from_remote, is_key},
    term::printable,
};

fn text(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn get(client: &Client, path: &str) -> Result<Value, String> {
    client.get(path).map_err(|e| format!("GET {path}: {e}"))
}

/// A write, with a new Idempotency-Key that the client keeps on every retry.
fn write(
    client: &Client,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<Value, String> {
    let key = uuid::Uuid::new_v4().to_string();
    let payload = body.as_ref().map_or(Payload::None, Payload::Json);
    client
        .write(method.clone(), path, &key, payload)
        .map(|(_, v)| v)
        .map_err(|e| format!("{method} {path}: {e}"))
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
    let rev = get(client, &format!("/floor_revisions/{rev_id}"))?;
    if text(&rev, "floor_id") != floor.id {
        return Err(format!(
            "Revision {rev_id} belongs to another Floor than {:?}",
            printable(&floor.name)
        ));
    }
    let def = from_remote(client, &floor.name, &rev)?;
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
    let all = client
        .list("/floors")
        .map_err(|e| format!("listing the Floors: {e}"))?;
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
    let base_tree = get(client, &format!("/floor_revisions/{base}"))?;
    if text(&base_tree, "floor_id") != floor_id {
        return Err(format!(
            "--from-revision: Revision {base} belongs to another Floor than {:?}",
            printable(name)
        ));
    }
    // A default Revision with no Stations is a Floor nobody has loaded: finishing the load makes it the default.
    let unloaded = own_default
        && base_tree["stations"]
            .as_array()
            .is_none_or(|s| s.is_empty());
    let moved = plan_load(want, &base_tree)?; // every predictable refusal, before anything is created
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
        "/floor_revisions",
        Some(json!({"from_revision_id": base})),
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

    fill(client, &floor_id, &tree, want, &moved).map_err(stopped)?;
    let got_tree = get(client, &format!("/floor_revisions/{rev_id}")).map_err(stopped)?;
    let got = from_remote(client, name, &got_tree).map_err(stopped)?;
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

/// Refuses what Matara will refuse and can be known now, from the Revision to fork. Returns the names of Stations
/// that change group (they are deleted and created again).
fn plan_load(want: &FloorDef, base: &Value) -> Result<BTreeSet<String>, String> {
    let arr = |k: &str| base[k].as_array().cloned().unwrap_or_default();
    let (groups, stations) = (arr("groups"), arr("stations"));
    let by_id: BTreeMap<String, &Value> = groups.iter().map(|g| (text(g, "id"), g)).collect();
    let by_name: BTreeMap<String, &Value> = groups.iter().map(|g| (text(g, "name"), g)).collect();
    let top = by_id
        .get(&text(base, "top_group_id"))
        .ok_or("Matara sent no top group")?;
    if want.file.top_group.name != text(top, "name") {
        return Err(format!(
            "the top group is named {:?} in Matara and {:?} in the folder; Matara cannot rename it",
            printable(&text(top, "name")),
            want.file.top_group.name
        ));
    }
    for (g, parent) in want.all_groups() {
        let Some(cur) = by_name.get(&g.name) else {
            continue;
        };
        let cur_parent = by_id
            .get(&text(cur, "parent_group_id"))
            .map(|p| text(p, "name"));
        if cur_parent.as_deref() != parent {
            return Err(format!(
                "group {:?} is under {:?} in Matara and {:?} in the folder; Matara cannot move a group",
                g.name,
                cur_parent.unwrap_or_default(),
                parent.unwrap_or_default()
            ));
        }
    }
    let st_by_id: BTreeMap<String, &Value> = stations.iter().map(|s| (text(s, "id"), s)).collect();
    let cur_st: BTreeMap<String, &Value> = stations.iter().map(|s| (text(s, "name"), s)).collect();
    let wanted = want.stations();
    let group_name = |id: &str| by_id.get(id).map(|g| text(g, "name")).unwrap_or_default();
    let moved: BTreeSet<String> = wanted
        .iter()
        .filter(|(n, (_, gname))| {
            cur_st
                .get(**n)
                .is_some_and(|c| group_name(&text(c, "group_id")) != *gname)
        })
        .map(|(n, _)| n.to_string())
        .collect();
    // A Root Station that goes (or moves) while its group keeps other Stations needs another Root first; that
    // Root can be set in time only if it stays where it is or is new.
    for (g, _) in want.all_groups() {
        let Some(cur) = by_name.get(&g.name) else {
            continue;
        };
        let Some(old_root) = st_by_id
            .get(&text(cur, "root_station_id"))
            .map(|s| text(s, "name"))
        else {
            continue;
        };
        let goes = !wanted.contains_key(old_root.as_str()) || moved.contains(&old_root);
        let stays = g.stations.iter().any(|s| {
            !moved.contains(&s.name)
                && cur_st
                    .get(&s.name)
                    .is_some_and(|c| text(c, "group_id") == text(cur, "id"))
        });
        if goes && stays && g.root_station.as_ref().is_some_and(|r| moved.contains(r)) {
            return Err(format!(
                "group {:?}: its Root Station {old_root:?} goes, and the new Root {:?} moves in from another group; Matara would refuse deleting the old Root while the group has other Stations. Load in two steps.",
                g.name,
                g.root_station.clone().unwrap_or_default()
            ));
        }
    }
    Ok(moved)
}

/// The Station fields a create or a patch carries. `null` clears what the folder does not have.
fn station_fields(s: &floor_def::Station) -> Value {
    json!({
        "title": s.title,
        "job": s.job,
        "prompt": s.prompt,
        "profiles": s.profiles,
        "skills": s.skills,
        "position": s.position,
    })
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
    floor_id: &str,
    rev: &Value,
    want: &FloorDef,
    moved: &BTreeSet<String>,
) -> Result<(), String> {
    let rev_id = text(rev, "id");
    write(
        client,
        Method::PATCH,
        &format!("/floor_revisions/{rev_id}"),
        Some(json!({
            "handoff_rounds": want.file.handoff_rounds,
            "load_on_start": want.file.load_on_start,
            "runtime": want.file.runtime,
        })),
    )?;

    // Skills first: Stations list them by name.
    let have: BTreeMap<String, Value> = client
        .list(&format!("/skills?floor_revision_id={rev_id}"))
        .map_err(|e| format!("listing the Skills: {e}"))?
        .into_iter()
        .map(|s| (text(&s, "name"), s))
        .collect();
    for (name, entries) in &want.skills {
        let data = archive::pack(entries)?;
        let sha = archive::sha256_hex(&data);
        match have.get(name) {
            Some(cur) => {
                if text(&cur["archive"], "sha256") == sha
                    || same_content(client, floor_id, cur, entries)
                {
                    continue;
                }
                put_file(client, floor_id, &sha, &data)?;
                write(
                    client,
                    Method::PATCH,
                    &format!("/skills/{}", text(cur, "id")),
                    Some(json!({"archive_sha256": sha})),
                )?;
                eprintln!("skill {name}: updated");
            }
            None => {
                put_file(client, floor_id, &sha, &data)?;
                write(
                    client,
                    Method::POST,
                    "/skills",
                    Some(json!({"floor_revision_id": rev_id, "name": name, "archive_sha256": sha})),
                )?;
                eprintln!("skill {name}: created");
            }
        }
    }

    let groups = rev["groups"].as_array().cloned().unwrap_or_default();
    let mut t = Tree {
        stations: rev["stations"]
            .as_array()
            .into_iter()
            .flatten()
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
    let positions: BTreeMap<String, i64> = groups
        .iter()
        .map(|g| (text(g, "name"), g["position"].as_i64().unwrap_or(0)))
        .collect();

    // Groups, parents first.
    for (g, parent) in want.all_groups() {
        if let Some(pos) = positions.get(&g.name) {
            if *pos != g.position {
                write(
                    client,
                    Method::PATCH,
                    &format!("/station_groups/{}", t.group_ids[&g.name]),
                    Some(json!({"position": g.position})),
                )?;
            }
        } else {
            let parent_id = t
                .group_ids
                .get(parent.unwrap_or_default())
                .cloned()
                .ok_or("a group has no parent")?;
            let made = write(
                client,
                Method::POST,
                "/station_groups",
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
            let mut body = station_fields(s);
            body["name"] = json!(name);
            body["group_id"] = json!(t.group_ids[gname]);
            let made = write(client, Method::POST, "/stations", Some(body))?;
            if t.roots.get(gname).is_some_and(Option::is_none) {
                t.roots.insert(gname.to_owned(), Some(text(&made, "id"))); // the first Station of a group becomes its Root
            }
            t.stations.insert(name.to_owned(), made);
            eprintln!("station {name}: created");
            Ok(())
        };
    for (name, (s, gname)) in &wanted {
        if moved.contains(*name) {
            continue;
        }
        match t.stations.get(*name) {
            Some(cur) => {
                write(
                    client,
                    Method::PATCH,
                    &format!("/stations/{}", text(cur, "id")),
                    Some(station_fields(s)),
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
                    &format!("/station_groups/{}", t.group_ids[&g.name]),
                    Some(json!({"root_station_id": want_id})),
                )?;
                t.roots.insert(g.name.clone(), Some(want_id));
            }
        }
        Ok(())
    };
    // New Roots first, so that the old ones can go (Matara refuses deleting a Root whose group has others).
    set_roots(&mut t, moved)?;
    // What the folder no longer has, non-root Stations before root ones.
    let root_ids: BTreeSet<String> = t.roots.values().flatten().cloned().collect();
    let mut gone: Vec<String> = t
        .stations
        .keys()
        .filter(|n| !wanted.contains_key(n.as_str()) || moved.contains(*n))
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
    for name in moved {
        let (s, gname) = wanted[name.as_str()];
        create(&mut t, name, s, gname)?;
        eprintln!("station {name}: moved to group {gname}");
    }
    set_roots(&mut t, &BTreeSet::new())?;
    // Groups the folder no longer has, children before parents (each is empty by now).
    let wanted_groups: BTreeSet<&str> = want
        .all_groups()
        .into_iter()
        .map(|(g, _): (&Group, _)| g.name.as_str())
        .collect();
    for g in groups.iter().rev() {
        // Matara lists groups depth first, so reversed puts children before parents.
        if !wanted_groups.contains(text(g, "name").as_str()) {
            write(
                client,
                Method::DELETE,
                &format!("/station_groups/{}", text(g, "id")),
                None,
            )?;
            eprintln!("group {}: deleted", text(g, "name"));
        }
    }
    for (name, sk) in &have {
        if !want.skills.contains_key(name) {
            write(
                client,
                Method::DELETE,
                &format!("/skills/{}", text(sk, "id")),
                None,
            )?;
            eprintln!("skill {name}: deleted");
        }
    }
    Ok(())
}

fn put_file(client: &Client, floor_id: &str, sha: &str, data: &[u8]) -> Result<(), String> {
    let key = uuid::Uuid::new_v4().to_string();
    let path = format!("/floors/{floor_id}/files/{sha}");
    client
        .write(
            Method::PUT,
            &path,
            &key,
            Payload::Bytes {
                data,
                media_type: "application/gzip",
            },
        )
        .map(|_| ())
        .map_err(|e| format!("PUT {path}: {e}"))
}

/// True when the Skill's current archive holds exactly these paths, modes and bytes. A new packing of the same files
/// can have another sha256, so the hash cannot tell; the unpacked content can. Any doubt means "not equal".
fn same_content(client: &Client, floor_id: &str, skill: &Value, entries: &Files) -> bool {
    let owner = Some(text(skill, "floor_id"))
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| floor_id.to_owned());
    client
        .get_bytes(&format!(
            "/floors/{owner}/files/{}/content",
            text(&skill["archive"], "sha256")
        ))
        .ok()
        .and_then(|data| archive::unpack(&data).ok())
        .is_some_and(|have| &have == entries)
}
