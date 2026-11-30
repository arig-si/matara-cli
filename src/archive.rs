//! A Skill is a folder, and Matara keeps it as one `.tar.gz` File. These are the files of a Skill by path, packed
//! the same way every time and unpacked by Matara's own rules, so a folder, an archive and a Revision compare alike.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
};

use flate2::{Compression, GzBuilder, read::GzDecoder};
use sha2::{Digest, Sha256};
use tar::{Archive, Builder, EntryType, Header};

pub const MAX_ENTRIES: usize = 1_000;
pub const MAX_BYTES: u64 = 32 * 1024 * 1024;
const PATH_MAX: usize = 512;

/// One path of a Skill. Directories containing another entry are implied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    File { data: Vec<u8>, exec: bool },
    Link(String),
    Directory,
}

/// The files of a Skill, by path relative to its folder, with `/`.
pub type Files = BTreeMap<String, Entry>;

fn parents<'a>(paths: impl Iterator<Item = &'a String>) -> BTreeSet<&'a str> {
    paths
        .flat_map(|path| path.match_indices('/').map(|(i, _)| &path[..i]))
        .collect()
}

pub fn keep_empty_dirs(files: &mut Files, dirs: BTreeSet<String>) {
    let implied = parents(files.keys().chain(&dirs));
    let empty: Vec<_> = dirs
        .iter()
        .filter(|path| !implied.contains(path.as_str()))
        .cloned()
        .collect();
    files.extend(empty.into_iter().map(|path| (path, Entry::Directory)));
}

/// Finder litter: `.DS_Store` and AppleDouble `._*` files.
pub fn ignorable(name: &str) -> bool {
    name == ".DS_Store" || name.starts_with("._")
}

pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Matara's path rule: the segments left after `.`, `..` and empty ones, or why the path is refused.
fn segments(raw: &str) -> Result<Vec<&str>, &'static str> {
    if raw.chars().any(|c| {
        (c as u32) < 32 || c as u32 == 127 || (0x80..0xA0).contains(&(c as u32)) || c == '\\'
    }) {
        return Err("has control characters or backslashes in its path");
    }
    let mut out: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if out.pop().is_none() {
                    return Err("leads outside the Skill's folder");
                }
            }
            s => out.push(s),
        }
    }
    Ok(out)
}

/// The path of an archive entry as Matara reads it; the error says why a path is refused.
fn entry_path(raw: &str) -> Result<String, String> {
    if raw.starts_with('/') {
        return Err(format!("the entry {raw:?} has an absolute path"));
    }
    let path = segments(raw)
        .map_err(|why| format!("the entry {raw:?} {why}"))?
        .join("/");
    if path.len() > PATH_MAX {
        return Err(format!(
            "the entry {raw:?} has a path longer than {PATH_MAX} characters"
        ));
    }
    Ok(path)
}

/// Matara's rules for a Skill on its files: path and link target rules, nothing reached through a symlink or a
/// file, at most 1,000 entries, a regular `SKILL.md` at the top. Every problem found.
pub fn check(entries: &Files) -> Vec<String> {
    let mut problems = Vec::new();
    for (rel, entry) in entries {
        match entry_path(rel) {
            Ok(p) if p == *rel => {}
            Ok(_) => {
                problems.push(format!("{rel}: not a normalized path"));
                continue;
            }
            Err(e) => {
                problems.push(e);
                continue;
            }
        }
        let parent = rel.rsplit_once('/').map_or("", |(p, _)| p);
        if let Entry::Link(target) = entry {
            if target.is_empty() {
                problems.push(format!("{rel}: symlink with no target"));
                continue;
            }
            if target.starts_with('/') {
                problems.push(format!("{rel}: symlink with an absolute target"));
                continue;
            }
            match segments(&format!("{parent}/{target}")) {
                Err(_) => {
                    problems.push(format!(
                        "{rel}: symlink that points outside the Skill's folder"
                    ));
                    continue;
                }
                Ok(segs) => problems.extend(through(entries, rel, &segs)),
            }
        }
        // every directory on the way must be a real one
        let own: Vec<&str> = rel.split('/').collect();
        problems.extend(through(entries, rel, &own));
    }
    let implied = parents(entries.keys());
    let count = entries.len()
        + implied
            .iter()
            .filter(|dir| !entries.contains_key(**dir))
            .count();
    if count > MAX_ENTRIES {
        problems.push(format!("{count} entries, at most {MAX_ENTRIES}"));
    }
    if !matches!(entries.get("SKILL.md"), Some(Entry::File { .. })) {
        problems.push("a regular SKILL.md at the top is required".to_owned());
    }
    problems
}

/// The problem of a path that goes through a symlink or a file on its way (its last segment may be either).
fn through(entries: &Files, entry: &str, segs: &[&str]) -> Option<String> {
    (1..segs.len()).find_map(|i| {
        let here = segs[..i].join("/");
        match entries.get(&here) {
            Some(Entry::Link(_)) => Some(format!("{entry}: goes through the symlink {here:?}")),
            Some(Entry::File { .. }) => {
                Some(format!("{entry}: goes through {here:?}, which is a file"))
            }
            Some(Entry::Directory) | None => None,
        }
    })
}

/// The archive of a Skill, like `tar -czf skill.tgz -C <folder> .` but the same bytes for the same files, so the
/// same sha256.
pub fn pack(entries: &Files) -> Result<Vec<u8>, String> {
    let failed = |e: std::io::Error| format!("packing the Skill: {e}");
    let gz = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::best());
    let mut tar = Builder::new(gz);
    let mut dirs = parents(entries.keys());
    dirs.extend(
        entries
            .iter()
            .filter_map(|(path, entry)| matches!(entry, Entry::Directory).then_some(path.as_str())),
    );
    for d in dirs {
        let mut h = Header::new_gnu();
        h.set_entry_type(EntryType::Directory);
        h.set_mode(0o755);
        h.set_mtime(0);
        h.set_size(0);
        tar.append_data(&mut h, format!("./{d}"), std::io::empty())
            .map_err(failed)?;
    }
    for (rel, entry) in entries {
        let mut h = Header::new_gnu();
        h.set_mtime(0);
        match entry {
            Entry::Directory => continue,
            Entry::Link(target) => {
                h.set_entry_type(EntryType::Symlink);
                h.set_mode(0o777);
                h.set_size(0);
                tar.append_link(&mut h, format!("./{rel}"), target)
                    .map_err(failed)?;
            }
            Entry::File { data, exec } => {
                h.set_entry_type(EntryType::Regular);
                h.set_mode(if *exec { 0o755 } else { 0o644 });
                h.set_size(data.len() as u64);
                tar.append_data(&mut h, format!("./{rel}"), data.as_slice())
                    .map_err(failed)?;
            }
        }
    }
    tar.into_inner().and_then(|gz| gz.finish()).map_err(failed)
}

/// The files of a Skill archive, by Matara's rules: hard links become copies of the earlier regular file they
/// name; paths, link targets and everything reached through a symlink stay inside the Skill's folder. Finder
/// litter is left out.
pub fn unpack(archive: &[u8]) -> Result<Files, String> {
    let mut out = Files::new();
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    let mut total = 0u64;
    let mut tar = Archive::new(GzDecoder::new(archive));
    let listing = tar
        .entries()
        .map_err(|e| format!("not a valid tar.gz archive: {e}"))?;
    for item in listing {
        let mut item = item.map_err(|e| format!("not a valid tar.gz archive: {e}"))?;
        let raw = String::from_utf8_lossy(&item.path_bytes()).into_owned();
        let kind = item.header().entry_type();
        let mode = item.header().mode().unwrap_or(0);
        let rel = entry_path(&raw)?;
        if rel.is_empty() {
            if kind != EntryType::Directory {
                return Err(format!(
                    "the entry {raw:?} is the Skill's folder itself but not a directory"
                ));
            }
            continue;
        }
        if rel.split('/').any(ignorable) {
            continue;
        }
        let is_dir = kind == EntryType::Directory;
        if out.len() + dirs.len() >= MAX_ENTRIES {
            return Err(format!("the archive holds more than {MAX_ENTRIES} entries"));
        }
        if out.contains_key(&rel) || dirs.contains(&rel) {
            return Err(format!("the entry {raw:?} is listed twice"));
        }
        let link = || {
            item.link_name_bytes()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default()
        };
        if is_dir {
            dirs.insert(rel);
        } else if kind == EntryType::Symlink {
            let target = link();
            out.insert(rel, Entry::Link(target));
        } else if kind == EntryType::Link {
            let target = link();
            if target.starts_with('/') {
                return Err(format!(
                    "the entry {raw:?} is a hard link with an absolute target"
                ));
            }
            let segs = segments(&target).map_err(|_| {
                format!("the entry {raw:?} is a hard link that points outside the Skill's folder")
            })?;
            let Some(Entry::File { data, .. }) = out.get(&segs.join("/")) else {
                return Err(format!(
                    "the entry {raw:?} is a hard link to something that is not an earlier regular file of the Skill"
                ));
            };
            let data = data.clone();
            total += data.len() as u64;
            if total > MAX_BYTES {
                return Err(format!("the Skill is over {MAX_BYTES} bytes unpacked"));
            }
            out.insert(
                rel,
                Entry::File {
                    data,
                    exec: mode & 0o111 != 0,
                },
            );
        } else if matches!(kind, EntryType::Regular | EntryType::Continuous) {
            let mut data = Vec::new();
            item.by_ref()
                .take(MAX_BYTES + 1)
                .read_to_end(&mut data)
                .map_err(|e| format!("not a valid tar.gz archive: {e}"))?;
            total += data.len() as u64;
            if total > MAX_BYTES {
                return Err(format!("the Skill is over {MAX_BYTES} bytes unpacked"));
            }
            out.insert(
                rel,
                Entry::File {
                    data,
                    exec: mode & 0o111 != 0,
                },
            );
        } else {
            return Err(format!(
                "the entry {raw:?} is neither a file, a directory, a symlink nor a hard link"
            ));
        }
    }
    keep_empty_dirs(&mut out, dirs);
    let problems = check(&out);
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(data: &str, exec: bool) -> Entry {
        Entry::File {
            data: data.as_bytes().to_vec(),
            exec,
        }
    }

    fn sample() -> Files {
        let mut f = Files::new();
        f.insert("SKILL.md".into(), file("# skill\n", false));
        f.insert("scripts/run.sh".into(), file("#!/bin/sh\n", true));
        f.insert("assets/deep/a.md".into(), file("a", false));
        f.insert("link".into(), Entry::Link("assets/deep/a.md".into()));
        f
    }

    #[test]
    fn packs_the_same_files_into_the_same_bytes_and_reads_them_back() {
        let files = sample();
        let a = pack(&files).unwrap();
        assert_eq!(a, pack(&files).unwrap());
        assert_eq!(unpack(&a).unwrap(), files);
    }

    #[test]
    fn a_long_path_survives_packing() {
        let mut files = sample();
        let long = format!("assets/{}/{}.md", "d".repeat(90), "n".repeat(90));
        files.insert(long.clone(), file("x", false));
        assert_eq!(unpack(&pack(&files).unwrap()).unwrap(), files);
    }

    #[test]
    fn refuses_what_matara_refuses() {
        let mut f = sample();
        f.remove("SKILL.md");
        assert!(check(&f).iter().any(|p| p.contains("SKILL.md")));

        for (name, target, why) in [
            ("up", "../outside", "outside"),
            ("abs", "/etc/passwd", "absolute"),
            ("none", "", "no target"),
        ] {
            let mut f = sample();
            f.insert(name.into(), Entry::Link(target.into()));
            let p = check(&f);
            assert!(p.iter().any(|p| p.contains(why)), "{target}: {p:?}");
        }

        let mut f = sample();
        f.insert("via/x".into(), file("x", false));
        f.insert("via".into(), Entry::Link("scripts".into()));
        assert!(check(&f).iter().any(|p| p.contains("goes through")));
    }

    #[test]
    fn unpacking_never_leaves_the_folder() {
        let evil = |name: &str| {
            let gz = GzBuilder::new().write(Vec::new(), Compression::fast());
            let mut tar = Builder::new(gz);
            let mut h = Header::new_gnu();
            h.set_size(1);
            h.set_mode(0o644);
            // `set_path` refuses `..`, so the name is written into the header bytes.
            h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            h.set_cksum();
            tar.append(&h, &b"x"[..]).unwrap();
            tar.into_inner().unwrap().finish().unwrap()
        };
        assert!(unpack(&evil("../x")).unwrap_err().contains("outside"));
        assert!(unpack(&evil("/etc/x")).unwrap_err().contains("absolute"));
    }
}
