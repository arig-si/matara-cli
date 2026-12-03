//! TEMPORARY: converts a config file from matara-cli 0.3.0 and earlier, which held tokens inline under their
//! addresses. To remove it, delete this file, its `mod` line in `main.rs` and its call in `config::load`.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::config::{self, Config, DOCKER_TARGET, Target, target_key, write_file};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldConfig {
    current: Option<String>,
    docker: Option<String>,
    #[serde(default)]
    targets: BTreeMap<String, String>,
}

/// Converts `text`, the content of the config at `path`, when it is in the old format: each token moves to a file of
/// its own and the config is rewritten. Returns nothing for any other content.
pub fn migrate(path: &Path, text: &str) -> Result<Option<Config>, String> {
    let Ok(old) = serde_norway::from_str::<OldConfig>(text) else {
        return Ok(None);
    };
    if old.docker.is_none() && old.targets.is_empty() {
        return Ok(None);
    }
    let folder = std::path::absolute(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .with_file_name("");
    let docker = old.docker.as_deref().map(target_key);
    let current = old.current.as_deref().map(target_key);
    let mut converted = Config::default();
    let mut names = BTreeSet::from([DOCKER_TARGET.to_owned()]);
    for (url, token) in &old.targets {
        let url = target_key(url);
        let name = if docker.as_ref() == Some(&url) {
            DOCKER_TARGET.to_owned()
        } else {
            new_name(&url, &mut names)
        };
        let token_file = save_token(&folder, &name, token.trim())?;
        if current.as_ref() == Some(&url) {
            converted.current = Some(name.clone());
        }
        converted.targets.insert(name, Target { url, token_file });
    }
    let text = serde_norway::to_string(&converted).map_err(|e| e.to_string())?;
    write_file(path, &text, 0o600)?;
    eprintln!(
        "Converted {} to named targets, with each token in its own file. `matara use` now takes one of these names: {}",
        path.display(),
        converted
            .targets
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(Some(converted))
}

/// A target name made from the address's host and port, e.g. `matara.example.com` or `localhost-18081`.
fn new_name(url: &str, taken: &mut BTreeSet<String>) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split('/').next().unwrap_or(rest);
    let base: String = host
        .rsplit('@')
        .next()
        .unwrap_or(host)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let base = base.trim_matches(['-', '.']);
    let base = if base.is_empty() { "matara" } else { base };
    let mut name = base.to_owned();
    let mut n = 1;
    while !taken.insert(name.clone()) {
        n += 1;
        name = format!("{base}-{n}");
    }
    name
}

/// Writes the token to a private file, never over a file that holds something else. The local stack's token goes into
/// the default stack folder when there is one; every other token goes beside the config.
fn save_token(folder: &Path, name: &str, token: &str) -> Result<PathBuf, String> {
    let stack = (name == DOCKER_TARGET)
        .then(config::home)
        .and_then(Result::ok)
        .map(|home| home.join(".matara/docker/secrets"))
        .filter(|secrets| secrets.is_dir())
        .map(|secrets| secrets.join("owner-token"));
    let beside = (1..).map(|n| match n {
        1 => folder.join(format!("{name}-token")),
        n => folder.join(format!("{name}-token-{n}")),
    });
    for file in stack.into_iter().chain(beside) {
        if config::read_token(&file)?.is_some_and(|held| held != token) {
            continue;
        }
        write_file(&file, &format!("{token}\n"), 0o600)?;
        return Ok(file);
    }
    Err(format!("no free file for a token in {}", folder.display()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn moves_each_token_to_a_private_file_and_leaves_other_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let taken = dir.path().join("matara.example.com-token");
        std::fs::write(&taken, "someone-elses\n").unwrap();
        let old = "current: https://matara.example.com\ntargets:\n  https://matara.example.com: mtr_a\n  http://localhost:18081: mtr_b\n";

        let new = migrate(&path, old).unwrap().unwrap();

        assert_eq!(new.current.as_deref(), Some("matara.example.com"));
        let remote = &new.targets["matara.example.com"];
        assert_eq!(remote.url, "https://matara.example.com");
        assert_eq!(
            remote.token_file,
            dir.path().join("matara.example.com-token-2")
        );
        assert_eq!(std::fs::read_to_string(taken).unwrap(), "someone-elses\n");
        for (name, token) in [
            ("matara.example.com", "mtr_a"),
            ("localhost-18081", "mtr_b"),
        ] {
            let file = &new.targets[name].token_file;
            assert_eq!(config::read_token(file).unwrap().as_deref(), Some(token));
            let mode = std::fs::metadata(file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(!written.contains("mtr_"), "{written}");
        assert!(migrate(&path, &written).unwrap().is_none());
    }

    #[test]
    fn leaves_other_content_alone() {
        let path = Path::new("/nonexistent/config.yaml");
        for text in [
            "",
            "targets: {}\n",
            "current: a\ntargets:\n  a:\n    url: http://localhost:1\n    token_file: /t\n",
            "not: [valid",
        ] {
            assert!(migrate(path, text).unwrap().is_none(), "{text:?}");
        }
    }
}
