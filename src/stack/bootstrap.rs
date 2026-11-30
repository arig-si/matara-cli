//! Bootstrap the Phoenix release and keep the owner and runtime credentials private.

use std::{fs, io::ErrorKind, path::Path};

use super::{Compose, say};
use crate::{
    api::{self, Client, Error},
    archive::sha256_hex,
    config::{self, Config, write_file},
};

const OWNER_EMAIL: &str = "owner@example.com";
pub const OWNER_PASSWORD: &str = "secrets/owner-password";
pub const RUNTIME_TOKEN: &str = "secrets/runtime-token";

pub fn owner(compose: &Compose, dir: &Path, url: &str) -> Result<(), String> {
    let mut saved = config::load()?;
    let key = config::target_key(url);
    if let Some(token) = saved.token_for(url).map(str::to_owned)
        && token_works(url, &token)?
    {
        return save_owner_token(&mut saved, &key, &token);
    }

    let answer = compose
        .run(&["exec", "-T", "matara", "bin/first-owner", OWNER_EMAIL])
        .map_err(|e| format!(
            "{e}\nIf the owner already exists, sign in at {url}/users/log-in and save a valid owner API token for {url} in the CLI config."
        ))?;
    let field = |prefix| {
        answer
            .lines()
            .find_map(|line| line.strip_prefix(prefix))
            .filter(|value| !value.is_empty())
            .ok_or("bin/first-owner did not return the owner password and token")
    };
    let password = field("Password: ")?;
    let token = field("Token: ")?;
    let path = dir.join(OWNER_PASSWORD);
    write_file(&path, password, 0o600)?;
    say(format!(
        "Sign in at {url}/users/log-in as {OWNER_EMAIL}. The password is in {}.",
        path.display()
    ));
    save_owner_token(&mut saved, &key, token)
}

/// The runtime container is recreated when the bind-mounted credential changes.
pub fn runtime(compose: &Compose, dir: &Path, url: &str) -> Result<String, String> {
    let path = dir.join(RUNTIME_TOKEN);
    match fs::read_to_string(&path) {
        Ok(token) if !token.trim().is_empty() && token_works(url, token.trim())? => {
            return Ok(sha256_hex(token.trim().as_bytes()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }

    let token = compose.run(&[
        "exec",
        "-T",
        "matara",
        "sh",
        "-ec",
        r#"dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
bin/runtime-token "$1" "$dir/token" >&2
cat "$dir/token""#,
        "sh",
        OWNER_EMAIL,
    ])?;
    let token = token.trim();
    if token.is_empty() || token.split_whitespace().count() != 1 {
        return Err("bin/runtime-token did not return a credential".to_owned());
    }
    write_file(&path, &format!("{token}\n"), 0o600)?;
    Ok(sha256_hex(token.as_bytes()))
}

/// Saves the token for this address and sets the default address if there is none.
fn save_owner_token(saved: &mut Config, key: &str, token: &str) -> Result<(), String> {
    saved.docker = Some(key.to_owned());
    saved.targets.insert(key.to_owned(), token.to_owned());
    let first = saved.current.is_none();
    if first {
        saved.current = Some(key.to_owned());
    }
    let path = config::save(saved)?;
    match saved.current.as_deref() {
        Some(c) if first => say(format!(
            "Saved a token for {c} in {}; `matara` uses it from now on.",
            path.display()
        )),
        Some(c) if c != key => say(format!(
            "`matara` still uses {c}. To use this Matara instead, run: matara use {key}"
        )),
        _ => {}
    }
    Ok(())
}

/// True when Matara accepts the token; false when it refuses it.
fn token_works(url: &str, token: &str) -> Result<bool, String> {
    let client = Client::new(api::rest_base(url)?, token.to_owned())?;
    match client.get("/floors?limit=1") {
        Ok(_) => Ok(true),
        Err(Error::Refused(p)) if p.status == 401 => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}
