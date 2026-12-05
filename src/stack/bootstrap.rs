//! Bootstrap the Phoenix release and keep the owner and runtime credentials private.

use std::{fs, io::ErrorKind, path::Path};

use super::{Compose, say};
use crate::{
    api::{self, Client, Error},
    archive::sha256_hex,
    config::{self, Config, Target, write_file},
};

const OWNER_EMAIL: &str = "owner@example.com";
pub const OWNER_PASSWORD: &str = "secrets/owner-password";
pub const OWNER_TOKEN: &str = "secrets/owner-token";
pub const RUNTIME_TOKEN: &str = "secrets/runtime-token";

pub fn owner(compose: &Compose, dir: &Path, url: &str, target_name: &str) -> Result<(), String> {
    let mut saved = config::load()?;
    for token in owner_tokens(&saved, dir, url)? {
        if token_works(url, &token)? {
            return save_owner_token(&mut saved, dir, url, &token, target_name);
        }
    }

    let answer = compose
        .run(&["exec", "-T", "matara", "bin/first-owner", OWNER_EMAIL])
        .map_err(|e| format!(
            "{e}\nIf the owner already exists, sign in at {url}/users/log-in and save a valid owner API token in {}.",
            dir.join(OWNER_TOKEN).display()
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
    save_owner_token(&mut saved, dir, url, token, target_name)
}

/// The owner tokens this machine holds for the stack: the one in its folder, then one a target has for its address.
pub fn owner_tokens(saved: &Config, dir: &Path, url: &str) -> Result<Vec<String>, String> {
    let mut tokens: Vec<_> = config::read_token(&dir.join(OWNER_TOKEN))?
        .into_iter()
        .collect();
    if let Some((name, target)) = saved.target_for(url)
        && let Ok(token) = target.token(name)
        && !tokens.contains(&token)
    {
        tokens.push(token);
    }
    Ok(tokens)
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

/// Keeps the token in the stack's folder and points the stack's target at it. The selected target stays as it is.
fn save_owner_token(
    saved: &mut Config,
    dir: &Path,
    url: &str,
    token: &str,
    target_name: &str,
) -> Result<(), String> {
    let file = dir.join(OWNER_TOKEN);
    write_file(&file, &format!("{token}\n"), 0o600)?;
    let token_file = std::path::absolute(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let target = Target {
        url: config::target_key(url),
        token_file,
    };
    if saved.targets.get(target_name) != Some(&target) {
        saved.targets.insert(target_name.to_owned(), target);
        let path = config::save(saved)?;
        say(format!(
            "Saved the target {target_name} in {}.",
            path.display()
        ));
    }
    match saved.current.as_deref() {
        Some(c) if c == target_name => {}
        Some(c) => say(format!(
            "`matara` still uses {c}. To use this Matara instead, run `matara use {target_name}`, or pass --target {target_name} to one command."
        )),
        None => say(format!(
            "To use it, run `matara use {target_name}`, or pass --target {target_name} to one command."
        )),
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
