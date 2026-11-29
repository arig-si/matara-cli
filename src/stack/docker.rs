//! Docker and `docker compose`, run as the user would run them.

use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::Value;

pub const DEFAULT_PROJECT: &str = "matara-stack";

fn docker(args: &[&str]) -> Result<Output, String> {
    Command::new("docker").args(args).output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "Docker is not installed: install Docker (for example Docker Desktop) and try again"
                .to_owned()
        } else {
            format!("cannot run docker: {e}")
        }
    })
}

/// Docker, its compose plugin and its daemon are all there, or says which is not.
pub fn preflight() -> Result<(), String> {
    if !docker(&["--version"])?.status.success() {
        return Err("Docker does not run: reinstall it and try again".to_owned());
    }
    if !docker(&["compose", "version"])?.status.success() {
        return Err("the Docker Compose plugin is missing: install it (Docker Desktop has it) and try again".to_owned());
    }
    if !docker(&["info"])?.status.success() {
        return Err("the Docker daemon is not running: start Docker and try again".to_owned());
    }
    Ok(())
}

pub fn image_present(image: &str) -> Result<bool, String> {
    Ok(docker(&["image", "inspect", "--format", "{{.Id}}", image])?
        .status
        .success())
}

/// The stack's compose project: the files in `dir`, and the project's name.
pub struct Compose {
    dir: PathBuf,
    pub project: String,
}

impl Compose {
    pub fn new(dir: &Path, project: &str) -> Compose {
        Compose {
            dir: dir.to_owned(),
            project: project.to_owned(),
        }
    }

    /// Runs `docker compose <args>`; its output is returned, and shown only inside the error when it fails.
    pub fn run(&self, args: &[&str]) -> Result<String, String> {
        let out = self.output(args)?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(format!(
                "docker compose {} failed:\n{}",
                args.first().unwrap_or(&""),
                String::from_utf8_lossy(&out.stderr).trim_end()
            ))
        }
    }

    pub fn output(&self, args: &[&str]) -> Result<Output, String> {
        let all = self.command_line(args);
        docker(&all.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// Starts `docker compose <args>` with the person's terminal as its input and its output piped to the caller.
    pub fn spawn(&self, args: &[&str]) -> Result<std::process::Child, String> {
        Command::new("docker")
            .args(self.command_line(args))
            .stdin(std::process::Stdio::inherit())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run docker: {e}"))
    }

    fn command_line(&self, args: &[&str]) -> Vec<String> {
        let path = |name: &str| self.dir.join(name).to_string_lossy().into_owned();
        let mut all: Vec<String> = [
            "compose",
            "--project-name",
            &self.project,
            "--project-directory",
        ]
        .map(str::to_owned)
        .into();
        all.extend([
            path(""),
            "-f".into(),
            path("compose.yaml"),
            "--env-file".into(),
            path(super::settings::FILE),
        ]);
        all.extend(args.iter().map(|a| (*a).to_owned()));
        all
    }

    /// `(service, state, health)` of every container of the project, one-shot ones included.
    pub fn services(&self) -> Result<Vec<(String, String, String)>, String> {
        let text = self.run(&["--profile", "*", "ps", "--all", "--format", "json"])?;
        // Older compose prints one array, newer one object per line.
        let items: Vec<Value> = match serde_json::from_str::<Value>(&text) {
            Ok(Value::Array(a)) => a,
            _ => text
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect(),
        };
        let field = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let mut rows: Vec<_> = items
            .iter()
            .map(|v| {
                let mut state = field(v, "State");
                if state == "exited" {
                    state = format!(
                        "exited ({})",
                        v.get("ExitCode").and_then(Value::as_i64).unwrap_or(0)
                    );
                }
                (field(v, "Service"), state, field(v, "Health"))
            })
            .collect();
        rows.sort();
        Ok(rows)
    }
}

/// True when nothing on this machine listens on `port` of 127.0.0.1.
pub fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

fn list(args: &[&str], instance: &str) -> Result<Vec<String>, String> {
    let filter = format!("label=matara.instance={instance}");
    let mut all = args.to_vec();
    all.extend(["--filter", &filter]);
    let out = docker(&all)?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .map(str::to_owned)
        .collect())
}

/// The disks matara-docker of this install made for runners.
pub fn remove_runner_volumes(instance: &str) -> Result<(), String> {
    let names = list(&["volume", "ls", "--quiet"], instance)?;
    if names.is_empty() {
        return Ok(());
    }
    let mut args = vec!["volume", "rm", "--force"];
    args.extend(names.iter().map(String::as_str));
    checked(&args)
}

fn checked(args: &[&str]) -> Result<(), String> {
    let out = docker(args)?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "docker {} failed: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// Removes the container `name` if it is there; what is not there is not an error.
pub fn remove_container(name: &str) {
    let _ = docker(&["rm", "--force", name]);
}
