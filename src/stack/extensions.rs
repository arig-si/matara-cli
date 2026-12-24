//! The catalog and lifecycle of Extensions managed by the local Docker stack.

use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    net::TcpListener,
    path::{Path, PathBuf},
};

use clap::Subcommand;
use serde::{Deserialize, Serialize};

use super::{Compose, Where, bootstrap, docker, settings};
use crate::{
    api::{self, Client},
    config,
    extension::{self, Metadata},
    term::printable,
};

pub(super) const COMPOSE_FILE: &str = "extensions.yaml";

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start a catalog Extension and register it with the local Matara
    Enable {
        name: String,
        /// Use a different image for this invocation
        #[arg(long, value_name = "NAME=IMAGE")]
        extension_image: Option<String>,
        #[command(flatten)]
        at: Where,
    },
    /// Stop a catalog Extension and remove its registration, keeping its data
    Disable {
        name: String,
        #[command(flatten)]
        at: Where,
    },
}

pub(super) struct Entry {
    name: &'static str,
    identifier: &'static str,
    image: &'static str,
}

const CATALOG: &[Entry] = &[Entry {
    name: "github",
    identifier: "si.arig.matara.github",
    image: "ghcr.io/arig-si/matara-ext-github:latest",
}];

impl Entry {
    fn service(&self) -> String {
        format!("extension-{}", self.name)
    }

    fn websocket_url(&self) -> String {
        format!("ws://{}:8080/matara", self.service())
    }

    fn state_path(&self, dir: &Path) -> PathBuf {
        dir.join("secrets").join(format!("{}.json", self.service()))
    }

    fn load(&self, dir: &Path) -> Result<Option<State>, String> {
        let path = self.state_path(dir);
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|_| format!("{} contains invalid Extension settings", path.display())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }

    fn save(&self, dir: &Path, state: &State) -> Result<(), String> {
        let text = serde_json::to_string(state).map_err(|e| e.to_string())?;
        replace(&self.state_path(dir), &text, 0o600)
    }

    fn forget(&self, dir: &Path) -> Result<(), String> {
        let path = self.state_path(dir);
        // A failed atomic write may have left the temporary file behind.
        for path in [path.with_extension("tmp"), path] {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(format!("{}: {error}", path.display())),
            }
        }
        Ok(())
    }

    fn registration<'a>(&self, rows: &'a [Metadata]) -> Option<&'a Metadata> {
        rows.iter().find(|row| row.identifier == self.identifier)
    }
}

#[derive(Deserialize, Serialize)]
struct State {
    enabled: bool,
    port: u16,
    owner_key: String,
    registration: Option<SavedRegistration>,
}

#[derive(Deserialize, Serialize)]
struct SavedRegistration {
    registered_at: String,
    key: String,
}

impl State {
    fn matches(&self, row: &Metadata, entry: &Entry) -> bool {
        row.websocket_url == entry.websocket_url() && self.saved(row)
    }

    fn saved(&self, row: &Metadata) -> bool {
        self.registration
            .as_ref()
            .is_some_and(|saved| saved.registered_at == row.registered_at)
    }
}

pub(super) fn lookup(name: &str) -> Result<&'static Entry, String> {
    CATALOG
        .iter()
        .find(|entry| entry.name == name)
        .ok_or_else(|| {
            let names = CATALOG
                .iter()
                .map(|entry| entry.name)
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "unknown local Extension {:?}; available: {names}",
                printable(name)
            )
        })
}

fn parse_image_override(value: &str) -> Result<(&'static Entry, &str), String> {
    let (name, image) = value
        .split_once('=')
        .filter(|(name, image)| {
            !name.is_empty()
                && !image.is_empty()
                && !image.contains(['=', '$'])
                && !image.chars().any(|c| c.is_whitespace() || c.is_control())
        })
        .ok_or("--extension-image expects NAME=IMAGE")?;
    Ok((lookup(name)?, image))
}

pub(super) fn image_overrides(values: &[String]) -> Result<HashMap<&'static str, &str>, String> {
    let mut images = HashMap::new();
    for value in values {
        let (entry, image) = parse_image_override(value)?;
        if images.insert(entry.name, image).is_some() {
            return Err(format!(
                "--extension-image was given more than once for {}",
                entry.name
            ));
        }
    }
    Ok(images)
}

fn replace(path: &Path, text: &str, mode: u32) -> Result<(), String> {
    let temporary = path.with_extension("tmp");
    config::write_file(&temporary, text, mode)?;
    fs::rename(temporary, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// The profiles keep catalog services out of normal Compose starts. Their named volumes
/// stay in the project even after a service is removed, until down --remove-data.
fn write_compose(dir: &Path) -> Result<(), String> {
    use std::fmt::Write;
    let mut yaml = String::from("services:\n");
    for entry in CATALOG {
        let service = entry.service();
        let image = entry.image;
        write!(
            yaml,
            r#"  {service}:
    profiles: ["local-extensions"]
    image: "{image}"
    init: true
    environment:
      MATARA_EXTENSION_KEY: "${{MATARA_LOCAL_EXTENSION_KEY:-}}"
      MATARA_EXTENSION_OWNER_KEY: "${{MATARA_LOCAL_EXTENSION_OWNER_KEY:-}}"
      MATARA_EXTENSION_PUBLIC_URL: "${{MATARA_LOCAL_EXTENSION_PUBLIC_URL:-}}"
    ports:
      - "127.0.0.1:${{MATARA_LOCAL_EXTENSION_PORT:-}}:8080"
    volumes:
      - {service}-data:/data
"#
        )
        .expect("writing to a string");
    }
    yaml.push_str("volumes:\n");
    for entry in CATALOG {
        writeln!(yaml, "  {}-data:", entry.service()).expect("writing to a string");
    }
    replace(&dir.join(COMPOSE_FILE), &yaml, 0o644)
}

fn new_port() -> Result<u16, String> {
    TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(|e| format!("cannot choose a loopback port for the Extension: {e}"))
}

fn registry_client(dir: &Path, url: &str) -> Result<Client, String> {
    let saved = config::load()?;
    let token = bootstrap::owner_tokens(&saved, dir, url)?
        .into_iter()
        .next()
        .ok_or_else(|| format!("no Owner API token saved for {url}. Run `matara docker up`."))?;
    Client::new(api::rest_base(url)?, token)
}

pub(super) fn run(command: &Command) -> Result<(), String> {
    let (name, at, enabled, image_override) = match command {
        Command::Enable {
            name,
            at,
            extension_image,
        } => (name, at, true, extension_image.as_deref()),
        Command::Disable { name, at } => (name, at, false, None),
    };
    let entry = lookup(name)?;
    let image = if let Some(value) = image_override {
        let (chosen, image) = parse_image_override(value)?;
        if chosen.name != entry.name {
            return Err(format!(
                "--extension-image must name Extension {}",
                entry.name
            ));
        }
        Some(image)
    } else {
        None
    };
    docker::preflight()?;
    let dir = at.path()?;
    if !dir.join("compose.yaml").is_file() {
        return Err("run `matara docker up` to set up the local Matara first".to_owned());
    }
    let _lock = super::lock_stack(&dir)?;
    let compose = at.compose()?;
    let stack = settings::Settings::load(&dir)?;
    let port = stack
        .get("MATARA_PORT")
        .ok_or("run `matara docker up` to set up the local Matara first")?;
    let state = entry.load(&dir)?;
    let services = compose.services()?;
    if !enabled && state.is_none() && !services.iter().any(|(name, _, _)| name == &entry.service())
    {
        return Ok(());
    }
    if !services
        .iter()
        .any(|(name, state, _)| name == "matara" && state == "running")
    {
        return Err("run `matara docker up` to start the local Matara first".to_owned());
    }
    let client = registry_client(&dir, &format!("http://localhost:{port}"))?;
    write_compose(&dir)?;
    if enabled {
        enable(entry, state, &dir, &compose, &client, true, image)
    } else {
        disable(entry, state, &dir, &compose, &client)?;
        println!("Extension {} disabled. Its data is kept.", entry.name);
        Ok(())
    }
}

pub(super) fn reconcile(
    dir: &Path,
    compose: &Compose,
    url: &str,
    requested: &[&Entry],
    images: &HashMap<&str, &str>,
) -> Result<(), String> {
    let mut client = None;
    for entry in CATALOG {
        let state = entry.load(dir)?;
        let requested = requested.iter().any(|chosen| chosen.name == entry.name);
        if requested || state.is_some() {
            let client = match &client {
                Some(client) => client,
                None => {
                    write_compose(dir)?;
                    client.insert(registry_client(dir, url)?)
                }
            };
            if requested || state.as_ref().is_some_and(|state| state.enabled) {
                let image = images.get(entry.name).copied();
                enable(entry, state, dir, compose, client, requested, image)?;
            } else {
                disable(entry, state, dir, compose, client)?;
            }
        }
    }
    Ok(())
}

fn enable(
    entry: &Entry,
    state: Option<State>,
    dir: &Path,
    compose: &Compose,
    client: &Client,
    requested: bool,
    image: Option<&str>,
) -> Result<(), String> {
    let rows = extension::registrations(client)?;
    let row = entry.registration(&rows);
    let websocket_url = entry.websocket_url();
    // Matara leaves the URL empty for a registration made before it connected to Extensions.
    let foreign = |row: &Metadata| {
        row.websocket_url != websocket_url
            && !(row.websocket_url.is_empty() && state.as_ref().is_some_and(|s| s.saved(row)))
    };
    if row.is_some_and(foreign) {
        return Err(format!(
            "Extension {} already has a registration with a different WebSocket URL",
            entry.identifier
        ));
    }
    let turned_off = row.is_some_and(|row| !row.enabled);

    let service = entry.service();
    let mut state = match state {
        Some(state) => state,
        None => State {
            enabled: true,
            port: new_port()?,
            owner_key: settings::random(),
            registration: None,
        },
    };
    let running = compose
        .services()?
        .iter()
        .any(|(name, state, _)| name == &service && state == "running");
    if !running && !docker::port_free("127.0.0.1", state.port) {
        state.port = new_port()?;
    }
    state.enabled = true;
    // Record the intent before PUT. If the reply or subsequent save is lost, the
    // saved timestamp will not match, so the next attempt can safely issue a new key.
    entry.save(dir, &state)?;
    if !row.is_some_and(|row| state.matches(row, entry)) {
        let keep_off = (turned_off && !requested).then_some(false);
        let registration = extension::register(client, entry.identifier, &websocket_url, keep_off)?;
        state.registration = Some(SavedRegistration {
            registered_at: registration.metadata.registered_at,
            key: registration.key,
        });
        entry.save(dir, &state)?;
    } else if turned_off && requested {
        extension::set_enabled(client, entry.identifier, true)?;
    }
    let key = &state
        .registration
        .as_ref()
        .expect("registration reconciled")
        .key;
    let port = state.port.to_string();
    let url = format!("http://127.0.0.1:{port}");
    compose.extension_up(
        &service,
        image,
        &[
            ("MATARA_LOCAL_EXTENSION_KEY", key),
            ("MATARA_LOCAL_EXTENSION_OWNER_KEY", &state.owner_key),
            ("MATARA_LOCAL_EXTENSION_PUBLIC_URL", &url),
            ("MATARA_LOCAL_EXTENSION_PORT", &port),
        ],
    )?;
    if requested {
        println!(
            "Extension {} owner page: {url}/#key={}",
            entry.name, state.owner_key
        );
    }
    Ok(())
}

fn disable(
    entry: &Entry,
    state: Option<State>,
    dir: &Path,
    compose: &Compose,
    client: &Client,
) -> Result<(), String> {
    let mut state = state;
    if let Some(state) = &mut state {
        state.enabled = false;
        entry.save(dir, state)?;
    }
    let rows = extension::registrations(client)?;
    if entry.registration(&rows).is_some_and(|row| {
        row.websocket_url == entry.websocket_url()
            || row.websocket_url.is_empty() && state.as_ref().is_some_and(|s| s.saved(row))
    }) {
        extension::remove_if_present(client, entry.identifier)?;
    }
    let service = entry.service();
    compose.run(&[
        "--profile",
        "local-extensions",
        "rm",
        "--stop",
        "--force",
        &service,
    ])?;
    entry.forget(dir)
}

pub(super) fn remove_state(dir: &Path) -> Result<(), String> {
    for entry in CATALOG {
        entry.forget(dir)?;
    }
    Ok(())
}

pub(super) fn enabled_services(dir: &Path) -> Result<Vec<String>, String> {
    let mut services = Vec::new();
    for entry in CATALOG {
        if entry.load(dir)?.is_some_and(|state| state.enabled) {
            services.push(entry.service());
        }
    }
    Ok(services)
}

pub(super) fn status(
    dir: &Path,
    url: &str,
    services: &[(String, String, String)],
) -> Result<Vec<(&'static str, &'static str)>, String> {
    let matara_running = services
        .iter()
        .any(|(name, state, _)| name == "matara" && state == "running");
    let mut registrations = None;
    let mut statuses = Vec::new();
    for entry in CATALOG {
        let state = entry.load(dir)?;
        let service = entry.service();
        let running = services
            .iter()
            .any(|(name, state, _)| name == &service && state == "running");
        let status = match state {
            None if running => "incomplete (container running)",
            None => "disabled",
            Some(state) if !state.enabled => "disable pending",
            Some(_) if !matara_running => "enabled (stack stopped)",
            Some(state) => {
                let rows = registrations.get_or_insert_with(|| {
                    registry_client(dir, url).and_then(|client| extension::registrations(&client))
                });
                match rows {
                    Ok(rows) => match entry
                        .registration(rows)
                        .filter(|row| state.matches(row, entry))
                    {
                        Some(_) if !running => "incomplete (container stopped)",
                        Some(row) if !row.enabled => "disabled in Matara",
                        Some(_) => "enabled",
                        None => "incomplete (registration missing or changed)",
                    },
                    Err(_) => "configured (registration unavailable)",
                }
            }
        };
        statuses.push((entry.name, status));
    }
    Ok(statuses)
}
