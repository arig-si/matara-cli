//! Input files: each is uploaded to the Floor's Files and attached to the Work Order under a label.

use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub struct Input {
    /// The file name, or for a file found in a folder its path relative to that folder, with `/`.
    pub label: String,
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
    pub media_type: String,
}

/// The most inputs a Work Order takes, as Matara caps `attachments`.
pub const MAX_INPUTS: usize = 100;

/// The inputs of each path, in order: a file as itself, a folder as every file below it, sorted, skipping names
/// that start with `.`. A symbolic link, or anything that is neither a file nor a folder, is refused, so nothing
/// from outside the given paths is sent. `flag` names where the paths came from, for errors.
pub fn collect(paths: &[PathBuf], flag: &str) -> Result<Vec<Input>, String> {
    let not_plain = |p: &Path, kind: std::fs::FileType| {
        let what = if kind.is_symlink() {
            "is a symbolic link"
        } else {
            "is neither a file nor a folder"
        };
        format!(
            "{flag} {}: {what}; inputs are sent only from plain files and folders, so give the file it points to, or remove it",
            p.display()
        )
    };
    let mut found: Vec<(PathBuf, String)> = Vec::new();
    for path in paths {
        let kind = std::fs::symlink_metadata(path)
            .map_err(|e| format!("{flag} {}: {e}", path.display()))?
            .file_type();
        if kind.is_file() {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            found.push((path.clone(), name));
            continue;
        }
        if !kind.is_dir() {
            return Err(not_plain(path, kind));
        }
        let before = found.len();
        let walk = walkdir::WalkDir::new(path)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'));
        for entry in walk {
            let entry = entry.map_err(|e| format!("{flag} {}: {e}", path.display()))?;
            let kind = entry.file_type();
            if kind.is_dir() {
                continue;
            }
            let p = entry.path();
            if !kind.is_file() {
                return Err(not_plain(p, kind));
            }
            let rel = p.strip_prefix(path).unwrap_or(p);
            let label = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            found.push((p.to_path_buf(), label));
        }
        if found.len() == before {
            return Err(format!(
                "{flag} {}: the folder holds no files",
                path.display()
            ));
        }
    }
    if found.len() > MAX_INPUTS {
        return Err(format!(
            "{flag}: {} input files, and a Work Order takes at most {MAX_INPUTS}; send fewer, or pack them into an archive",
            found.len()
        ));
    }
    let out = found
        .into_iter()
        .map(|(p, label)| read(&p, label, flag))
        .collect::<Result<Vec<_>, _>>()?;
    let mut seen: BTreeMap<&str, &Path> = BTreeMap::new();
    for i in &out {
        if let Some(first) = seen.insert(&i.label, &i.path) {
            return Err(format!(
                "{flag}: two inputs have the label `{}` ({} and {}); give them different names",
                i.label,
                first.display(),
                i.path.display()
            ));
        }
    }
    Ok(out)
}

fn read(path: &Path, label: String, flag: &str) -> Result<Input, String> {
    let fail = |e: std::io::Error| format!("{flag} {}: {e}", path.display());
    let mut file = std::fs::File::open(path).map_err(fail)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(fail)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hasher.update(&buf[..n]);
    }
    let sha256 = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let media_type = mime_guess::from_path(path)
        .first_raw()
        .unwrap_or("application/octet-stream")
        .to_owned();
    Ok(Input {
        label,
        path: path.to_path_buf(),
        size,
        sha256,
        media_type,
    })
}

/// A size for people: `512 B`, `1.2 KB`, `3.4 MB`.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut tenths = bytes / 100;
    let mut unit = 0;
    while tenths >= 10_000 && unit + 1 < UNITS.len() {
        tenths /= 1000;
        unit += 1;
    }
    format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_a_folder_by_relative_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("inputs");
        std::fs::create_dir_all(root.join("data/deep")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("b.txt"), "b").unwrap();
        std::fs::write(root.join("data/deep/a.csv"), "x,y\n").unwrap();
        std::fs::write(root.join(".DS_Store"), "junk").unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref").unwrap();
        let single = dir.path().join("notes.md");
        std::fs::write(&single, "").unwrap();

        let got = collect(&[root, single], "--input").unwrap();
        let labels: Vec<_> = got.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["b.txt", "data/deep/a.csv", "notes.md"]);
        assert_eq!(got[1].size, 4);
        assert_eq!(got[1].media_type, "text/csv");
        assert_eq!(
            got[2].sha256,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn refuses_missing_empty_and_clashing_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let e = collect(&[dir.path().join("nope")], "--input").unwrap_err();
        assert!(e.starts_with("--input ") && e.contains("nope"), "{e}");
        let e = collect(&[dir.path().to_path_buf()], "--input").unwrap_err();
        assert!(e.contains("holds no files"), "{e}");
        std::fs::create_dir(dir.path().join("x")).unwrap();
        std::fs::write(dir.path().join("x/a.txt"), "1").unwrap();
        std::fs::write(dir.path().join("a.txt"), "2").unwrap();
        let e = collect(&[dir.path().join("x"), dir.path().join("a.txt")], "--input").unwrap_err();
        assert!(e.contains("`a.txt`"), "{e}");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symbolic_links() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("secret.txt");
        std::fs::write(&outside, "secret").unwrap();
        let root = dir.path().join("inputs");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        symlink(&outside, root.join("link.txt")).unwrap();
        let e = collect(std::slice::from_ref(&root), "--input").unwrap_err();
        assert!(
            e.contains("link.txt") && e.contains("is a symbolic link"),
            "{e}"
        );

        std::fs::remove_file(root.join("link.txt")).unwrap();
        symlink(dir.path(), root.join("up")).unwrap();
        let e = collect(std::slice::from_ref(&root), "--input").unwrap_err();
        assert!(e.contains("up") && e.contains("is a symbolic link"), "{e}");

        let single = dir.path().join("single.txt");
        symlink(&outside, &single).unwrap();
        let e = collect(&[single], "--input").unwrap_err();
        assert!(
            e.contains("single.txt") && e.contains("is a symbolic link"),
            "{e}"
        );
        let linked_dir = dir.path().join("linked");
        symlink(&root, &linked_dir).unwrap();
        let e = collect(&[linked_dir], "--input").unwrap_err();
        assert!(e.contains("is a symbolic link"), "{e}");
    }

    #[test]
    fn refuses_more_inputs_than_a_work_order_takes() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..MAX_INPUTS {
            std::fs::write(dir.path().join(format!("{n:03}.txt")), "x").unwrap();
        }
        assert_eq!(
            collect(&[dir.path().to_path_buf()], "--input")
                .unwrap()
                .len(),
            MAX_INPUTS
        );
        std::fs::write(dir.path().join("one-more.txt"), "x").unwrap();
        let e = collect(&[dir.path().to_path_buf()], "--input").unwrap_err();
        assert!(
            e.contains("101 input files") && e.contains("at most 100"),
            "{e}"
        );
    }

    #[test]
    fn sizes_for_people() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(999), "999 B");
        assert_eq!(human_size(1234), "1.2 KB");
        assert_eq!(human_size(3_400_000), "3.4 MB");
        assert_eq!(human_size(12_000_000_000), "12.0 GB");
    }
}
