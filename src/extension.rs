//! Installation-wide registry and Floor Revision reference status.

use reqwest::Method;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    api::{Client, Error},
    cli::{ExtensionCommand, FloorExtensionCommand, Output},
    create::{Sourced, find_floor},
    floor,
    floor_def::is_extension_identifier,
    term::printable,
};

#[derive(Deserialize, Serialize)]
pub(crate) struct Metadata {
    pub identifier: String,
    pub websocket_url: String,
    pub enabled: bool,
    pub registered_at: String,
}

impl Metadata {
    fn text(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}",
            printable(&self.identifier),
            printable(&self.websocket_url),
            if self.enabled { "enabled" } else { "disabled" },
            printable(&self.registered_at)
        )
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Registration {
    #[serde(flatten)]
    pub metadata: Metadata,
    pub key: String,
}

#[derive(Deserialize, Serialize)]
struct Reference {
    identifier: String,
    registered: bool,
}

pub fn run(client: &Client, command: &ExtensionCommand, output: Output) -> Result<(), String> {
    match command {
        ExtensionCommand::Register {
            identifier,
            websocket_url,
        } => {
            let row = register(client, identifier, websocket_url, None)?;
            match output {
                Output::Json => println!("{}", json!({ "data": row })),
                Output::Text => println!("{}\t{}", row.metadata.text(), printable(&row.key)),
            }
        }
        ExtensionCommand::List => {
            let rows = registrations(client)?;
            match output {
                Output::Json => println!("{}", json!({ "data": rows })),
                Output::Text => rows.iter().for_each(|row| println!("{}", row.text())),
            }
        }
        ExtensionCommand::Enable { identifier } => {
            print_row(&set_enabled(client, identifier, true)?, output);
        }
        ExtensionCommand::Disable { identifier } => {
            print_row(&set_enabled(client, identifier, false)?, output);
        }
        ExtensionCommand::Remove { identifier } => {
            let path = registry_path(identifier)?;
            print_row(
                &write(client, Method::DELETE, &path, None, "remove")?,
                output,
            );
        }
    }
    Ok(())
}

fn print_row(row: &Metadata, output: Output) {
    match output {
        Output::Json => println!("{}", json!({ "data": row })),
        Output::Text => println!("{}", row.text()),
    }
}

pub fn status(
    client: &Client,
    command: &FloorExtensionCommand,
    output: Output,
) -> Result<(), String> {
    let FloorExtensionCommand::Status { floor, revision } = command;
    let floor = find_floor(
        client,
        &Sourced {
            value: floor.clone(),
            from: "the Floor argument".to_owned(),
        },
    )?;
    let id = match revision {
        Some(id) if floor::revision(client, &floor.id, id)?.is_none() => {
            return Err(format!(
                "Floor {:?} has no Revision {}",
                printable(&floor.name),
                printable(id)
            ));
        }
        Some(id) => id,
        None => &floor.default_revision_id,
    };
    let rows: Vec<Reference> = list(
        client,
        &format!("/revisions/{id}/extension-references"),
        "check",
    )?;
    match output {
        Output::Json => println!("{}", json!({ "data": rows })),
        Output::Text => {
            for row in rows {
                let state = if row.registered {
                    "registered"
                } else {
                    "missing"
                };
                println!("{}\t{state}", printable(&row.identifier));
            }
        }
    }
    Ok(())
}

pub(crate) fn registrations(client: &Client) -> Result<Vec<Metadata>, String> {
    list(client, "/extensions", "list")
}

pub(crate) fn register(
    client: &Client,
    identifier: &str,
    websocket_url: &str,
    enabled: Option<bool>,
) -> Result<Registration, String> {
    let path = registry_path(identifier)?;
    let mut body = json!({ "websocket_url": websocket_url });
    if let Some(enabled) = enabled {
        body["enabled"] = json!(enabled);
    }
    write(client, Method::PUT, &path, Some(&body), "register")
}

pub(crate) fn set_enabled(
    client: &Client,
    identifier: &str,
    enabled: bool,
) -> Result<Metadata, String> {
    let path = registry_path(identifier)?;
    let body = json!({ "enabled": enabled });
    let action = if enabled { "enable" } else { "disable" };
    write(client, Method::PATCH, &path, Some(&body), action)
}

pub(crate) fn remove_if_present(client: &Client, identifier: &str) -> Result<(), String> {
    let path = registry_path(identifier)?;
    match client.write(Method::DELETE, &path, None) {
        Ok(_) => Ok(()),
        Err(Error::Refused(problem)) if problem.status == 404 => Ok(()),
        Err(error) => Err(extension_error("remove", error)),
    }
}

fn registry_path(identifier: &str) -> Result<String, String> {
    if !is_extension_identifier(identifier) {
        return Err("identifier: expected a lowercase reverse-domain name".to_owned());
    }
    Ok(format!("/extensions/{identifier}"))
}

fn list<T: DeserializeOwned>(client: &Client, path: &str, action: &str) -> Result<Vec<T>, String> {
    let rows = client.list(path).map_err(|e| extension_error(action, e))?;
    serde_json::from_value(Value::Array(rows))
        .map_err(|_| "Matara returned invalid Extension metadata".to_owned())
}

fn write<T: DeserializeOwned>(
    client: &Client,
    method: Method,
    path: &str,
    body: Option<&Value>,
    action: &str,
) -> Result<T, String> {
    let (_, mut response) = client
        .write(method, path, body)
        .map_err(|e| extension_error(action, e))?;
    serde_json::from_value(response["data"].take())
        .map_err(|_| "Matara returned invalid Extension metadata".to_owned())
}

fn extension_error(action: &str, error: Error) -> String {
    // Registry errors cannot disclose a key even if a server sends it in a response body.
    match error {
        Error::Refused(p) => {
            let reason = match p.status {
                401 => ": authentication required",
                403 => ": permission denied",
                404 => ": resource not found",
                422 if p
                    .fields
                    .iter()
                    .any(|(field, _, _)| field == "/websocket_url") =>
                {
                    ": WebSocket URL must be a ws:// or wss:// URL with a host"
                }
                422 if p.fields.iter().any(|(field, _, _)| field == "/identifier") => {
                    ": identifier must be a lowercase reverse-domain name"
                }
                _ => "",
            };
            format!("could not {action} Extensions (HTTP {}){reason}", p.status)
        }
        Error::Unreachable(_) => {
            format!("could not {action} Extensions: no usable response from Matara")
        }
    }
}
