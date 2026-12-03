//! `matara docker`: a complete Matara on this machine's Docker, started by one command.

mod bootstrap;
mod docker;
mod extensions;
mod login;
mod settings;

use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, IsTerminal, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use clap::{Args, Subcommand};

use crate::config::{self, write_file};
use docker::Compose;
use settings::Settings;

const COMPOSE: &str = include_str!("templates/compose.yaml");
const COMPOSE_PROXY: &str = include_str!("templates/compose-proxy.yaml");
const CLIPROXY_YAML: &str = include_str!("templates/cliproxy.yaml");
const MATARA_ENV_FILE: &str = "matara.env";
const EXTERNAL_PROXY_URL: &str = "EXTERNAL_MODEL_PROXY_URL";
const EXTERNAL_PROXY_KEY_FILE: &str = "external-proxy-key";

#[derive(Debug, Subcommand)]
pub enum DockerCommand {
    /// Start a complete Matara on this machine's Docker, and save it as the `docker` target for the other commands
    Up(UpArgs),
    /// Stop it; the data is kept
    Down(DownArgs),
    /// Show what runs, and where
    Status(Where),
    /// Manage catalog Extensions in this local stack
    #[command(subcommand)]
    Extension(extensions::Command),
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

#[derive(Debug, Args)]
struct Images {
    /// The Matara image
    #[arg(
        long,
        value_name = "IMAGE",
        env = "MATARA_STACK_MATARA_IMAGE",
        default_value = concat!("ghcr.io/arig-si/matara:", env!("CARGO_PKG_VERSION"))
    )]
    matara_image: String,
    /// Runner image when the Floor Revision chooses none
    #[arg(
        long,
        value_name = "IMAGE",
        env = "MATARA_STACK_RUNNER_IMAGE",
        default_value = concat!("ghcr.io/arig-si/matarunner:", env!("CARGO_PKG_VERSION"))
    )]
    runner_image: String,
    /// The matara-docker runtime image
    #[arg(
        long,
        value_name = "IMAGE",
        env = "MATARA_STACK_DOCKER_IMAGE",
        default_value = concat!("ghcr.io/arig-si/matara-docker:", env!("CARGO_PKG_VERSION"))
    )]
    docker_image: String,
}

#[derive(Debug, Args)]
pub struct UpArgs {
    #[command(flatten)]
    at: Where,
    #[command(flatten)]
    images: Images,
    /// The published Matara port (default: the saved port, or 18080)
    #[arg(long, value_name = "PORT", env = "MATARA_STACK_PORT")]
    port: Option<u16>,
    /// The port of the model proxy's management API, used by `matara docker login` (127.0.0.1 only)
    #[arg(
        long,
        value_name = "PORT",
        env = "MATARA_STACK_PROXY_PORT",
        default_value_t = 18317
    )]
    proxy_port: u16,
    /// Use an existing model proxy reachable from runners, with a key read from a file (default: built-in proxy)
    #[arg(long, num_args = 2, value_names = ["URL", "KEY_FILE"], action = clap::ArgAction::Set)]
    model_proxy: Option<Vec<String>>,
    /// Enable a catalog Extension (repeat for multiple Extensions)
    #[arg(long, value_name = "NAME")]
    extension: Vec<String>,
    /// Use a different image for a catalog Extension on this invocation (repeat for multiple Extensions)
    #[arg(long, value_name = "NAME=IMAGE")]
    extension_image: Vec<String>,
}

#[derive(Debug, Args)]
pub struct DownArgs {
    #[command(flatten)]
    at: Where,
    /// Also delete the database, Matara data, runner and Extension volumes, and model proxy sign-ins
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
        DockerCommand::Extension(a) => extensions::run(a),
        DockerCommand::Login(a) => login::run(&a.at.path()?, a),
    }
}

fn say(line: impl AsRef<str>) {
    eprintln!("{}", line.as_ref());
}

fn up(a: &UpArgs) -> Result<(), String> {
    let requested = a
        .extension
        .iter()
        .map(|name| extensions::lookup(name))
        .collect::<Result<Vec<_>, _>>()?;
    let images = extensions::image_overrides(&a.extension_image)?;
    let dir = a.at.path()?;
    docker::preflight()?;
    check_dir(&dir)?;
    let _lock = lock_stack(&dir)?;
    check_dir(&dir)?;
    let compose = a.at.compose()?;
    let mut settings = Settings::load(&dir)?;
    let port = a
        .port
        .or_else(|| {
            settings
                .get("MATARA_PORT")
                .and_then(|port| port.parse().ok())
        })
        .unwrap_or(18080);
    let url = format!("http://localhost:{port}");
    let external = a.model_proxy.as_deref().map(external_proxy).transpose()?;
    let use_external = external.is_some();
    check_ports(&dir, &settings, &compose, port, a.proxy_port, use_external)?;
    if let Some((address, key)) = external {
        if settings.get(EXTERNAL_PROXY_URL).is_none() && dir.join("compose.yaml").is_file() {
            compose.run(&["rm", "--stop", "--force", "model-proxy"])?;
        }
        config::create_private_dir(&dir)?;
        config::create_private_dir(&dir.join("secrets"))?;
        write_file(
            &dir.join("secrets").join(EXTERNAL_PROXY_KEY_FILE),
            &key,
            0o600,
        )?;
        settings.set(EXTERNAL_PROXY_URL, address);
    } else {
        settings.remove(EXTERNAL_PROXY_URL);
    }
    write_files(&dir, a, port, &mut settings)?;

    let mut services = vec!["up", "--detach", "--quiet-pull", "postgres", "matara"];
    if use_external {
        say("Starting Postgres and Matara with an external model proxy ...");
    } else {
        say("Starting Postgres, Matara and the model proxy ...");
        services.push("model-proxy");
    }
    compose.run(&services)?;
    wait_until_ready(&url, &compose)?;
    bootstrap::owner(&compose, &dir, &url)?;

    settings.set(
        "RUNTIME_TOKEN_DIGEST",
        bootstrap::runtime(&compose, &dir, &url)?,
    );
    settings.save(&dir)?;
    say("Starting matara-docker ...");
    let mut runtime = vec!["up", "--detach", "--quiet-pull", "--no-deps"];
    if use_external {
        // The runtime reads the key at startup, even if only the file contents changed.
        runtime.push("--force-recreate");
    }
    runtime.push("matara-docker");
    compose.run(&runtime)?;
    extensions::reconcile(&dir, &compose, &url, &requested, &images)?;
    println!("Matara runs at {url}");
    say("Next: `matara floor load` to load a Floor, then `matara wo create`.");
    Ok(())
}

fn external_proxy(args: &[String]) -> Result<(String, String), String> {
    let invalid = || {
        "--model-proxy URL must be an HTTP or HTTPS base URL with no credentials, query or fragment"
            .to_owned()
    };
    let address = reqwest::Url::parse(&args[0]).map_err(|_| invalid())?;
    if !matches!(address.scheme(), "http" | "https")
        || address.host().is_none()
        || !address.username().is_empty()
        || address.password().is_some()
        || address.query().is_some()
        || address.fragment().is_some()
        || address.as_str().contains('$')
    {
        return Err(invalid());
    }
    let path = Path::new(&args[1]);
    let key = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let key = key.trim();
    if key.is_empty() || key.chars().any(char::is_whitespace) || key.chars().any(char::is_control) {
        return Err(format!(
            "{}: expected a single model proxy key",
            path.display()
        ));
    }
    Ok((address.to_string(), key.to_owned()))
}

const LOCK_FILE: &str = ".lifecycle.lock";

/// Serialize changes to the stack and Extension registrations from local CLI invocations.
fn lock_stack(dir: &Path) -> Result<File, String> {
    config::create_private_dir(dir)?;
    let path = dir.join(LOCK_FILE);
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(fail)?;
    lock.lock().map_err(fail)?;
    Ok(lock)
}

/// A new stack folder may already contain the user-owned Matara settings file.
fn check_dir(dir: &Path) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{}: {e}", dir.display());
    if dir.exists() && !dir.join(settings::FILE).exists() {
        for entry in dir.read_dir().map_err(fail)? {
            let entry = entry.map_err(fail)?;
            if !entry.path().is_file()
                || (entry.file_name() != MATARA_ENV_FILE && entry.file_name() != LOCK_FILE)
            {
                return Err(format!(
                    "{} is not empty and was not made by `matara docker up`: give a new folder or one containing only {MATARA_ENV_FILE} with --dir",
                    dir.display()
                ));
            }
        }
    }
    Ok(())
}

/// Published ports must be free, unless this install's own containers hold them.
fn check_ports(
    dir: &Path,
    before: &Settings,
    compose: &Compose,
    matara_port: u16,
    proxy_port: u16,
    use_external: bool,
) -> Result<(), String> {
    let running = if dir.join("compose.yaml").exists() {
        compose.services()?
    } else {
        Vec::new()
    };
    for (port, key, service, flag) in [
        (matara_port, "MATARA_PORT", "matara", "--port"),
        (proxy_port, "PROXY_PORT", "model-proxy", "--proxy-port"),
    ] {
        if use_external && service == "model-proxy" {
            continue;
        }
        let ours = before.get(key) == Some(&port.to_string())
            && running
                .iter()
                .any(|(s, state, _)| s == service && state == "running");
        if !ours && !docker::port_free("127.0.0.1", port) {
            return Err(format!(
                "port {port} is already in use on this machine: choose another with {flag}"
            ));
        }
    }
    Ok(())
}

fn write_files(dir: &Path, a: &UpArgs, port: u16, s: &mut Settings) -> Result<(), String> {
    config::create_private_dir(dir)?;
    config::create_private_dir(&dir.join("config"))?;
    config::create_private_dir(&dir.join("secrets"))?;
    s.set("PHX_HOST", "localhost");
    s.set("MATARA_PORT", port.to_string());
    s.set("PROXY_PORT", a.proxy_port.to_string());
    s.set("PROJECT", a.at.project()?);
    for (key, image) in [
        ("IMAGE_MATARA", &a.images.matara_image),
        ("IMAGE_RUNNER", &a.images.runner_image),
        ("IMAGE_DOCKER", &a.images.docker_image),
    ] {
        s.set(key, image.as_str());
    }
    s.secret("POSTGRES_PASSWORD");
    s.secret("SECRET_KEY_BASE");
    s.secret("MATARA_SECRETS_KEY");
    // Names this install to matara-docker, so two installs never touch each other's containers.
    if s.get("INSTANCE").is_none() {
        let id = s.secret("INSTANCE_SEED");
        s.set("INSTANCE", format!("stack-{}", &id[..12]));
    }
    let (proxy_service, proxy_volume, proxy_key_file, proxy_url) =
        if let Some(address) = s.get(EXTERNAL_PROXY_URL) {
            ("", "", EXTERNAL_PROXY_KEY_FILE, address)
        } else {
            // One key for every runner of this install, and one for the proxy's management API.
            let proxy_key = format!("cpk-{}", s.secret("PROXY_KEY"));
            let management_key = s.secret("PROXY_MANAGEMENT_KEY");
            let cliproxy = CLIPROXY_YAML
                .replace("{{PROXY_KEY}}", &proxy_key)
                .replace("{{MANAGEMENT_KEY}}", &management_key);
            write_file(&dir.join("config/cliproxy.yaml"), &cliproxy, 0o644)?;
            write_file(&dir.join("secrets/proxy-key"), &proxy_key, 0o600)?;
            (
                COMPOSE_PROXY,
                "  proxy-data:\n",
                "proxy-key",
                "http://model-proxy:8317",
            )
        };
    s.save(dir)?;
    let extra_hosts = if cfg!(target_os = "linux") {
        "    extra_hosts:\n      - \"host.docker.internal:host-gateway\""
    } else {
        ""
    };
    let compose = COMPOSE
        .replace("{{MATARA_EXTRA_HOSTS}}", extra_hosts)
        .replace("{{PROXY_SERVICE}}", proxy_service)
        .replace("{{PROXY_VOLUME}}", proxy_volume)
        .replace("{{PROXY_KEY_FILE}}", proxy_key_file)
        .replace("{{PROXY_URL}}", &proxy_url.replace('\'', "''"));
    write_file(&dir.join("compose.yaml"), &compose, 0o644)
}

fn wait_until_ready(url: &str, compose: &Compose) -> Result<(), String> {
    let http = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| e.to_string())?;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(180) {
        if http
            .get(format!("{url}/favicon.ico"))
            .send()
            .is_ok_and(|r| r.status().is_success())
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err(format!(
        "Matara did not answer at {url} within 3 minutes. Check the Matara logs for Compose project {}.",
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
    let _lock = lock_stack(&dir)?;
    if a.remove_data && !a.yes && !confirm()? {
        return Err("nothing was stopped or deleted".to_owned());
    }
    let compose = a.at.compose()?;
    // Stop reconciliation before Compose removes the dynamically created runners.
    compose.run(&["--profile", "runtime", "stop", "matara-docker"])?;
    let instance = Settings::load(&dir)?.get("INSTANCE").map(str::to_owned);
    let mut args = vec!["--profile", "*", "down", "--remove-orphans"];
    if a.remove_data {
        args.push("--volumes");
    }
    compose.run(&args)?;
    if a.remove_data {
        extensions::remove_state(&dir)?;
        if let Some(instance) = &instance {
            docker::remove_runner_volumes(instance)?;
        }
        for file in [
            bootstrap::OWNER_PASSWORD,
            bootstrap::OWNER_TOKEN,
            bootstrap::RUNTIME_TOKEN,
        ] {
            let path = dir.join(file);
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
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
        "This deletes the database, Matara data, runner and Extension volumes, and model proxy sign-ins. Type yes to go on: "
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
    let (Some(_), Some(port)) = (s.get("PHX_HOST"), s.get("MATARA_PORT")) else {
        return Err(format!(
            "no Matara was set up by `matara docker up` in {}: run `matara docker up`",
            dir.display()
        ));
    };
    let services = compose.services()?;
    let url = format!("http://localhost:{port}");
    if services.is_empty() {
        println!("Stopped. `matara docker up` starts it again.");
        return extensions::status(dir, &url, &services);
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
    extensions::status(dir, &url, &services)?;
    println!("Address: {url}");
    if let Some(address) = s.get(EXTERNAL_PROXY_URL) {
        println!("External model proxy: {address}");
    } else {
        login::print_signins(dir, &s);
    }
    Ok(())
}
