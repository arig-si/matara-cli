//! `matara`: work with a Matara from the terminal, through its public REST API only.

mod api;
mod archive;
mod cli;
mod config;
mod config_migration;
mod create;
mod extension;
mod floor;
mod floor_def;
mod floor_secret;
mod inputs;
mod money;
mod review;
mod show;
mod stack;
mod term;
mod watch;
mod work_order;

use std::process::ExitCode;

use clap::{CommandFactory, FromArgMatches, error::ErrorKind, parser::ValueSource};
use serde_json::{Value, json};

use cli::{Cli, Command, Connection, FloorCommand, WorkOrderCommand};
use stack::DockerCommand;

fn main() -> ExitCode {
    let matches = match Cli::command().try_get_matches() {
        Ok(matches) => matches,
        Err(error) => {
            if !matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) && is_secret_set()
            {
                eprintln!(
                    "error: use matara floor secret set FLOOR NAME with exactly one of --file PATH or --stdin"
                );
                return ExitCode::from(2);
            }
            error.exit();
        }
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(c) => c,
        Err(e) => e.exit(),
    };
    let leaf = std::iter::successors(Some(&matches), |m| m.subcommand().map(|(_, m)| m))
        .last()
        .expect("the root command has matches");
    // `show`, `list` and `docker status` are for reading: text unless -o says otherwise.
    let output = match &cli.command {
        Command::WorkOrder {
            command: WorkOrderCommand::Show(_) | WorkOrderCommand::List(_),
        }
        | Command::Docker {
            command: DockerCommand::Status(_),
        } if leaf.value_source("output") == Some(ValueSource::DefaultValue) => cli::Output::Text,
        _ => cli.output,
    };
    match &cli.command {
        Command::Docker { command } => return report(stack::run(command, output)),
        Command::Use { name } => return report(use_target(name)),
        _ => {}
    }
    let from_env = |id: &str| leaf.value_source(id) == Some(ValueSource::EnvVariable);

    // A Floor folder is checked before an address or a token is needed.
    let folder = match &cli.command {
        Command::Floor {
            command: FloorCommand::Load(args),
        } => match floor::read(&args.dir) {
            Ok(def) => Some(def),
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        },
        _ => None,
    };

    let result = connect(&cli.connection, from_env).and_then(|client| {
        let command = match &cli.command {
            Command::Floor { command } => {
                return match (command, &folder) {
                    (FloorCommand::Load(args), Some(def)) => {
                        floor::load(&client, args, def, cli.output)
                    }
                    (FloorCommand::Export(args), _) => floor::export(&client, args, cli.output),
                    (FloorCommand::Extension { command }, _) => {
                        extension::status(&client, command, output)
                    }
                    (FloorCommand::Secret { command }, _) => {
                        floor_secret::run(&client, command, cli.output)
                    }
                    (FloorCommand::Load(_), None) => unreachable!("read above"),
                };
            }
            Command::Extension { command } => return extension::run(&client, command, output),
            Command::WorkOrder { command } => command,
            Command::Docker { .. } | Command::Use { .. } => unreachable!("run above"),
        };
        match command {
            WorkOrderCommand::Create(args) => {
                let src = work_order::load(&args.work_order)?;
                let plan = create::resolve(args, from_env("floor"), &src)?;
                create::run(args, &plan, &client, cli.output)
            }
            WorkOrderCommand::Show(a) => show::show(&client, a, output),
            WorkOrderCommand::List(a) => show::list(&client, a, output),
            WorkOrderCommand::Resume(args) => watch::run(&client, &args.work_order_id, true),
            WorkOrderCommand::Answer(a) => {
                let answer = text_or_file(&a.text, a.file.as_deref(), "--file")?
                    .expect("clap requires --text or --file");
                work_order::answer_ask(&client, &a.ask_id, &answer).map_err(|e| e.to_string())?;
                print_action_result(
                    output,
                    json!({"ask_id": a.ask_id, "answered": true}),
                    format!("Answered Ask {}.", term::printable(&a.ask_id)),
                );
                Ok(())
            }
            WorkOrderCommand::AnswerApproval(a) => {
                let approval = work_order::answer_approval(&client, &a.id, &a.action)
                    .map_err(|e| e.to_string())?;
                print_action_result(
                    output,
                    approval,
                    format!(
                        "Answered ApprovalRequest {} with {}.",
                        term::printable(&a.id),
                        term::printable(&a.action)
                    ),
                );
                Ok(())
            }
            WorkOrderCommand::Retry(a) => {
                let body = match &a.reason {
                    Some(reason) => json!({"reason": reason}),
                    None => json!({}),
                };
                let item = work_order::item_action(&client, &a.item_id, "retry", &body)
                    .map_err(|e| e.to_string())?;
                print_action_result(
                    output,
                    item,
                    format!("Retried Work Item {}.", term::printable(&a.item_id)),
                );
                Ok(())
            }
            WorkOrderCommand::Budget(a) => {
                let delta = money::dollars_to_nano(&a.add)?;
                let item_id = work_order::order_or_item_id(&client, &a.id)?;
                let item = work_order::item_action(
                    &client,
                    &item_id,
                    "change_budget",
                    &json!({"delta_nano": delta}),
                )
                .map_err(|e| e.to_string())?;
                print_action_result(
                    output,
                    item,
                    format!(
                        "Updated budget for Work Item {}.",
                        term::printable(&item_id)
                    ),
                );
                Ok(())
            }
            WorkOrderCommand::Download(a) => review::download(
                &client,
                &a.work_order_id,
                a.out.as_deref(),
                a.round,
                a.force,
                cli.output,
            ),
            WorkOrderCommand::Accept(a) => review::act(
                &client,
                &a.work_order_id,
                "accept",
                serde_json::json!({}),
                a.yes,
                cli.output,
            ),
            WorkOrderCommand::Reject(a) => {
                let reason = text_or_file(&a.reason, a.reason_file.as_deref(), "--reason-file")?;
                review::act(
                    &client,
                    &a.work_order_id,
                    "reject",
                    serde_json::json!({"reason": reason}),
                    a.yes,
                    cli.output,
                )
            }
            WorkOrderCommand::Amend(a) => {
                let reply = text_or_file(&a.reply, a.reply_file.as_deref(), "--reply-file")?;
                let request = text_or_file(&None, a.request_file.as_deref(), "--request-file")?;
                let mut body = serde_json::json!({"reply": reply});
                if let Some(title) = &a.title {
                    body["title"] = serde_json::json!(title);
                }
                if let Some(request) = request {
                    body["request"] = serde_json::json!(request);
                }
                review::act(&client, &a.work_order_id, "amend", body, a.yes, cli.output)
            }
            WorkOrderCommand::Cancel(a) => {
                let reason = text_or_file(&a.reason, a.reason_file.as_deref(), "--reason-file")?;
                let body = reason.map_or_else(
                    || serde_json::json!({}),
                    |r| serde_json::json!({"reason": r}),
                );
                review::act(&client, &a.work_order_id, "cancel", body, a.yes, cli.output)
            }
        }
    });
    report(result)
}

// Clap can quote argument values in errors, sometimes without a command-specific usage line.
fn is_secret_set() -> bool {
    let mut args = std::env::args_os().skip(1);
    ["floor", "secret", "set"].into_iter().all(|word| {
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--url" | "--target" | "--token" | "--token-file" | "--output" | "-o") => {
                    args.next();
                }
                Some("--") => return false,
                Some(flag) if flag.starts_with('-') => {}
                _ => return arg == word,
            }
        }
        false
    })
}

fn print_action_result(output: cli::Output, data: Value, message: String) {
    match output {
        cli::Output::Json => println!("{data}"),
        cli::Output::Text => println!("{message}"),
    }
}

fn text_or_file(
    value: &Option<String>,
    file: Option<&std::path::Path>,
    flag: &str,
) -> Result<Option<String>, String> {
    match file {
        Some(file) => std::fs::read_to_string(file)
            .map(Some)
            .map_err(|e| format!("{flag} {}: {e}", file.display())),
        None => Ok(value.clone()),
    }
}

/// `matara use <target>`: the target the other commands talk to when no address is given.
fn use_target(name: &str) -> Result<(), String> {
    let mut saved = config::load()?;
    let url = saved.switch_to(name)?.url.clone();
    config::save(&saved)?;
    eprintln!("Now using {name} ({url})");
    Ok(())
}

fn report(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The address and token, from flags, then the environment. Then the targets in the config file.
fn connect(c: &Connection, from_env: impl Fn(&str) -> bool) -> Result<api::Client, String> {
    let saved = config::load()?;
    let (url, target_name) = match (&c.url, &c.target) {
        (Some(_), Some(_)) if from_env("url") == from_env("target") => {
            return Err("give the Matara once: --url or --target, not both".to_owned());
        }
        (Some(url), Some(_)) if !from_env("url") => (Some(url), None),
        (_, Some(target_name)) => (None, Some(target_name)),
        (url, None) => (url.as_ref(), None),
    };
    let target = match (url, target_name) {
        (_, Some(target_name)) => Some(saved.target(target_name)?),
        (Some(url), None) => saved.target_for(url),
        (None, None) => saved.current_target()?,
    };
    let url = url
        .map(String::as_str)
        .or(target.map(|(_, t)| t.url.as_str()))
        .ok_or(
            "no Matara address: pass --url, e.g. --url https://matara.example.com, or set MATARA_URL",
        )?;
    let key = config::target_key(url);
    let docker = saved.targets.get(config::DOCKER_TARGET);
    let base = if docker.is_some_and(|t| config::target_key(&t.url) == key)
        && key.starts_with("http://")
    {
        // Older stacks may still have their former HTTP address saved here.
        format!("{key}/rest/v1")
    } else {
        api::rest_base(url).map_err(|e| format!("--url or MATARA_URL: {e}"))?
    };
    let token = match (&c.token, &c.token_file) {
        (Some(_), Some(_)) if !from_env("token") => {
            return Err("give the token once: --token or --token-file, not both".to_owned());
        }
        (_, Some(path)) => {
            let t = std::fs::read_to_string(path)
                .map_err(|e| format!("--token-file {}: {e}", path.display()))?;
            let t = t.trim().to_owned();
            if t.is_empty() {
                return Err(format!(
                    "--token-file {}: the file is empty",
                    path.display()
                ));
            }
            t
        }
        (Some(t), None) => t.trim().to_owned(),
        // A target's token goes only to that target's address.
        (None, None) => match target {
            Some((name, t)) => t.token(name)?,
            None => {
                return Err(format!(
                    "no access token for {url}: set MATARA_TOKEN, or pass --token-file with a file holding it"
                ));
            }
        },
    };
    check_token(&token)?;
    api::Client::new(base, token)
}

/// A token is one word of printable characters; anything else is a wrong file or a pasted line.
fn check_token(token: &str) -> Result<(), String> {
    if token.is_empty() || token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("the access token holds spaces, line breaks or control characters; check --token, MATARA_TOKEN or the file given to --token-file, which should hold only the token".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_token_that_is_not_one_word() {
        assert!(check_token("mtr_abc123").is_ok());
        for bad in ["", "mtr_a b", "mtr_a\nmtr_b", "mtr_\u{7}x", "mtr_a\tb"] {
            let e = check_token(bad).unwrap_err();
            assert!(
                e.contains("--token") && e.contains("MATARA_TOKEN") && e.contains("--token-file"),
                "{bad:?}: {e}"
            );
        }
    }
}
