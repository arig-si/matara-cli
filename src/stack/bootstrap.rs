//! The identities of a fresh Matara on Docker: the CLI's own token, and matara-docker's.

use std::path::Path;

use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Compose, say};
use crate::{
    api::{self, Client, Error, Payload},
    config::{self, Config, write_file},
};

const CLI_TOKEN_NAME: &str = "matara-cli";
const SUPERVISOR_NAME: &str = "matara-docker";
/// Every scope an admin may hold.
const SCOPES: [&str; 5] = ["read", "work", "outcomes:write", "floors:write", "admin"];

/// The token of the CLI for this Matara, made by the engine's own command the first time, saved with the address,
/// and kept after that. Never printed. The install has one saved address whatever its port: when the port changed,
/// the token moves to the new address.
pub fn first_credential(compose: &Compose, url: &str, replace: bool) -> Result<String, String> {
    let mut saved = config::load()?;
    let key = config::target_key(url);
    let earlier = saved.docker.clone();
    let candidate = saved
        .token_for(url)
        .or_else(|| earlier.as_deref().and_then(|e| saved.token_for(e)))
        .map(str::to_owned);
    if let Some(token) = candidate.filter(|_| !replace)
        && token_works(url, &token)?
    {
        adopt(&mut saved, &key, &token)?;
        return Ok(token);
    }
    let mut args = vec![
        "exec",
        "-T",
        "matara",
        "matara",
        "owner-token",
        "--name",
        CLI_TOKEN_NAME,
    ];
    if replace {
        args.push("--replace");
    }
    let answer: Value = serde_json::from_str(&compose.run(&args)?)
        .map_err(|e| format!("the engine's owner-token answer is not JSON: {e}"))?;
    match (answer["status"].as_str(), answer["token"].as_str()) {
        (Some("created" | "replaced"), Some(token)) => {
            adopt(&mut saved, &key, token)?;
            Ok(token.to_owned())
        }
        (Some("exists"), _) => Err("Matara already has a token for the matara command, but the copy on this machine is missing or no longer works.\nTo revoke it and make a new one, run: matara docker up --replace-token".to_owned()),
        _ => Err(format!("unexpected answer from the engine's owner-token command: {}", answer["status"])),
    }
}

/// Saves the token for this install's address, dropping the address it had before a port change. The address
/// `matara` uses by default is set only when there is none; otherwise the person is told how to switch.
fn adopt(saved: &mut Config, key: &str, token: &str) -> Result<(), String> {
    let before = saved.docker.replace(key.to_owned());
    if let Some(old) = before.filter(|o| o != key) {
        saved.targets.remove(&old);
        if saved.current.as_deref() == Some(&old) {
            saved.current = Some(key.to_owned());
        }
    }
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

/// An admin Service Account `matara-docker` exists and its token is in `token_file` (mode 0600), which is bind
/// mounted into the matara-docker container. A token that still works is kept. When the file is missing or its
/// token no longer works, the account's other tokens are revoked and one is made, so none piles up.
pub fn supervisor_identity(url: &str, admin_token: &str, token_file: &Path) -> Result<(), String> {
    let client = Client::new(api::rest_base(url)?, admin_token.to_owned())?;
    let io = |e: Error| format!("matara-docker's identity: {e}");
    let accounts = client.list("/service_accounts").map_err(io)?;
    let found = accounts
        .iter()
        .find(|a| a["name"] == SUPERVISOR_NAME && a["status"] == "active");
    let id = match found {
        Some(a) => a["id"].as_str().unwrap_or_default().to_owned(),
        None => {
            let body = json!({"name": SUPERVISOR_NAME, "role": "admin"});
            let (_, made) = client
                .write(
                    Method::POST,
                    "/service_accounts",
                    &Uuid::new_v4().to_string(),
                    Payload::Json(&body),
                )
                .map_err(io)?;
            made["id"].as_str().unwrap_or_default().to_owned()
        }
    };
    let old = std::fs::read_to_string(token_file).unwrap_or_default();
    if !old.trim().is_empty() && token_works(url, old.trim())? {
        return Ok(());
    }
    let tokens_path = format!("/service_accounts/{id}/api_tokens");
    for t in client.list(&tokens_path).map_err(io)? {
        if t["revoked_at"].is_null()
            && let Some(token_id) = t["id"].as_str()
        {
            let key = Uuid::new_v4().to_string();
            client
                .write(
                    Method::DELETE,
                    &format!("/api_tokens/{token_id}"),
                    &key,
                    Payload::None,
                )
                .map_err(io)?;
        }
    }
    let body = json!({"name": SUPERVISOR_NAME, "scopes": SCOPES});
    let (_, made) = client
        .write(
            Method::POST,
            &tokens_path,
            &Uuid::new_v4().to_string(),
            Payload::Json(&body),
        )
        .map_err(io)?;
    let secret = made["secret"]
        .as_str()
        .ok_or("Matara made no token for matara-docker")?;
    write_file(token_file, secret, 0o600)
}
