//! The CLI's own config file: the named targets that later commands use when no flag or variable gives an address
//! and a token. Each token is kept in its own file; the config holds only its path.
//! `matara docker up` writes the `docker` target. The config is private to the user (mode 0600).

use std::{
    collections::BTreeMap,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::config_migration;

/// The name of the target for the Matara that `matara docker up` runs.
pub const DOCKER_TARGET: &str = "docker";

/// The Mataras this machine has a token for, and which one `matara` talks to when no flag or variable names one.
/// A token is only ever sent to the address of its own target.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    /// The name of the target used when no address is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    #[serde(default)]
    pub targets: BTreeMap<String, Target>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub url: String,
    /// The file holding the access token. A relative path starts at the config file's folder.
    pub token_file: PathBuf,
}

/// The address without a trailing slash or `/rest/v1`, so `https://m.example.com/` and
/// `https://m.example.com/rest/v1` are one address.
pub fn target_key(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    u.strip_suffix("/rest/v1").unwrap_or(u).to_owned()
}

impl Config {
    /// The target used when no address is given.
    pub fn current_target(&self) -> Result<Option<(&str, &Target)>, String> {
        let Some(name) = &self.current else {
            return Ok(None);
        };
        match self.targets.get(name) {
            Some(target) => Ok(Some((name, target))),
            None => Err(format!(
                "the config names {name:?} as current, but has no target of that name; {}",
                self.names()
            )),
        }
    }

    pub fn target(&self, target_name: &str) -> Result<(&str, &Target), String> {
        self.targets
            .get_key_value(target_name)
            .map(|(target_name, target)| (target_name.as_str(), target))
            .ok_or_else(|| format!("there is no target {target_name:?}; {}", self.names()))
    }

    /// The target for this address. When several have it, the current one wins, then `docker`.
    pub fn target_for(&self, url: &str) -> Option<(&str, &Target)> {
        let key = target_key(url);
        let matches = |(_, t): &(&String, &Target)| target_key(&t.url) == key;
        [self.current.as_deref(), Some(DOCKER_TARGET)]
            .into_iter()
            .flatten()
            .filter_map(|name| self.targets.get_key_value(name))
            .find(matches)
            .or_else(|| self.targets.iter().find(matches))
            .map(|(name, target)| (name.as_str(), target))
    }

    /// Makes the target `name` the one used when no address is given.
    pub fn switch_to(&mut self, name: &str) -> Result<&Target, String> {
        let Some(target) = self.targets.get(name) else {
            return Err(format!("there is no target {name:?}; {}", self.names()));
        };
        self.current = Some(name.to_owned());
        Ok(target)
    }

    fn names(&self) -> String {
        if self.targets.is_empty() {
            return "no targets are saved".to_owned();
        }
        format!(
            "the targets are: {}",
            self.targets.keys().cloned().collect::<Vec<_>>().join(", ")
        )
    }
}

impl Target {
    /// Reads the token from this target's file.
    pub fn token(&self, name: &str) -> Result<String, String> {
        let file = if self.token_file.is_absolute() {
            self.token_file.clone()
        } else {
            path()?.with_file_name("").join(&self.token_file)
        };
        let hint = if name == DOCKER_TARGET {
            "; run `matara docker up`"
        } else {
            ""
        };
        read_token(&file)
            .and_then(|token| token.ok_or_else(|| format!("{}: no token there", file.display())))
            .map_err(|e| format!("target {name:?}: token file {e}{hint}"))
    }
}

/// The token in `file`, or nothing when the file is missing or empty.
pub fn read_token(file: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(text.trim().to_owned()).filter(|t| !t.is_empty())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// `$MATARA_CONFIG`, else `$XDG_CONFIG_HOME/matara/config.yaml`, else `~/.config/matara/config.yaml`.
pub fn path() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("MATARA_CONFIG").filter(|p| !p.is_empty()) {
        return Ok(p.into());
    }
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|p| !p.is_empty()) {
        Some(x) => PathBuf::from(x),
        None => home()?.join(".config"),
    };
    Ok(base.join("matara").join("config.yaml"))
}

pub fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "cannot find your home folder: HOME is not set".to_owned())
}

pub fn load() -> Result<Config, String> {
    let path = path()?;
    match std::fs::read_to_string(&path) {
        Ok(text) => match config_migration::migrate(&path, &text)? {
            Some(config) => Ok(config),
            None => serde_norway::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub fn save(config: &Config) -> Result<PathBuf, String> {
    let path = path()?;
    let text = serde_norway::to_string(config).map_err(|e| e.to_string())?;
    write_file(&path, &text, 0o600)?;
    Ok(path)
}

/// Writes `text` to `path` with `mode`, making the folder (private to the user) when it is missing.
pub fn write_file(path: &Path, text: &str, mode: u32) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)
        .map_err(fail)?;
    // `mode` applies only to a new file; an older one may have been looser.
    file.set_permissions(std::fs::Permissions::from_mode(mode))
        .map_err(fail)?;
    file.write_all(text.as_bytes()).map_err(fail)
}

/// Makes `dir` when it is missing, private to the user. A folder that exists is left as it is.
pub fn create_private_dir(dir: &Path) -> Result<(), String> {
    if dir.exists() {
        return Ok(());
    }
    let fail = |e: std::io::Error| format!("{}: {e}", dir.display());
    std::fs::create_dir_all(dir).map_err(fail)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(url: &str, token_file: &str) -> Target {
        Target {
            url: url.into(),
            token_file: token_file.into(),
        }
    }

    #[test]
    fn saves_privately_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b/config.yaml");
        let saved = Config {
            current: Some("docker".into()),
            targets: [("docker".to_owned(), target("http://localhost:18080", "/t"))].into(),
        };
        write_file(&path, &serde_norway::to_string(&saved).unwrap(), 0o600).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let back: Config =
            serde_norway::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back, saved);
    }

    #[test]
    fn a_target_is_found_only_by_its_own_address() {
        let mut c = Config::default();
        c.targets
            .insert("a".into(), target("http://localhost:1/", "/a"));
        c.targets
            .insert("docker".into(), target("http://localhost:1", "/d"));
        let found = |c: &Config, url| c.target_for(url).map(|(name, _)| name.to_owned());
        assert_eq!(
            found(&c, "http://localhost:1/rest/v1/").as_deref(),
            Some("docker")
        );
        assert_eq!(found(&c, "https://other.example.com"), None);
        assert!(c.switch_to("other").is_err());
        c.switch_to("a").unwrap();
        assert_eq!(found(&c, "http://localhost:1").as_deref(), Some("a"));
    }

    #[test]
    fn tightens_a_file_that_was_looser() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "x").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_file(&path, "y", 0o600).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
