//! `docker.env`: what `matara docker up` chose (ports, images) and generated (secrets), kept next to the compose file
//! with mode 0600. Compose reads it for its `${...}` values; secrets are made once and then kept.

use std::{collections::BTreeMap, path::Path};

use uuid::Uuid;

use crate::config::write_file;

pub const FILE: &str = "docker.env";

#[derive(Debug, Default)]
pub struct Settings(BTreeMap<String, String>);

impl Settings {
    pub fn load(dir: &Path) -> Result<Settings, String> {
        let path = dir.join(FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Settings::default()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        Ok(Settings(
            text.lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
                .collect(),
        ))
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        let text: String = self.0.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        write_file(&dir.join(FILE), &text, 0o600)
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        self.0.insert(key.to_owned(), value.into());
    }

    /// The secret `key`, made on first use and the same afterwards.
    pub fn secret(&mut self, key: &str) -> String {
        self.0.entry(key.to_owned()).or_insert_with(random).clone()
    }
}

/// 64 hex characters from two random UUIDs (244 random bits). Hex is also valid base64, which the engine's secret
/// key must be, and has nothing that needs quoting in a URL or a file.
fn random() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_made_once_and_kept_across_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Settings::default();
        let a = s.secret("POSTGRES_PASSWORD");
        assert_eq!(a.len(), 64);
        assert_eq!(s.secret("POSTGRES_PASSWORD"), a);
        s.set("MATARA_PORT", "18080");
        s.save(dir.path()).unwrap();
        let mut back = Settings::load(dir.path()).unwrap();
        assert_eq!(back.secret("POSTGRES_PASSWORD"), a);
        assert_eq!(back.get("MATARA_PORT"), Some("18080"));
        assert_ne!(back.secret("OTHER"), a);
    }
}
