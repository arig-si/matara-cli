//! The CLI's own config file: the address and token that later commands use when no flag or variable gives them.
//! `matara docker up` writes it; it is private to the user (mode 0600).

use std::{
    collections::BTreeMap,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// The addresses of Matara this machine has a token for, and which one `matara` talks to when no flag or variable
/// names one. A token is only ever sent to the address it is saved under.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    /// The address used when none is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// The address of the Matara that `matara docker up` runs, whatever port it has now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker: Option<String>,
    #[serde(default)]
    pub targets: BTreeMap<String, String>,
}

/// The address without a trailing slash or `/rest/v1`, so `https://m.example.com/` and
/// `https://m.example.com/rest/v1` are one target.
pub fn target_key(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    u.strip_suffix("/rest/v1").unwrap_or(u).to_owned()
}

impl Config {
    pub fn token_for(&self, url: &str) -> Option<&str> {
        self.targets.get(&target_key(url)).map(String::as_str)
    }

    /// Makes `url` the address used when none is given; it must have a token.
    pub fn switch_to(&mut self, url: &str) -> Result<(), String> {
        let key = target_key(url);
        if !self.targets.contains_key(&key) {
            return Err(format!(
                "no token is saved for {key}; the addresses with one are: {}",
                self.targets.keys().cloned().collect::<Vec<_>>().join(", ")
            ));
        }
        self.current = Some(key);
        Ok(())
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
        Ok(text) => serde_norway::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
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

    #[test]
    fn saves_privately_and_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b/config.yaml");
        let saved = Config {
            current: Some("http://localhost:18080".into()),
            docker: None,
            targets: [("http://localhost:18080".to_owned(), "mtr_x".to_owned())].into(),
        };
        write_file(&path, &serde_norway::to_string(&saved).unwrap(), 0o600).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let back: Config =
            serde_norway::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back, saved);
    }

    #[test]
    fn a_token_belongs_to_its_own_address() {
        let mut c = Config::default();
        c.targets
            .insert("http://localhost:1".into(), "mtr_a".into());
        assert_eq!(c.token_for("http://localhost:1/rest/v1/"), Some("mtr_a"));
        assert_eq!(c.token_for("https://other.example.com"), None);
        assert!(c.switch_to("https://other.example.com").is_err());
        c.switch_to("http://localhost:1/").unwrap();
        assert_eq!(c.current.as_deref(), Some("http://localhost:1"));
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
