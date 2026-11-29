//! `matara docker`: a complete Matara on this machine's Docker, started by one command.

mod bootstrap;
mod docker;
mod login;
mod settings;

use std::{
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use clap::{Args, Subcommand};

use crate::config::{self, write_file};
use docker::Compose;
use settings::Settings;

const COMPOSE: &str = include_str!("templates/compose.yaml");
const WALGIT_TOML: &str = include_str!("templates/walgit.toml");
const CLIPROXY_YAML: &str = include_str!("templates/cliproxy.yaml");

#[derive(Debug, Subcommand)]
pub enum DockerCommand {
    /// Start a complete Matara on this machine's Docker, and save its address and a token for the other commands
    Up(UpArgs),
    /// Stop it; the data is kept
    Down(DownArgs),
    /// Show what runs, and where
    Status(Where),
    /// Sign the model proxy in to Claude or Codex, once
    Login(login::LoginArgs),
}

#[derive(Debug, Args)]
pub struct Where {
    /// Where the compose file, its settings and its secrets live
    #[arg(long, value_name = "PATH", env = "MATARA_STACK_DIR")]
    dir: Option<PathBuf>,
    /// The compose project of a new install, which is also its Docker network's name. An install keeps the project
    /// it was made with; asking for another one is refused.
    #[arg(long, hide = true, value_name = "NAME", env = "MATARA_STACK_PROJECT")]
    project: Option<String>,
}

impl Where {
    fn compose(&self) -> Result<Compose, String> {
        Ok(Compose::new(&self.path()?, &self.project()?))
    }

    /// The project stored in the install's settings, else the one asked for, else the default.
    fn project(&self) -> Result<String, String> {
        let dir = self.path()?;
        let stored = Settings::load(&dir)?.get("PROJECT").map(str::to_owned);
        match (stored, &self.project) {
            (Some(s), Some(p)) if &s != p => Err(format!(
                "{} is the install of project {s}, which cannot be used as project {p}: use another --dir for a second install",
                dir.display()
            )),
            (Some(s), _) => Ok(s),
            (None, Some(p)) => Ok(p.clone()),
            (None, None) => Ok(docker::DEFAULT_PROJECT.to_owned()),
        }
    }

    fn path(&self) -> Result<PathBuf, String> {
        match &self.dir {
            Some(d) => Ok(d.clone()),
            None => Ok(config::home()?.join(".matara").join("docker")),
        }
    }
}

/// The images of Matara's own. None is published yet: they are built on this machine with
/// `scripts/build-local-images.sh`, and never pulled.
#[derive(Debug, Args)]
struct Images {
    /// The Matara engine
    #[arg(
        long,
        value_name = "IMAGE",
        env = "MATARA_STACK_ENGINE_IMAGE",
        default_value = "matara/engine:local"
    )]
    engine_image: String,
    /// floor-services, which matara-docker starts for each Floor
    #[arg(
        long,
        value_name = "IMAGE",
        env = "MATARA_STACK_FLOOR_SERVICES_IMAGE",
        default_value = "matara/floor-services:local"
    )]
    floor_services_image: String,
    /// The runner, which matara-docker starts for each Station
    #[arg(
        long,
        value_name = "IMAGE",
        env = "MATARA_STACK_RUNNER_IMAGE",
        default_value = "matara/matarunner:local"
    )]
    runner_image: String,
    /// walgit, the git storage
    #[arg(
        long,
        value_name = "IMAGE",
        env = "MATARA_STACK_WALGIT_IMAGE",
        default_value = "matara/walgit:local"
    )]
    walgit_image: String,
    /// matara-docker, the supervisor
    #[arg(
        long,
        value_name = "IMAGE",
        env = "MATARA_STACK_DOCKER_IMAGE",
        default_value = "matara/matara-docker:local"
    )]
    docker_image: String,
}

#[derive(Debug, Args)]
pub struct UpArgs {
    #[command(flatten)]
    at: Where,
    #[command(flatten)]
    images: Images,
    /// The port of Matara on this machine (published on 127.0.0.1 only)
    #[arg(
        long,
        value_name = "PORT",
        env = "MATARA_STACK_PORT",
        default_value_t = 18080
    )]
    port: u16,
    /// The port of the model proxy's management API, used by `matara docker login` (127.0.0.1 only)
    #[arg(
        long,
        value_name = "PORT",
        env = "MATARA_STACK_PROXY_PORT",
        default_value_t = 18317
    )]
    proxy_port: u16,
    /// The token saved for the other commands is gone: revoke the old one and make a new one
    #[arg(long)]
    replace_token: bool,
}

#[derive(Debug, Args)]
pub struct DownArgs {
    #[command(flatten)]
    at: Where,
    /// Also delete the data: the database, the files, the git storage and the model proxy's sign-ins
    #[arg(long)]
    remove_data: bool,
    /// Do not ask before deleting the data
    #[arg(short, long)]
    yes: bool,
}

pub fn run(command: &DockerCommand) -> Result<(), String> {
    match command {
        DockerCommand::Up(a) => up(a),
        DockerCommand::Down(a) => down(a),
        DockerCommand::Status(a) => status(a),
        DockerCommand::Login(a) => login::run(&a.at.path()?, a),
    }
}

fn say(line: impl AsRef<str>) {
    eprintln!("{}", line.as_ref());
}

fn up(a: &UpArgs) -> Result<(), String> {
    let dir = a.at.path()?;
    docker::preflight()?;
    missing_images(&a.images)?;

    check_dir(&dir)?;
    check_ports(&dir, &a.at.compose()?, a)?;
    let url = write_files(&dir, a)?;
    let compose = a.at.compose()?;
    say("Starting the database, storage, git storage, model proxy and Matara ...");
    compose.run(&["up", "--detach", "--quiet-pull"])?;
    wait_until_ready(&url, &compose)?;
    wait_until_healthy(&compose, "walgit")?;

    let token = bootstrap::first_credential(&compose, &url, a.replace_token)?;
    bootstrap::supervisor_identity(&url, &token, &dir.join("secrets/matara-docker-token"))?;
    say("Starting matara-docker ...");
    compose.run(&["--profile", "supervisor", "up", "--detach", "--quiet-pull"])?;
    println!("Matara runs at {url}");
    say("Next: `matara floor load` to load a Floor, then `matara wo create`.");
    Ok(())
}

/// Every image of Matara's own must exist already; names the ones that do not, and how they are made.
fn missing_images(i: &Images) -> Result<(), String> {
    let wanted = [
        &i.engine_image,
        &i.walgit_image,
        &i.docker_image,
        &i.floor_services_image,
        &i.runner_image,
    ];
    let mut missing = Vec::new();
    for image in wanted {
        if !docker::image_present(image)? {
            missing.push(image.as_str());
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "these images are not on this machine: {}\nMatara's images are not published yet, so they are built from the source of its components with scripts/build-local-images.sh (in the matara-cli repository), or named with --engine-image, --floor-services-image, --runner-image, --walgit-image and --docker-image",
        missing.join(", ")
    ))
}

/// A folder that exists must be empty or ours, as its settings file shows: nothing else is written into it.
fn check_dir(dir: &Path) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{}: {e}", dir.display());
    if dir.exists()
        && !dir.join(settings::FILE).exists()
        && dir.read_dir().map_err(fail)?.next().is_some()
    {
        return Err(format!(
            "{} is not empty and was not made by `matara docker up`: give an empty or new folder with --dir",
            dir.display()
        ));
    }
    Ok(())
}

/// The engine's port and the proxy's must be free, unless this install's own containers hold them.
fn check_ports(dir: &Path, compose: &Compose, a: &UpArgs) -> Result<(), String> {
    let before = Settings::load(dir)?;
    let running = if dir.join(settings::FILE).exists() {
        compose.services()?
    } else {
        Vec::new()
    };
    for (port, key, service, flag) in [
        (a.port, "MATARA_PORT", "matara", "--port"),
        (a.proxy_port, "PROXY_PORT", "model-proxy", "--proxy-port"),
    ] {
        let ours = before.get(key) == Some(&port.to_string())
            && running
                .iter()
                .any(|(s, state, _)| s == service && state == "running");
        if !ours && !docker::port_free(port) {
            return Err(format!(
                "port {port} is already in use on this machine: choose another with {flag}"
            ));
        }
    }
    Ok(())
}

/// Writes the compose file, its config files and the secrets matara-docker reads; returns Matara's address.
fn write_files(dir: &Path, a: &UpArgs) -> Result<String, String> {
    config::create_private_dir(dir)?;
    config::create_private_dir(&dir.join("config"))?;
    config::create_private_dir(&dir.join("secrets"))?;
    let mut s = Settings::load(dir)?;
    s.set("MATARA_PORT", a.port.to_string());
    s.set("PROXY_PORT", a.proxy_port.to_string());
    s.set("PROJECT", a.at.project()?);
    for (key, image) in [
        ("IMAGE_ENGINE", &a.images.engine_image),
        ("IMAGE_FLOOR_SERVICES", &a.images.floor_services_image),
        ("IMAGE_RUNNER", &a.images.runner_image),
        ("IMAGE_WALGIT", &a.images.walgit_image),
        ("IMAGE_DOCKER", &a.images.docker_image),
    ] {
        s.set(key, image.as_str());
    }
    for key in [
        "POSTGRES_PASSWORD",
        "MATARA_SECRET_KEY",
        "BOOTSTRAP_PASSWORD",
        "STORAGE_SECRET",
        "WALGIT_TOKEN",
    ] {
        s.secret(key);
    }
    // Names this install to matara-docker, so two installs never touch each other's containers.
    if s.get("INSTANCE").is_none() {
        let id = s.secret("INSTANCE_SEED");
        s.set("INSTANCE", format!("stack-{}", &id[..12]));
    }
    // One key for every runner of this install, and one for the proxy's management API.
    let proxy_key = format!("cpk-{}", s.secret("PROXY_KEY"));
    let management_key = s.secret("PROXY_MANAGEMENT_KEY");
    s.save(dir)?;

    // The containers read these two as another user than yours, from a folder only you can enter.
    write_file(&dir.join("compose.yaml"), COMPOSE, 0o644)?;
    write_file(&dir.join("config/walgit.toml"), WALGIT_TOML, 0o644)?;
    let cliproxy = CLIPROXY_YAML
        .replace("{{PROXY_KEY}}", &proxy_key)
        .replace("{{MANAGEMENT_KEY}}", &management_key);
    write_file(&dir.join("config/cliproxy.yaml"), &cliproxy, 0o644)?;
    // For matara-docker, which passes them on to the containers it starts.
    write_file(
        &dir.join("secrets/walgit-token"),
        &s.secret("WALGIT_TOKEN"),
        0o600,
    )?;
    write_file(&dir.join("secrets/proxy-key"), &proxy_key, 0o600)?;
    Ok(format!("http://localhost:{}", a.port))
}

fn wait_until_ready(url: &str, compose: &Compose) -> Result<(), String> {
    let http = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| e.to_string())?;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(180) {
        if http
            .get(format!("{url}/readyz"))
            .send()
            .is_ok_and(|r| r.status().is_success())
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(format!(
        "Matara did not answer at {url} within 3 minutes; see why with: docker compose --project-name {} logs matara",
        compose.project
    ))
}

/// Waits until `service` reports healthy (or runs, when it has no health check).
fn wait_until_healthy(compose: &Compose, service: &str) -> Result<(), String> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(120) {
        let rows = compose.services()?;
        match rows.iter().find(|(s, _, _)| s == service) {
            Some((_, state, health))
                if state == "running" && (health.is_empty() || health == "healthy") =>
            {
                return Ok(());
            }
            Some((_, state, _)) if state.starts_with("exited") => {
                return Err(format!(
                    "{service} stopped; see why with: docker compose --project-name {} logs {service}",
                    compose.project
                ));
            }
            _ => std::thread::sleep(Duration::from_secs(1)),
        }
    }
    Err(format!(
        "{service} is not healthy after 2 minutes; see: docker compose --project-name {} logs {service}",
        compose.project
    ))
}

fn down(a: &DownArgs) -> Result<(), String> {
    let dir = a.at.path()?;
    docker::preflight()?;
    if !dir.join("compose.yaml").exists() {
        return Err(format!(
            "nothing to stop: nothing was set up by `matara docker up` in {}",
            dir.display()
        ));
    }
    if a.remove_data && !a.yes && !confirm()? {
        return Err("nothing was stopped or deleted".to_owned());
    }
    let compose = a.at.compose()?;
    // matara-docker would start again what is removed: stop it first. Its floor-services and runner containers
    // are listed under the project, so `--remove-orphans` removes them and lets the network go; volumes stay.
    compose.run(&["--profile", "supervisor", "stop", "matara-docker"])?;
    let instance = Settings::load(&dir)?.get("INSTANCE").map(str::to_owned);
    let mut args = vec!["--profile", "*", "down", "--remove-orphans"];
    if a.remove_data {
        args.push("--volumes");
    }
    compose.run(&args)?;
    if let (true, Some(i)) = (a.remove_data, &instance) {
        docker::remove_runner_volumes(i)?;
    }
    say(if a.remove_data {
        "Stopped, and the data is deleted."
    } else {
        "Stopped. The data is kept; `matara docker up` starts it again."
    });
    Ok(())
}

fn confirm() -> Result<bool, String> {
    if !std::io::stdin().is_terminal() {
        return Err("--remove-data deletes everything Matara keeps on this machine: add --yes to confirm it without a terminal".to_owned());
    }
    eprint!(
        "This deletes the database, the files, the git storage and the model proxy's sign-ins. Type yes to go on: "
    );
    std::io::stderr().flush().ok();
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line.trim().eq_ignore_ascii_case("yes"))
}

fn status(at: &Where) -> Result<(), String> {
    docker::preflight()?;
    let dir = &at.path()?;
    let compose = at.compose()?;
    let s = Settings::load(dir)?;
    let Some(port) = s.get("MATARA_PORT") else {
        return Err(format!(
            "no Matara was set up by `matara docker up` in {}: run `matara docker up`",
            dir.display()
        ));
    };
    let services = compose.services()?;
    if services.is_empty() {
        println!("Stopped. `matara docker up` starts it again.");
        return Ok(());
    }
    let width = services.iter().map(|(s, _, _)| s.len()).max().unwrap_or(0);
    for (service, state, health) in &services {
        let health = if health.is_empty() {
            String::new()
        } else {
            format!(" ({health})")
        };
        println!("{service:<width$}  {state}{health}");
    }
    println!("Address: http://localhost:{port}");
    login::print_signins(dir);
    Ok(())
}
