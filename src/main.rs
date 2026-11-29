//! `matara`: work with a Matara from the terminal, through its public REST API only.

mod api;
mod archive;
mod cli;
mod config;
mod create;
mod floor;
mod floor_def;
mod inputs;
mod money;
mod review;
mod show;
mod stack;
mod term;
mod watch;
mod work_order;

use std::{process::ExitCode, sync::Arc};

use clap::{CommandFactory, FromArgMatches, parser::ValueSource};

use cli::{Cli, Command, Connection, FloorCommand, WorkOrderCommand};

fn main() -> ExitCode {
    let matches = Cli::command().get_matches();
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(c) => c,
        Err(e) => e.exit(),
    };
    match &cli.command {
        Command::Docker { command } => return report(stack::run(command)),
        Command::Use { url } => return report(use_address(url)),
        _ => {}
    }
    let leaf = matches
        .subcommand()
        .and_then(|(_, m)| m.subcommand())
        .map_or(&matches, |(_, m)| m);
    // `show` and `list` are for reading: text unless -o says otherwise.
    let output = match &cli.command {
        Command::WorkOrder {
            command: WorkOrderCommand::Show(_) | WorkOrderCommand::List(_),
        } if leaf.value_source("output") == Some(ValueSource::DefaultValue) => cli::Output::Text,
        _ => cli.output,
    };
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

    let result = connect(&cli.connection, from_env("token")).and_then(|client| {
        let command = match &cli.command {
            Command::Floor { command } => {
                return match (command, &folder) {
                    (FloorCommand::Load(args), Some(def)) => {
                        floor::load(&client, args, def, cli.output)
                    }
                    (FloorCommand::Export(args), _) => floor::export(&client, args, cli.output),
                    (FloorCommand::Load(_), None) => unreachable!("read above"),
                };
            }
            Command::WorkOrder { command } => command,
            Command::Docker { .. } | Command::Use { .. } => unreachable!("run above"),
        };
        let client = Arc::new(client);
        match command {
            WorkOrderCommand::Create(args) => {
                let src = work_order::load(&args.work_order)?;
                let plan = create::resolve(args, from_env("floor"), &src)?;
                create::run(args, &plan, &client, cli.output)
            }
            WorkOrderCommand::Show(a) => show::show(&client, a, output),
            WorkOrderCommand::List(a) => show::list(&client, a, output),
            WorkOrderCommand::Resume(args) => watch::run(client, &args.work_order_id),
            WorkOrderCommand::Download(a) => review::download(
                &client,
                &a.work_order_id,
                a.out.as_deref(),
                a.round,
                a.force,
                cli.output,
            ),
            WorkOrderCommand::Accept(a) => review::decide(
                &client,
                &a.work_order_id,
                None,
                a.yes,
                a.idempotency_key.as_deref(),
                cli.output,
            ),
            WorkOrderCommand::Reject(a) => {
                let reason = match (&a.reason, &a.reason_file) {
                    (Some(r), _) => r.clone(),
                    (None, Some(f)) => std::fs::read_to_string(f)
                        .map_err(|e| format!("--reason-file {}: {e}", f.display()))?,
                    (None, None) => unreachable!("clap requires one"),
                };
                if reason.trim().is_empty() {
                    return Err(
                        "the reason is empty: say what to change with --reason or --reason-file"
                            .to_owned(),
                    );
                }
                review::decide(
                    &client,
                    &a.work_order_id,
                    Some(&reason),
                    a.yes,
                    a.idempotency_key.as_deref(),
                    cli.output,
                )
            }
            WorkOrderCommand::Amend(a) => {
                let read = |flag: &str, f: &std::path::Path| {
                    std::fs::read_to_string(f).map_err(|e| format!("{flag} {}: {e}", f.display()))
                };
                let reply = match (&a.reply, &a.reply_file) {
                    (Some(r), _) => r.clone(),
                    (None, Some(f)) => read("--reply-file", f)?,
                    (None, None) => unreachable!("clap requires one"),
                };
                if reply.trim().is_empty() {
                    return Err(
                        "the reply is empty: answer the Floor's reasons with --reply or --reply-file"
                            .to_owned(),
                    );
                }
                let request = match &a.request_file {
                    Some(f) => Some(read("--request-file", f)?),
                    None => None,
                };
                if request.as_deref().is_some_and(|r| r.trim().is_empty()) {
                    return Err("--request-file: the file is empty".to_owned());
                }
                if a.title.as_deref().is_some_and(|t| t.trim().is_empty()) {
                    return Err("--title is empty".to_owned());
                }
                review::amend(
                    &client,
                    &review::Amendment {
                        id: &a.work_order_id,
                        reply: &reply,
                        title: a.title.as_deref(),
                        request: request.as_deref(),
                    },
                    a.yes,
                    a.idempotency_key.as_deref(),
                    cli.output,
                )
            }
        }
    });
    report(result)
}

/// `matara use <url>`: the address the other commands talk to when none is given.
fn use_address(url: &str) -> Result<(), String> {
    let mut saved = config::load()?;
    saved.switch_to(url)?;
    config::save(&saved)?;
    eprintln!("Now using {}", config::target_key(url));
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

/// The address and token, from flags, then the environment. Then the config file that `matara docker up` writes.
fn connect(c: &Connection, token_from_env: bool) -> Result<api::Client, String> {
    let saved = config::load()?;
    let url = c.url.as_deref().or(saved.current.as_deref()).ok_or(
        "no Matara address: pass --url, e.g. --url https://matara.example.com, or set MATARA_URL",
    )?;
    let base = api::rest_base(url).map_err(|e| format!("--url or MATARA_URL: {e}"))?;
    let token = match (&c.token, &c.token_file) {
        (Some(_), Some(_)) if !token_from_env => {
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
        // A saved token goes only to the address it was saved for.
        (None, None) => match saved.token_for(url) {
            Some(t) => t.to_owned(),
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
