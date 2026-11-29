//! `matara wo create`: from a Work Order file to a Work Order on a Floor.

use std::{
    io::{IsTerminal, Write},
    path::PathBuf,
};

use reqwest::Method;
use serde_json::{Map, Value, json};

use crate::{
    api::{self, Client, Error, Payload, Problem},
    cli::{CreateArgs, Output},
    inputs::{self, Input, human_size},
    money,
    term::printable,
    work_order::{self, Source},
};

/// A value and where it came from, so an error can name the flag or key to fix.
#[derive(Debug, Clone, PartialEq)]
pub struct Sourced {
    pub value: String,
    pub from: String,
}

/// What the command line and the file settle, before asking Matara anything.
#[derive(Debug)]
pub struct Plan {
    pub file: PathBuf,
    pub floor: Option<Sourced>,
    pub title: Sourced,
    pub budget_nano: i64,
    pub budget_from: String,
    pub customer: Option<Sourced>,
    pub acceptance: Option<Sourced>,
    pub due: Option<Sourced>,
    pub profile: Option<Sourced>,
    pub request: String,
    pub input_paths: Vec<PathBuf>,
    pub inputs_from: String,
}

/// Settles each field: a flag wins over the front matter, and the front matter over the environment and the
/// defaults. `floor_from_env` is true when `--floor` holds `MATARA_FLOOR` rather than a flag.
pub fn resolve(args: &CreateArgs, floor_from_env: bool, src: &Source) -> Result<Plan, String> {
    let file = src.file.display().to_string();
    let key = |k: &str| format!("`{k}:` in {file}");
    let flag = |v: &Option<String>, name: &str| {
        v.clone().map(|value| Sourced {
            value,
            from: name.to_owned(),
        })
    };
    let front = |v: &Option<String>, k: &str| {
        v.clone().map(|value| Sourced {
            value,
            from: key(k),
        })
    };
    let f = &src.front;

    if src.body.trim().is_empty() {
        return Err(format!(
            "{file} has no request: write it below the front matter"
        ));
    }

    let floor = if floor_from_env {
        front(&f.floor, "floor").or_else(|| flag(&args.floor, "MATARA_FLOOR"))
    } else {
        flag(&args.floor, "--floor").or_else(|| front(&f.floor, "floor"))
    };

    let title = flag(&args.title, "--title")
        .or_else(|| front(&f.title, "title"))
        .or_else(|| {
            work_order::first_heading(&src.body).map(|value| Sourced {
                value,
                from: format!("the first heading of {file}"),
            })
        })
        .ok_or_else(|| {
            format!("{file} has no title: start it with a `# Heading`, or pass --title")
        })?;

    let budget = flag(&args.budget, "--budget")
        .or_else(|| front(&f.budget, "budget"))
        .ok_or_else(|| {
            format!(
                "no budget: pass --budget in dollars, e.g. --budget 5, or set `budget:` in {file}"
            )
        })?;
    let budget_nano =
        money::dollars_to_nano(&budget.value).map_err(|e| format!("{}: {e}", budget.from))?;

    let due = flag(&args.due, "--due").or_else(|| front(&f.due, "due"));
    if let Some(d) = &due
        && !is_date(&d.value)
    {
        return Err(format!(
            "{}: `{}` is not a date like 2026-12-31",
            d.from, d.value
        ));
    }

    let (input_paths, inputs_from) = if !args.inputs.is_empty() {
        (args.inputs.clone(), "--input".to_owned())
    } else if let Some(dir) = &src.inputs {
        (vec![dir.clone()], dir.display().to_string())
    } else {
        (Vec::new(), String::new())
    };

    Ok(Plan {
        file: src.file.clone(),
        floor,
        title,
        budget_nano,
        budget_from: budget.from,
        customer: flag(&args.customer, "--customer").or_else(|| front(&f.customer, "customer")),
        acceptance: front(&f.acceptance, "acceptance"),
        due,
        profile: flag(&args.profile, "--profile").or_else(|| front(&f.profile, "profile")),
        request: src.body.clone(),
        input_paths,
        inputs_from,
    })
}

fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
        && matches!(s[5..7].parse::<u8>(), Ok(1..=12))
        && matches!(s[8..10].parse::<u8>(), Ok(1..=31))
}

/// An id as Matara writes one: a UUID in its hyphenated form.
pub fn is_id(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

pub struct Floor {
    pub id: String,
    pub name: String,
    pub default_revision_id: String,
}

struct Customer {
    id: String,
    shown: String,
}

/// Runs the command. `Err` is the message to print; nothing was created when it is returned before the create.
pub fn run(
    args: &CreateArgs,
    plan: &Plan,
    client: &std::sync::Arc<Client>,
    output: Output,
) -> Result<(), String> {
    let inputs = inputs::collect(&plan.input_paths, &plan.inputs_from)?;

    let me = client.get("/me").map_err(|e| token_error(&e))?;
    let my_id = text(&me, "id");
    let is_user = text(&me, "kind") == "user";
    if !me["station_id"].is_null() {
        return Err("this token is a Station Worker's, and a Station Worker may not create Work Orders; use a token of a User or of a Service Account without a Station".to_owned());
    }

    let floor_arg = plan.floor.as_ref().ok_or_else(|| {
        format!(
            "no Floor: pass --floor with the Floor's name or id, e.g. --floor product-development, set `floor:` in {}, or set MATARA_FLOOR",
            plan.file.display()
        )
    })?;
    let floor = find_floor(client, floor_arg)?;
    check_floor_takes_work(client, &floor)?;

    let customer = match &plan.customer {
        Some(c) => find_customer(client, c, &me)?,
        None if is_user => Customer {
            id: my_id.clone(),
            shown: format!("you, {}", person(&me)),
        },
        None => {
            return Err(format!(
                "this token is a Service Account's, which must name the Work Order's customer: pass --customer with a User's email or id, or set `customer:` in {}",
                plan.file.display()
            ));
        }
    };

    if !inputs.is_empty() && !takes_attachments(client) {
        return Err(NO_INPUTS_YET.to_owned());
    }

    let body = submit_body(plan, &floor, &customer, &inputs);
    eprint!("{}", summary(plan, &floor, &customer, &inputs));

    if args.dry_run {
        print_dry_run(client, &floor, &inputs, &body, output);
        eprintln!("Dry run: nothing was uploaded or created.");
        return Ok(());
    }

    crate::review::confirm("Create this Work Order?", args.yes, "create the Work Order")?;

    upload(client, &floor, &inputs)?;

    let key = args
        .idempotency_key
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    eprintln!(
        "Creating it with Idempotency-Key {key}; if this run is cut short, rerun it with --idempotency-key {key}"
    );
    let created = match client.write(Method::POST, "/work_orders", &key, Payload::Json(&body)) {
        Ok((_, v)) => v,
        Err(Error::Unreachable(e)) => {
            return Err(format!(
                "{e}\nMatara may have created the Work Order. To finish without creating it twice, run the same command again with --idempotency-key {key}"
            ));
        }
        Err(Error::Refused(p)) if p.status >= 500 => {
            return Err(format!(
                "{}\nMatara may have created the Work Order. To finish without creating it twice, run the same command again with --idempotency-key {key}",
                p.message()
            ));
        }
        Err(Error::Refused(p)) => return Err(refusal(&p, plan, &inputs)),
    };

    let id = text(&created, "id");
    eprintln!(
        "Created Work Order {} on {}, {}.",
        printable(&id),
        printable(&floor.name),
        printable(&text(&created, "state").replace('_', " "))
    );
    match output {
        Output::Json => println!("{}", pretty(&created)),
        Output::Text => println!("{id}"),
    }
    let _ = std::io::stdout().flush();
    if follows(args.detach) {
        // The Work Order exists: a view that fails is not a failed create.
        if let Err(e) = crate::watch::run(client.clone(), &id) {
            eprintln!(
                "The view stopped: {e}\nWork Order {id} was created. To follow it: matara wo resume {id}"
            );
        }
    }
    Ok(())
}

/// Whether `create` stays attached: only with a person at a terminal on every side, so a script never blocks.
fn follows(detach: bool) -> bool {
    !detach
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && std::io::stderr().is_terminal()
}

const NO_INPUTS_YET: &str = "this Matara cannot take file inputs yet: its POST /work_orders has no `attachments`. Nothing was uploaded or created; send the Work Order without --input (and without an inputs/ folder), or ask for a newer Matara";

fn token_error(e: &Error) -> String {
    match e {
        Error::Refused(p) if p.status == 401 => format!(
            "Matara did not accept the token ({}); check --token, --token-file or MATARA_TOKEN",
            p.detail
        ),
        Error::Refused(p) if p.status == 404 => format!(
            "no Matara API at this address ({}); check --url or MATARA_URL",
            p.message()
        ),
        other => format!("{other}; check --url or MATARA_URL"),
    }
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_owned()
}

fn person(v: &Value) -> String {
    let (name, email) = (printable(&text(v, "name")), printable(&text(v, "email")));
    match (name.is_empty(), email.is_empty()) {
        (false, false) => format!("{name} <{email}>"),
        (false, true) => name,
        (true, false) => email,
        (true, true) => printable(&text(v, "id")),
    }
}

fn floor_of(v: &Value) -> Floor {
    Floor {
        id: text(v, "id"),
        name: text(v, "name"),
        default_revision_id: text(v, "default_revision_id"),
    }
}

/// The Floor whose id is `arg`, or whose `name` is exactly `arg`.
pub fn find_floor(client: &Client, arg: &Sourced) -> Result<Floor, String> {
    let want = arg.value.as_str();
    if is_id(want) {
        match client.get(&format!("/floors/{want}")) {
            Ok(v) => return Ok(floor_of(&v)),
            Err(Error::Refused(p)) if p.status == 404 => {}
            Err(e) => return Err(format!("{}: reading Floor {want}: {e}", arg.from)),
        }
    }
    let all = client
        .list("/floors")
        .map_err(|e| format!("{}: listing the Floors: {e}", arg.from))?;
    let named: Vec<&Value> = all.iter().filter(|f| text(f, "name") == want).collect();
    match named.as_slice() {
        [one] => Ok(floor_of(one)),
        [] => {
            let mut m = format!("{}: no Floor is named `{want}`", arg.from);
            if all.is_empty() {
                m.push_str(", and this token sees no Floors");
            } else {
                m.push_str(". The Floors:");
                for f in &all {
                    m.push_str(&format!(
                        "\n  {}  {}",
                        printable(&text(f, "name")),
                        printable(&text(f, "id"))
                    ));
                }
            }
            Err(m)
        }
        many => {
            let mut m = format!(
                "{}: {} Floors are named `{want}`; pass the id of one:",
                arg.from,
                many.len()
            );
            for f in many {
                m.push_str(&format!(
                    "\n  {}  {}",
                    printable(&text(f, "id")),
                    printable(&text(f, "name"))
                ));
            }
            Err(m)
        }
    }
}

/// Matara refuses a Work Order on a Revision with a group that has no Root Station; say so before uploading
/// anything. When the groups cannot be read, the create itself decides.
fn check_floor_takes_work(client: &Client, floor: &Floor) -> Result<(), String> {
    let path = format!(
        "/station_groups?floor_revision_id={}",
        api::encode(&floor.default_revision_id)
    );
    let Ok(groups) = client.list(&path) else {
        return Ok(());
    };
    let empty: Vec<String> = groups
        .iter()
        .filter(|g| g["root_station_id"].is_null())
        .map(|g| text(g, "name"))
        .collect();
    if groups.is_empty() || !empty.is_empty() {
        let which = if groups.is_empty() {
            "it has no Station Groups".to_owned()
        } else {
            format!("its group {} has no Root Station", empty.join(", "))
        };
        return Err(printable(&format!(
            "Floor {} cannot take Work Orders: on its default Revision {which}",
            floor.name
        )));
    }
    Ok(())
}

fn find_customer(client: &Client, c: &Sourced, me: &Value) -> Result<Customer, String> {
    let want = c.value.trim();
    let mine = text(me, "kind") == "user";
    if is_id(want) {
        let shown = if mine && want == text(me, "id") {
            format!("you, {}", person(me))
        } else {
            match client.get(&format!("/users/{want}")) {
                Ok(u) => person(&u),
                Err(_) => format!("User {want}"),
            }
        };
        return Ok(Customer {
            id: want.to_owned(),
            shown,
        });
    }
    if !want.contains('@') {
        return Err(format!(
            "{}: `{want}` is neither an email nor a User id",
            c.from
        ));
    }
    if mine && text(me, "email").eq_ignore_ascii_case(want) {
        return Ok(Customer {
            id: text(me, "id"),
            shown: format!("you, {}", person(me)),
        });
    }
    let users = client.list("/users").map_err(|e| match e {
        Error::Refused(p) if p.status == 403 => format!(
            "{}: this token may not list Users, so it cannot find `{want}`; give the User's id instead",
            c.from
        ),
        e => format!("{}: listing the Users: {e}", c.from),
    })?;
    users
        .iter()
        .find(|u| text(u, "email").eq_ignore_ascii_case(want))
        .map(|u| Customer {
            id: text(u, "id"),
            shown: person(u),
        })
        .ok_or_else(|| format!("{}: no User has the email `{want}`", c.from))
}

/// Whether this Matara's submit takes `attachments`, read from its OpenAPI document. When the document says
/// nothing either way, the create decides (and answers 422 for an unknown field).
fn takes_attachments(client: &Client) -> bool {
    let Ok(doc) = client.get("/openapi.json") else {
        return true;
    };
    match doc.pointer("/components/schemas/SubmitBody/properties") {
        Some(props) => props.get("attachments").is_some(),
        None => true,
    }
}

fn submit_body(plan: &Plan, floor: &Floor, customer: &Customer, inputs: &[Input]) -> Value {
    let mut b = Map::new();
    b.insert("floor_id".into(), json!(floor.id));
    b.insert("title".into(), json!(plan.title.value));
    b.insert("request".into(), json!(plan.request));
    b.insert("budget_nano".into(), json!(plan.budget_nano.to_string()));
    b.insert("customer_id".into(), json!(customer.id));
    if let Some(a) = &plan.acceptance {
        b.insert("acceptance".into(), json!(a.value));
    }
    if let Some(d) = &plan.due {
        b.insert("due_on".into(), json!(d.value));
    }
    if let Some(p) = &plan.profile {
        b.insert("profile".into(), json!(p.value));
    }
    if !inputs.is_empty() {
        let a: Vec<Value> = inputs
            .iter()
            .map(|i| json!({"label": i.label, "file_sha256": i.sha256}))
            .collect();
        b.insert("attachments".into(), Value::Array(a));
    }
    Value::Object(b)
}

fn summary(plan: &Plan, floor: &Floor, customer: &Customer, inputs: &[Input]) -> String {
    let mut s = String::new();
    let mut row = |k: &str, v: &str| s.push_str(&format!("{k:<10}{v}\n"));
    row(
        "Floor",
        &printable(&format!("{} ({})", floor.name, floor.id)),
    );
    row("Title", &plan.title.value);
    row("Budget", &money::dollars_and_cents(plan.budget_nano));
    row("Customer", &customer.shown);
    if let Some(d) = &plan.due {
        row("Due", &d.value);
    }
    if let Some(p) = &plan.profile {
        row("Profile", &p.value);
    }
    row(
        "Request",
        &format!(
            "{} from {}",
            human_size(plan.request.len() as u64),
            plan.file.display()
        ),
    );
    if let Some(a) = &plan.acceptance {
        row(
            "Accept",
            &format!("{} from {}", human_size(a.value.len() as u64), a.from),
        );
    }
    if inputs.is_empty() {
        row("Inputs", "none");
    } else {
        let total: u64 = inputs.iter().map(|i| i.size).sum();
        let n = inputs.len();
        row(
            "Inputs",
            &format!(
                "{n} file{}, {}",
                if n == 1 { "" } else { "s" },
                human_size(total)
            ),
        );
        let width = inputs
            .iter()
            .map(|i| i.label.chars().count())
            .max()
            .unwrap_or(0);
        for i in inputs {
            s.push_str(&format!("  {:<width$}  {}\n", i.label, human_size(i.size)));
        }
    }
    s
}

fn print_dry_run(client: &Client, floor: &Floor, inputs: &[Input], body: &Value, output: Output) {
    let mut uploads = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for i in inputs.iter().filter(|i| seen.insert(i.sha256.clone())) {
        uploads.push(json!({
            "method": "PUT",
            "url": format!("{}/floors/{}/files/{}", client.base(), floor.id, i.sha256),
            "path": i.path.display().to_string(),
            "size": i.size,
            "content_type": i.media_type,
        }));
    }
    let create = json!({
        "method": "POST",
        "url": format!("{}/work_orders", client.base()),
        "body": body,
    });
    match output {
        Output::Json => println!(
            "{}",
            pretty(&json!({"dry_run": true, "uploads": uploads, "create": create}))
        ),
        Output::Text => {
            for u in &uploads {
                println!(
                    "{} {}  <- {}",
                    u["method"].as_str().unwrap_or(""),
                    u["url"].as_str().unwrap_or(""),
                    u["path"].as_str().unwrap_or("")
                );
            }
            println!("POST {}/work_orders", client.base());
            println!("{}", pretty(body));
        }
    }
}

fn upload(client: &Client, floor: &Floor, inputs: &[Input]) -> Result<(), String> {
    let mut done = std::collections::HashSet::new();
    for i in inputs {
        if !done.insert(i.sha256.clone()) {
            continue;
        }
        let key = uuid::Uuid::new_v4().to_string();
        let path = format!("/floors/{}/files/{}", floor.id, i.sha256);
        let payload = Payload::File {
            path: &i.path,
            size: i.size,
            media_type: &i.media_type,
        };
        client
            .write(Method::PUT, &path, &key, payload)
            .map_err(|e| {
                format!(
                    "uploading input {} ({}): {e}\nNothing was created.",
                    i.label,
                    i.path.display()
                )
            })?;
        eprintln!("Uploaded {} ({})", i.label, human_size(i.size));
    }
    Ok(())
}

/// Matara refused the create: name what to fix for each refused field, in Matara's words.
fn refusal(p: &Problem, plan: &Plan, inputs: &[Input]) -> String {
    if p.status == 422
        && p.fields
            .iter()
            .any(|(ptr, code, _)| code == "unknown_field" && ptr.starts_with("/attachments"))
    {
        return format!(
            "this Matara cannot take file inputs yet: it answered that `attachments` is not a known field. Nothing was created; the input files were uploaded to the Floor's Files and stay there unattached. Send the Work Order without inputs, or ask for a newer Matara.\n{}",
            p.message()
        );
    }
    let mut m = format!("Matara refused the Work Order ({} {})", p.status, p.code);
    if p.fields.is_empty() {
        m.push_str(&format!(": {}", p.detail));
        return m;
    }
    for (ptr, _, detail) in &p.fields {
        m.push_str(&format!("\n  {}: {detail}", source_of(ptr, plan, inputs)));
    }
    m
}

fn source_of(pointer: &str, plan: &Plan, inputs: &[Input]) -> String {
    let file = plan.file.display();
    let or = |s: &Option<Sourced>, fallback: &str| {
        s.as_ref()
            .map_or_else(|| fallback.to_owned(), |s| s.from.clone())
    };
    let mut parts = pointer.trim_start_matches('/').splitn(3, '/');
    match parts.next().unwrap_or("") {
        "floor_id" => or(&plan.floor, "--floor"),
        "title" => plan.title.from.clone(),
        "request" => format!("the request in {file}"),
        "acceptance" => or(&plan.acceptance, "`acceptance:`"),
        "budget_nano" => plan.budget_from.clone(),
        "customer_id" => or(&plan.customer, "--customer"),
        "due_on" => or(&plan.due, "--due"),
        "profile" => or(&plan.profile, "--profile"),
        "attachments" => match parts
            .next()
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| inputs.get(n))
        {
            Some(i) => format!("input {} ({})", i.label, i.path.display()),
            None => "the inputs".to_owned(),
        },
        "" => "the Work Order".to_owned(),
        other => format!("`{other}`"),
    }
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work_order::FrontMatter;

    fn args(f: impl FnOnce(&mut CreateArgs)) -> CreateArgs {
        let mut a = CreateArgs {
            work_order: "wo.md".into(),
            floor: None,
            budget: None,
            inputs: vec![],
            title: None,
            customer: None,
            due: None,
            profile: None,
            dry_run: false,
            yes: false,
            detach: false,
            idempotency_key: None,
        };
        f(&mut a);
        a
    }

    fn source(front: FrontMatter, body: &str) -> Source {
        Source {
            file: "wo.md".into(),
            inputs: Some("inputs".into()),
            front,
            body: body.to_owned(),
        }
    }

    fn full_front() -> FrontMatter {
        FrontMatter {
            floor: Some("front-floor".into()),
            title: Some("Front title".into()),
            budget: Some("2".into()),
            customer: Some("front@example.com".into()),
            acceptance: Some("It works".into()),
            due: Some("2026-12-01".into()),
            profile: Some("front-profile".into()),
        }
    }

    #[test]
    fn flags_win_over_the_front_matter() {
        let a = args(|a| {
            a.floor = Some("flag-floor".into());
            a.title = Some("Flag title".into());
            a.budget = Some("12.50".into());
            a.customer = Some("flag@example.com".into());
            a.due = Some("2027-01-02".into());
            a.profile = Some("flag-profile".into());
            a.inputs = vec!["extra.txt".into()];
        });
        let p = resolve(&a, false, &source(full_front(), "# Heading\nBody\n")).unwrap();
        assert_eq!(
            p.floor.unwrap(),
            Sourced {
                value: "flag-floor".into(),
                from: "--floor".into()
            }
        );
        assert_eq!(p.title.value, "Flag title");
        assert_eq!(
            (p.budget_nano, p.budget_from.as_str()),
            (12_500_000_000, "--budget")
        );
        assert_eq!(p.customer.unwrap().value, "flag@example.com");
        assert_eq!(p.due.unwrap().value, "2027-01-02");
        assert_eq!(p.profile.unwrap().value, "flag-profile");
        assert_eq!(p.input_paths, [PathBuf::from("extra.txt")]);
        assert_eq!(p.acceptance.unwrap().value, "It works");
    }

    #[test]
    fn the_front_matter_wins_over_the_environment_and_defaults() {
        let a = args(|a| a.floor = Some("env-floor".into()));
        let p = resolve(&a, true, &source(full_front(), "# Heading\nBody\n")).unwrap();
        assert_eq!(
            p.floor.unwrap(),
            Sourced {
                value: "front-floor".into(),
                from: "`floor:` in wo.md".into()
            }
        );
        assert_eq!(p.title.value, "Front title");
        assert_eq!(
            (p.budget_nano, p.budget_from.as_str()),
            (2_000_000_000, "`budget:` in wo.md")
        );
        assert_eq!(p.input_paths, [PathBuf::from("inputs")]);
    }

    #[test]
    fn defaults_fill_the_rest() {
        let front = FrontMatter {
            budget: Some("5".into()),
            ..FrontMatter::default()
        };
        let a = args(|a| a.floor = Some("env-floor".into()));
        let p = resolve(&a, true, &source(front, "\n# The heading\nBody\n")).unwrap();
        assert_eq!(p.floor.unwrap().from, "MATARA_FLOOR");
        assert_eq!(p.title.value, "The heading");
        assert_eq!(p.title.from, "the first heading of wo.md");
        assert!(p.customer.is_none() && p.acceptance.is_none() && p.due.is_none());
    }

    #[test]
    fn errors_name_what_to_fix() {
        let none = FrontMatter::default();
        let e = resolve(&args(|_| {}), false, &source(none.clone(), "# T\nb")).unwrap_err();
        assert!(e.contains("--budget") && e.contains("`budget:`"), "{e}");
        let e = resolve(
            &args(|a| a.budget = Some("1".into())),
            false,
            &source(none.clone(), "no heading"),
        )
        .unwrap_err();
        assert!(e.contains("--title"), "{e}");
        let front = FrontMatter {
            budget: Some("0.0000000001".into()),
            ..none.clone()
        };
        let e = resolve(&args(|_| {}), false, &source(front, "# T\nb")).unwrap_err();
        assert!(e.starts_with("`budget:` in wo.md:"), "{e}");
        let e = resolve(
            &args(|a| {
                a.budget = Some("1".into());
                a.due = Some("12/01/2026".into());
            }),
            false,
            &source(none.clone(), "# T\nb"),
        )
        .unwrap_err();
        assert!(e.starts_with("--due:"), "{e}");
        let e = resolve(
            &args(|a| a.budget = Some("1".into())),
            false,
            &source(none, "\n  \n"),
        )
        .unwrap_err();
        assert!(e.contains("no request"), "{e}");
    }

    #[test]
    fn knows_ids_and_dates() {
        assert!(is_id("01a21258-d4f9-74d3-ba34-9c9f4f607bfd"));
        assert!(!is_id("product-development"));
        assert!(is_date("2026-12-31"));
        assert!(!is_date("2026-13-01") && !is_date("2026-1-01") && !is_date("tomorrow"));
    }
}
