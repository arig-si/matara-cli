//! Named Floor secret operations. Only metadata is printed.

use std::{
    fs::File,
    io::{self, IsTerminal, Read},
    path::Path,
};

use reqwest::Method;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    api::{Client, Error},
    cli::{Output, SecretCommand},
    create::{Sourced, find_floor},
    floor,
    floor_def::is_key,
    term::printable,
};

const MAX_VALUE_BYTES: usize = 8192;

#[derive(Deserialize, Serialize)]
struct Metadata {
    name: String,
    last_set_at: String,
}

impl Metadata {
    fn print(&self) {
        println!(
            "{}\t{}",
            printable(&self.name),
            printable(&self.last_set_at)
        );
    }
}

#[derive(Deserialize, Serialize)]
struct Reference {
    name: String,
    set: bool,
}

pub fn run(client: &Client, command: &SecretCommand, output: Output) -> Result<(), String> {
    use SecretCommand::{Delete, List, Set, Status};

    let name = match command {
        Delete { floor, .. } | List { floor } | Set { floor, .. } | Status { floor, .. } => floor,
    };
    let floor = find_floor(
        client,
        &Sourced {
            value: name.clone(),
            from: "the Floor argument".to_owned(),
        },
    )?;
    let collection = format!("/floors/{}/secrets", floor.id);
    match command {
        List { .. } => {
            let rows: Vec<Metadata> = list(client, &collection)?;
            match output {
                Output::Json => println!("{}", json!({ "data": rows })),
                Output::Text => rows.iter().for_each(Metadata::print),
            }
        }
        Set { name, file, .. } => {
            let path = secret_path(&collection, name)?;
            let value = read_value(file.as_deref())?;
            let body = json!({ "value": value });
            mutate(client, Method::PUT, &path, Some(&body), output)?;
        }
        Delete { name, .. } => {
            let path = secret_path(&collection, name)?;
            mutate(client, Method::DELETE, &path, None, output)?;
        }
        Status { revision, .. } => {
            let id = match revision {
                Some(id) => {
                    if floor::revision(client, &floor.id, id)?.is_none() {
                        return Err(format!(
                            "Floor {:?} has no Revision {}",
                            printable(&floor.name),
                            printable(id)
                        ));
                    }
                    id
                }
                None => &floor.default_revision_id,
            };
            let rows: Vec<Reference> = list(client, &format!("/revisions/{id}/secret-references"))?;
            match output {
                Output::Json => println!("{}", json!({ "data": rows })),
                Output::Text => {
                    for row in rows {
                        let state = if row.set { "set" } else { "missing" };
                        println!("{}\t{state}", printable(&row.name));
                    }
                }
            }
        }
    }
    Ok(())
}

fn secret_path(collection: &str, name: &str) -> Result<String, String> {
    if !is_key(name) {
        return Err("NAME must be a Key (lowercase letter followed by lowercase letters, digits or hyphens, at most 64 characters)".to_owned());
    }
    Ok(format!("{collection}/{name}"))
}

fn read_value(file: Option<&Path>) -> Result<String, String> {
    let mut bytes = Vec::new();
    let limit = (MAX_VALUE_BYTES + 1) as u64;
    if let Some(path) = file {
        File::open(path)
            .and_then(|file| file.take(limit).read_to_end(&mut bytes))
            .map_err(|e| format!("could not read secret from --file: {e}"))?;
    } else {
        let stdin = io::stdin();
        if stdin.is_terminal() {
            return Err(
                "pipe the secret into --stdin or use --file PATH to avoid terminal echo".to_owned(),
            );
        }
        stdin
            .lock()
            .take(limit)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("could not read secret from --stdin: {e}"))?;
    }
    if bytes.len() > MAX_VALUE_BYTES || bytes.is_empty() {
        return Err(format!(
            "value: expected 1 to {MAX_VALUE_BYTES} ASCII bytes"
        ));
    }
    String::from_utf8(bytes)
        .ok()
        .filter(|value| value.is_ascii())
        .ok_or_else(|| "value: expected an ASCII HTTP header value".to_owned())
}

fn list<T: DeserializeOwned>(client: &Client, path: &str) -> Result<Vec<T>, String> {
    let rows = client.list(path).map_err(|e| secret_error("read", e))?;
    serde_json::from_value(Value::Array(rows))
        .map_err(|_| "Matara returned invalid Floor secret metadata".to_owned())
}

fn mutate(
    client: &Client,
    method: Method,
    path: &str,
    body: Option<&Value>,
    output: Output,
) -> Result<(), String> {
    let action = if method == Method::PUT {
        "set"
    } else {
        "delete"
    };
    let (_, mut response) = client
        .write(method, path, body)
        .map_err(|e| secret_error(action, e))?;
    let row: Metadata = serde_json::from_value(response["data"].take())
        .map_err(|_| "Matara returned invalid Floor secret metadata".to_owned())?;
    match output {
        Output::Json => println!("{}", json!({ "data": row })),
        Output::Text => row.print(),
    }
    Ok(())
}

fn secret_error(action: &str, error: Error) -> String {
    // Response bodies and redirect locations may echo submitted input.
    match error {
        Error::Refused(p)
            if action == "set" && p.fields.iter().any(|(field, _, _)| field == "/value") =>
        {
            format!(
                "could not set Floor secret (HTTP {}): value must be a single-line ASCII HTTP header value",
                p.status
            )
        }
        Error::Refused(p) => format!("could not {action} Floor secrets (HTTP {})", p.status),
        Error::Unreachable(_) => {
            format!("could not {action} Floor secrets: no usable response from Matara")
        }
    }
}
