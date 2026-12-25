//! `matara wo show` and `matara wo list`: a Work Order at a glance, in plain words. Everything shown is read
//! from Matara's API, including open Asks and History. The watch view draws again at each poll.

use std::{
    collections::HashMap,
    io::{IsTerminal, Write},
    thread::sleep,
    time::Duration,
};

use chrono::{DateTime, Local, Utc};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    api::{Client, Error, encode},
    cli::{ListArgs, Output, ShowArgs},
    create::{self, Sourced},
    money,
    term::printable,
    work_order::{open_asks, order, root_id, root_item},
};

/// How often `--watch` reads the Work Order again.
pub const WATCH_EVERY: Duration = Duration::from_secs(2);
/// Reads that fail in a row before `--watch` gives up.
const WATCH_FAILURES: usize = 10;
const RECENT_SHOWN: usize = 8;
const RECENT_READ: usize = 50;
const TITLE_WIDTH: usize = 52;
const LIST_PAGE: usize = 20;

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_owned()
}

fn shown(v: &Value, k: &str) -> String {
    printable(&text(v, k))
}

fn visibly_blocked(state: &str, blocked: bool) -> bool {
    blocked && matches!(state, "in_handoff" | "in_work")
}

pub(crate) fn open_blockers(item: &Value) -> Vec<&Value> {
    let mut open: Vec<_> = item["blockers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["cleared_at"].is_null())
        .collect();
    open.sort_by_key(|b| when(b, "raised_at"));
    open
}

pub(crate) fn blocker_why(reason: &str) -> String {
    match reason {
        "gave_up" => "its agent gave up".to_owned(),
        "crashes" => "its runner kept crashing".to_owned(),
        "not_responding" => "its runner stopped responding".to_owned(),
        "image_incompatible" => "its Station image is incompatible".to_owned(),
        _ => short(&printable(reason), 110),
    }
}

fn nano(v: &Value, k: &str) -> i64 {
    match v.get(k) {
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        Some(n) => n.as_i64().unwrap_or(0),
        None => 0,
    }
}

fn when(v: &Value, k: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(v.get(k)?.as_str()?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// What a Work Order's view needs that does not change while it is watched: read once per command.
#[derive(Clone)]
pub struct Fixed {
    pub stations: HashMap<String, String>,
    /// Users' names by id, for the actors of the History read so far.
    pub users: HashMap<String, String>,
    pub floor: String,
    pub revision: Option<i64>,
}

/// Everything read from Matara for one view.
pub struct Snapshot {
    pub wo: Value,
    /// The Work Order's items in tree order; the first is the Work Order's own.
    pub items: Vec<Value>,
    pub fixed: Fixed,
    pub asks: Vec<Value>,
    /// The latest History events, newest first.
    pub events: Vec<Value>,
}

/// Reads the Work Order, tree, Asks and recent History. Revision metadata and the names of History's users are
/// fetched once.
pub fn fetch(client: &Client, id: &str, fixed: &mut Option<Fixed>) -> Result<Snapshot, Error> {
    let wo = order(client, id)?;
    let path = format!("/orders/{}", encode(id));
    let root = root_id(&wo).map_err(Error::Unreachable)?.to_owned();
    let items = tree_order(client.list(&format!("{path}/items"))?, &root);
    let asks = open_asks(client, id, false)?;
    let mut response = client.get(&format!("{path}/history?order=desc&limit={RECENT_READ}"))?;
    let events: Vec<Value> = response["data"]
        .as_array_mut()
        .map(std::mem::take)
        .unwrap_or_default();
    let fixed = fixed.get_or_insert_with(|| revision_metadata(client, &wo));
    for event in &events {
        let actor = &event["actor"];
        if actor["kind"] == "user"
            && let Some(user) = actor["id"].as_str()
            && !fixed.users.contains_key(user)
        {
            let name = user_name(client, user);
            fixed.users.insert(user.to_owned(), name);
        }
    }
    Ok(Snapshot {
        wo,
        items,
        fixed: fixed.clone(),
        asks,
        events,
    })
}

/// A user's email. Matara shows a user only to Owners, Admins and that user, so for anyone else the name is the id.
fn user_name(client: &Client, id: &str) -> String {
    client
        .get(&format!("/users/{}", encode(id)))
        .ok()
        .map(|response| shown(&response["data"], "email"))
        .filter(|email| !email.is_empty())
        .unwrap_or_else(|| id.to_owned())
}

pub fn station_names(client: &Client, revision_id: &str) -> HashMap<String, String> {
    client
        .list(&format!("/revisions/{}/stations", encode(revision_id)))
        .unwrap_or_default()
        .iter()
        .map(|s| (text(s, "id"), shown(s, "name")))
        .collect()
}

fn revision_metadata(client: &Client, wo: &Value) -> Fixed {
    let stations = station_names(client, &text(wo, "revision_id"));
    let floor_id = text(wo, "floor_id");
    let floor = client
        .list("/floors")
        .unwrap_or_default()
        .into_iter()
        .find(|f| f["id"] == floor_id)
        .map(|f| shown(&f, "name"))
        .unwrap_or_else(|| printable(&floor_id));
    let revision = client
        .list(&format!("/floors/{}/revisions", encode(&floor_id)))
        .unwrap_or_default()
        .into_iter()
        .find(|r| r["id"] == wo["revision_id"])
        .and_then(|r| r["number"].as_i64());
    Fixed {
        stations,
        users: HashMap::new(),
        floor,
        revision,
    }
}

fn tree_order(items: Vec<Value>, root: &str) -> Vec<Value> {
    let mut children: HashMap<String, Vec<Value>> = HashMap::new();
    for item in items {
        children
            .entry(text(&item, "parent_id"))
            .or_default()
            .push(item);
    }
    let mut stack: Vec<_> = children
        .remove("")
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i["id"] == root)
        .map(|i| (i, 0))
        .collect();
    let mut ordered = Vec::new();
    while let Some((mut item, depth)) = stack.pop() {
        if let Some(nested) = children.remove(&text(&item, "id")) {
            stack.extend(nested.into_iter().rev().map(|i| (i, depth + 1)));
        }
        item["depth"] = json!(depth);
        ordered.push(item);
    }
    ordered
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub id: String,
    pub title: String,
    pub state: String,
    pub status: String,
    pub submitted_at: Option<String>,
    pub seconds_since_submit: Option<i64>,
    pub budget_nano: i64,
    pub spent_nano: i64,
    pub percent_spent: i64,
    pub floor: String,
    pub revision: Option<i64>,
    pub commitment: Option<String>,
    pub items: Vec<Line>,
    pub trouble: Vec<Trouble>,
    pub recent: Vec<Recent>,
    /// True when the Work Order has ended: `--watch` stops.
    pub settled: bool,
}

#[derive(Debug, Serialize)]
pub struct Line {
    pub id: String,
    pub depth: i64,
    pub station: String,
    pub title: String,
    pub state: String,
    pub status: String,
    pub mark: String,
    pub since: Option<String>,
    pub seconds_in_state: Option<i64>,
    /// How long it took, for an item that is done.
    pub took_seconds: Option<i64>,
    pub own_spend_nano: i64,
    pub sent_back: i64,
    pub pushed_back: i64,
}

#[derive(Debug, Serialize)]
pub struct Trouble {
    pub item: String,
    pub station: String,
    pub what: String,
}

#[derive(Debug, Serialize)]
pub struct Recent {
    pub at: String,
    pub seconds_ago: i64,
    pub sentence: String,
}

fn secs(a: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Option<i64> {
    a.map(|t| (now - t).num_seconds().max(0))
}

/// `45 s`, `12 min`, `1 h 05 min`, `2 d 3 h`.
pub fn span(seconds: i64) -> String {
    let s = seconds.max(0);
    match s {
        0..=59 => format!("{s} s"),
        60..=3599 => format!("{} min", s / 60),
        3600..=86399 => format!("{} h {:02} min", s / 3600, s % 3600 / 60),
        _ => format!("{} d {} h", s / 86400, s % 86400 / 3600),
    }
}

/// Text cut to `max` characters, on one line, with `…` where it was cut.
pub fn short(s: &str, max: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        one
    } else {
        let cut: String = one.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", cut.trim_end())
    }
}

fn times(n: i64) -> String {
    match n {
        1 => "once".to_owned(),
        2 => "twice".to_owned(),
        n => format!("{n} times"),
    }
}

fn state_words(item: &Value, root: bool) -> (&'static str, &'static str) {
    match (text(item, "state").as_str(), root) {
        ("in_handoff", _) => ("○", "reading the request"),
        ("pushed_back", true) => ("↩", "pushed back, waiting for a reply"),
        ("pushed_back", false) => ("↩", "pushed back, waiting for a reply"),
        ("in_work", _) => ("●", "working"),
        ("in_review", true) => ("◆", "returned for your review"),
        ("in_review", false) => ("◆", "returned, being checked"),
        ("paused", _) => ("⏸", "paused, budget used up"),
        ("accepted", _) => ("✓", "done"),
        ("cancelled", _) => ("✗", "cancelled"),
        _ => ("?", "in an unknown state"),
    }
}

/// The open Blockers of an item that has not ended.
fn trouble_of(item: &Value, station: &str, now: DateTime<Utc>) -> Vec<Trouble> {
    if matches!(text(item, "state").as_str(), "accepted" | "cancelled") {
        return vec![];
    }
    open_blockers(item)
        .into_iter()
        .map(|blocker| {
            let detail = shown(blocker, "detail");
            let detail = if detail.is_empty() {
                String::new()
            } else {
                format!(" ({})", short(&detail, 160))
            };
            let age = secs(when(blocker, "raised_at"), now)
                .map(|n| format!(", since {} ago", span(n)))
                .unwrap_or_default();
            Trouble {
                item: shown(item, "title"),
                station: station.to_owned(),
                what: format!(
                    "blocked: {}{detail}{age}",
                    blocker_why(&text(blocker, "reason"))
                ),
            }
        })
        .collect()
}

fn sentence(
    e: &Value,
    titles: &HashMap<String, String>,
    stations: &HashMap<String, String>,
    users: &HashMap<String, String>,
) -> String {
    let actor = {
        let id = text(&e["actor"], "id");
        match text(&e["actor"], "kind").as_str() {
            "system" => "Matara".to_owned(),
            "user" => users.get(&id).cloned().unwrap_or(id),
            "station" => stations
                .get(&id)
                .map(|name| printable(name))
                .unwrap_or_else(|| "A Station".to_owned()),
            _ => "Someone".to_owned(),
        }
    };
    let item = titles
        .get(&text(e, "work_item_id"))
        .map(|t| format!("“{}”", short(t, 50)))
        .unwrap_or_else(|| "an item".to_owned());
    let d = &e["detail"];
    let first = |k: &str| short(&printable(&text(d, k)), 110);
    let said = |k: &str| short(&printable(&text(e, k)), 110);
    let target = stations
        .get(&text(e, "target_station_id"))
        .cloned()
        .unwrap_or_default();
    match text(e, "kind").as_str() {
        "submitted" => format!("{actor} submitted the Work Order."),
        "created" if !target.is_empty() => format!("{actor} handed {item} to {target}."),
        "created" => format!("{actor} created {item}."),
        "committed" => format!("{actor} took on {item}."),
        "pushed_back" => format!("{actor} pushed back {item}: {}", said("reasons")),
        "amended" => format!("{actor} answered the push back on {item}."),
        "returned" => format!("{actor} returned {item}."),
        "accepted" => format!("{actor} accepted {item}."),
        "rejected" => format!("{actor} sent {item} back: {}", said("reason")),
        "paused" => format!("{item} was paused: the budget ran out."),
        "resumed" => format!("{item} was resumed."),
        "cancelled" => format!("{actor} cancelled {item}."),
        "ask_asked" => format!("{actor} made an Ask about {item}: {}", said("ask_text")),
        "ask_answered" => format!("{actor} answered an Ask: {}", said("answer")),
        "ask_closed" => match first("reason") {
            reason if reason.is_empty() => format!("An Ask about {item} was closed."),
            reason => format!("An Ask about {item} was closed: the item was {reason}."),
        },
        "blocker_raised" => {
            let why = blocker_why(&text(d, "reason"));
            match first("detail") {
                detail if detail.is_empty() => format!("{item} was blocked: {why}."),
                detail => format!("{item} was blocked: {why} · {detail}"),
            }
        }
        "blocker_cleared" => match said("reason") {
            reason if reason.is_empty() => format!("{actor} cleared the Blocker on {item}."),
            reason => format!("{actor} cleared the Blocker on {item}: {reason}"),
        },
        "budget_changed" => format!("{actor} changed the budget of {item}."),
        "repository_created" => {
            format!(
                "{actor} created the repository {} for {item}.",
                first("name")
            )
        }
        other => format!("{actor}: {}", printable(other)),
    }
}

/// What a snapshot means, at `now`.
pub fn analyze(s: &Snapshot, now: DateTime<Utc>) -> Report {
    let wo = &s.wo;
    let id = text(wo, "id");
    let own = root_item(wo);
    let root = s.items.first().unwrap_or(&Value::Null);
    let state = text(own, "state");
    let blocked = !open_blockers(own).is_empty();
    let only_item_blocked = s.items.len() == 1 && visibly_blocked(&state, blocked);
    let budget = nano(own, "budget_nano");
    let spent = nano(own, "spent_nano");
    let name_of = |sid: &str| {
        s.fixed
            .stations
            .get(sid)
            .cloned()
            .unwrap_or_else(|| "a Station".to_owned())
    };
    let titles: HashMap<String, String> = s
        .items
        .iter()
        .map(|i| (text(i, "id"), shown(i, "title")))
        .collect();

    let mut trouble = Vec::new();
    let mut items = Vec::new();
    for (n, i) in s.items.iter().enumerate() {
        let root = n == 0;
        let (mark, plain) = state_words(i, root);
        let st = text(i, "state");
        let since_at = when(i, "state_changed_at");
        let final_ = matches!(st.as_str(), "accepted" | "cancelled");
        let station = name_of(&text(i, "station_id"));
        let found = trouble_of(i, &station, now);
        let has_trouble = !found.is_empty();
        trouble.extend(found);
        let attempt = i["attempt"].as_i64().unwrap_or(1);
        items.push(Line {
            id: text(i, "id"),
            depth: i["depth"].as_i64().unwrap_or(0),
            station,
            title: shown(i, "title"),
            state: st.clone(),
            status: if only_item_blocked { "blocked" } else { plain }.to_owned(),
            mark: if only_item_blocked || has_trouble && !final_ {
                "!".to_owned()
            } else {
                mark.to_owned()
            },
            since: since_at.map(|t| t.to_rfc3339()),
            seconds_in_state: secs(since_at, now),
            took_seconds: if st == "accepted" {
                when(i, "created_at")
                    .zip(since_at)
                    .map(|(a, b)| (b - a).num_seconds().max(0))
            } else {
                None
            },
            own_spend_nano: nano(i, "own_spend_nano"),
            sent_back: (attempt - 1).max(0),
            pushed_back: i["push_back_count"].as_i64().unwrap_or(0).max(0),
        });
    }
    let recent: Vec<Recent> = s
        .events
        .iter()
        .filter(|e| e["kind"] != "ask_closed")
        .take(RECENT_SHOWN)
        .map(|e| Recent {
            at: text(e, "at"),
            seconds_ago: secs(when(e, "at"), now).unwrap_or(0),
            sentence: sentence(e, &titles, &s.fixed.stations, &s.fixed.users),
        })
        .collect();

    let waiting_ask = s.asks.iter().any(|q| q["wait"].as_bool().unwrap_or(false));
    let status = match state.as_str() {
        "accepted" => "accepted: done".to_owned(),
        "cancelled" => "cancelled".to_owned(),
        _ if only_item_blocked => "blocked".to_owned(),
        _ if waiting_ask => "waiting for an answer".to_owned(),
        "in_handoff" => "the Floor is reading the request".to_owned(),
        "in_work" if !s.asks.is_empty() => "being worked on with an open Ask".to_owned(),
        "in_work" => "being worked on".to_owned(),
        "in_review" => "returned for your review".to_owned(),
        "pushed_back" => "pushed back, waiting for a reply".to_owned(),
        "paused" => "paused: the budget ran out".to_owned(),
        other => printable(other),
    };
    let submitted = when(own, "created_at");
    Report {
        id,
        title: shown(own, "title"),
        settled: matches!(state.as_str(), "accepted" | "cancelled"),
        state,
        status,
        submitted_at: submitted.map(|t| t.to_rfc3339()),
        seconds_since_submit: secs(submitted, now),
        budget_nano: budget,
        spent_nano: spent,
        percent_spent: if budget > 0 {
            (i128::from(spent) * 100 / i128::from(budget)) as i64
        } else {
            0
        },
        floor: s.fixed.floor.clone(),
        revision: s.fixed.revision,
        commitment: Some(shown(root, "commitment")).filter(|c| !c.is_empty()),
        items,
        trouble,
        recent,
    }
}

fn clock(rfc: &str) -> String {
    DateTime::parse_from_rfc3339(rfc)
        .map(|t| t.with_timezone(&Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

pub(crate) fn indent_block(s: &str, by: &str) -> String {
    s.lines()
        .map(|l| format!("{by}{l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The report as text for a user.
pub fn render(r: &Report) -> String {
    let mut o = String::new();
    o.push_str(&format!("{}\n", r.title));
    let age = r
        .seconds_since_submit
        .map(|n| {
            format!(
                ", submitted {} ago ({})",
                span(n),
                r.submitted_at.as_deref().map(clock).unwrap_or_default()
            )
        })
        .unwrap_or_default();
    o.push_str(&format!("State   {}{age}\n", capital(&r.status)));
    o.push_str(&format!(
        "Spent   {} of {} ({}%)\n",
        money::dollars_and_cents(r.spent_nano),
        money::dollars_and_cents(r.budget_nano),
        r.percent_spent
    ));
    let floor = match (r.floor.is_empty(), r.revision) {
        (true, _) => String::new(),
        (false, Some(n)) => format!("{}, Revision {n}", r.floor),
        (false, None) => r.floor.clone(),
    };
    o.push_str(&format!("Floor   {floor}\nId      {}\n", r.id));
    if let Some(c) = &r.commitment {
        o.push_str(&format!("\nThe Floor committed to: {}\n", short(c, 240)));
    }

    let done = r.items.iter().filter(|i| i.state == "accepted").count();
    o.push_str(&format!(
        "\nWork ({} of {} items done)\n",
        done,
        r.items.len()
    ));
    let sw = r
        .items
        .iter()
        .map(|i| i.station.chars().count())
        .max()
        .unwrap_or(0);
    for i in &r.items {
        let pad = "  ".repeat(i.depth.max(0) as usize);
        let title = short(&i.title, TITLE_WIDTH);
        let mut facts = Vec::new();
        match (i.took_seconds, i.seconds_in_state) {
            (Some(t), _) => facts.push(format!("{}, took {}", i.status, span(t))),
            (None, Some(n)) if i.state != "cancelled" => {
                facts.push(format!("{} for {}", i.status, span(n)))
            }
            _ => facts.push(i.status.clone()),
        }
        if i.own_spend_nano > 0 || !matches!(i.state.as_str(), "cancelled") {
            facts.push(money::dollars_and_cents(i.own_spend_nano));
        }
        if i.sent_back > 0 {
            facts.push(format!("sent back {}", times(i.sent_back)));
        }
        if i.pushed_back > 0 && matches!(i.state.as_str(), "in_handoff" | "pushed_back") {
            facts.push(format!("pushed back {}", times(i.pushed_back)));
        }
        o.push_str(&format!(
            "  {pad}{} {:<sw$}  {title}  {}\n",
            i.mark,
            i.station,
            facts.join(" · ")
        ));
    }

    o.push_str("\nTrouble\n");
    if r.trouble.is_empty() {
        o.push_str("  None recorded: nothing is blocked.\n");
    }
    for t in &r.trouble {
        let who = if t.station.is_empty() {
            String::new()
        } else {
            format!("{}, ", t.station)
        };
        o.push_str(&format!("  ! {who}“{}”: {}\n", short(&t.item, 40), t.what));
    }

    o.push_str("\nRecent\n");
    if r.recent.is_empty() {
        o.push_str("  Nothing yet.\n");
    }
    for e in &r.recent {
        o.push_str(&format!(
            "  {}  {}  ({} ago)\n",
            clock(&e.at),
            e.sentence,
            span(e.seconds_ago)
        ));
    }
    o
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// Writes to stdout. A reader that went away (`matara wo show … | head`) ends the command quietly.
fn emit(text: &str) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => std::process::exit(0),
        Err(e) => Err(format!("writing the output: {e}")),
    }
}

fn flush() -> Result<(), String> {
    match std::io::stdout().flush() {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => std::process::exit(0),
        _ => Ok(()),
    }
}

fn problem(e: Error) -> String {
    e.to_string()
}

pub fn show(client: &Client, args: &ShowArgs, output: Output) -> Result<(), String> {
    let id = args.work_order_id.as_str();
    let tty = std::io::stdout().is_terminal();
    let mut failures = 0;
    let mut first = true;
    let mut fixed = None;
    loop {
        let report = match fetch(client, id, &mut fixed) {
            Ok(s) => {
                failures = 0;
                analyze(&s, Utc::now())
            }
            Err(e) if args.watch && !first => {
                failures += 1;
                if failures >= WATCH_FAILURES {
                    return Err(problem(e));
                }
                eprintln!("Could not read the Work Order ({e}); trying again.");
                sleep(WATCH_EVERY);
                continue;
            }
            Err(Error::Refused(p)) if p.status == 404 => {
                return Err(format!(
                    "no Work Order {id}: {}; `matara wo list` shows the ones you can see",
                    p.detail
                ));
            }
            Err(e) => return Err(problem(e)),
        };
        first = false;
        match output {
            Output::Json => {
                let line = if args.watch {
                    serde_json::to_string(&report)
                } else {
                    serde_json::to_string_pretty(&report)
                }
                .map_err(|e| e.to_string())?;
                emit(&format!("{line}\n"))?;
            }
            Output::Text => {
                if args.watch && tty {
                    emit("\x1b[H\x1b[2J")?;
                } else if args.watch {
                    emit("\n")?;
                }
                emit(&render(&report))?;
                if args.watch {
                    emit(&format!(
                        "\n{}\n",
                        if report.settled {
                            "Stopped watching: the Work Order ended."
                        } else {
                            "Watching; Ctrl-C stops. Redrawn every 2 seconds."
                        }
                    ))?;
                }
            }
        }
        flush()?;
        if !args.watch || report.settled {
            return Ok(());
        }
        sleep(WATCH_EVERY);
    }
}

fn list_words(state: &str) -> &'static str {
    match state {
        "in_handoff" => "starting",
        "blocked" => "blocked",
        "in_work" => "working",
        "in_review" => "in review",
        "pushed_back" => "pushed back",
        "paused" => "paused",
        "accepted" => "done",
        "cancelled" => "cancelled",
        _ => "unknown",
    }
}

fn list_state(order: &Value) -> Option<&str> {
    let root = root_item(order);
    let state = root["state"].as_str()?;
    if visibly_blocked(state, !open_blockers(root).is_empty()) {
        Some("blocked")
    } else {
        Some(state)
    }
}

pub fn list(client: &Client, args: &ListArgs, output: Output) -> Result<(), String> {
    let mut path = "/orders?order=desc".to_owned();
    if let Some(f) = &args.floor {
        let floor = create::find_floor(
            client,
            &Sourced {
                value: f.clone(),
                from: "--floor".to_owned(),
            },
        )?;
        path.push_str(&format!("&floor_id={}", encode(&floor.id)));
    }
    let (rows, more) = if args.all {
        (client.list(&path).map_err(problem)?, false)
    } else {
        let page = client
            .get(&format!("{path}&limit={LIST_PAGE}"))
            .map_err(problem)?;
        let rows = page["data"].as_array().cloned().unwrap_or_default();
        let more = !page["next_after"].is_null();
        (rows, more)
    };
    let now = Utc::now();
    match output {
        Output::Json => {
            let trimmed: Vec<Value> = rows
                .iter()
                .map(|w| {
                    let r = root_item(w);
                    json!({
                        "id": w["id"], "title": r["title"], "state": list_state(w),
                        "budget_nano": r["budget_nano"], "spent_nano": r["spent_nano"],
                        "created_at": r["created_at"], "floor_id": w["floor_id"],
                    })
                })
                .collect();
            emit(&format!(
                "{}\n",
                serde_json::to_string_pretty(&json!({"work_orders": trimmed, "more": more}))
                    .map_err(|e| e.to_string())?
            ))?;
        }
        Output::Text => {
            if rows.is_empty() {
                emit("No Work Orders.\n")?;
            }
            for w in &rows {
                let r = root_item(w);
                let age = secs(when(r, "created_at"), now)
                    .map(|n| format!("{} ago", span(n)))
                    .unwrap_or_default();
                emit(&format!(
                    "{:<17}  {:>8} of {:<8}  {:<15}  {}  {}\n",
                    list_words(list_state(w).unwrap_or_default()),
                    money::dollars_and_cents(nano(r, "spent_nano")),
                    money::dollars_and_cents(nano(r, "budget_nano")),
                    age,
                    short(&shown(r, "title"), 60),
                    shown(w, "id"),
                ))?;
            }
            if more {
                emit("More Work Orders exist: --all shows every one.\n")?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-28T14:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn says_spans_in_human_units() {
        assert_eq!(span(5), "5 s");
        assert_eq!(span(60), "1 min");
        assert_eq!(span(3599), "59 min");
        assert_eq!(span(3900), "1 h 05 min");
        assert_eq!(span(90000), "1 d 1 h");
    }

    #[test]
    fn shortens_on_one_line() {
        assert_eq!(short("a  b\nc", 10), "a b c");
        assert_eq!(short("abcdefghij", 5), "abcd…");
    }

    fn item(state: &str) -> Value {
        json!({"id": "i1", "title": "Build it", "state": state, "attempt": 1, "own_spend_nano": "0",
               "station_id": "s1", "depth": 1,
               "state_changed_at": "2026-11-28T13:00:00Z", "created_at": "2026-11-28T12:00:00Z",
               "blockers": []})
    }

    fn blocker(reason: &str, raised_at: &str) -> Value {
        json!({"id": "blk_01jd0000000000000000000000", "item_id": "i1", "reason": reason,
               "detail": "setup failed", "raised_by": "runtime", "raised_at": raised_at,
               "cleared_at": null})
    }

    #[test]
    fn a_healthy_item_has_no_trouble() {
        assert!(trouble_of(&item("in_work"), "builder", now()).is_empty());
    }

    #[test]
    fn lists_open_blockers_oldest_first() {
        let mut i = item("in_work");
        let mut cleared = blocker("not_responding", "2026-11-28T11:00:00Z");
        cleared["cleared_at"] = json!("2026-11-28T11:30:00Z");
        i["blockers"] = json!([
            blocker("gave_up", "2026-11-28T13:00:00Z"),
            blocker("crashes", "2026-11-28T12:00:00Z"),
            cleared
        ]);
        let t = trouble_of(&i, "builder", now());
        assert_eq!(t.len(), 2, "{t:?}");
        assert_eq!(
            t[0].what,
            "blocked: its runner kept crashing (setup failed), since 2 h 00 min ago"
        );
        assert!(t[1].what.starts_with("blocked: its agent gave up"), "{t:?}");
    }

    #[test]
    fn an_ended_item_has_no_trouble() {
        let mut i = item("accepted");
        i["blockers"] = json!([blocker("gave_up", "2026-11-28T13:00:00Z")]);
        assert!(trouble_of(&i, "builder", now()).is_empty());
    }

    fn said(kind: &str, detail: Value) -> String {
        sentence_of(json!({"kind": kind, "detail": detail}))
    }

    fn sentence_of(mut event: Value) -> String {
        event["work_item_id"] = json!("i1");
        event["actor"] = json!({"kind": "user", "id": "u1"});
        sentence(
            &event,
            &HashMap::from([("i1".to_owned(), "Build it".to_owned())]),
            &HashMap::new(),
            &HashMap::from([("u1".to_owned(), "Ada".to_owned())]),
        )
    }

    #[test]
    fn knows_every_history_kind() {
        for kind in [
            "submitted",
            "created",
            "committed",
            "pushed_back",
            "amended",
            "returned",
            "accepted",
            "rejected",
            "cancelled",
            "paused",
            "resumed",
            "budget_changed",
            "ask_asked",
            "ask_answered",
            "ask_closed",
            "blocker_raised",
            "blocker_cleared",
            "repository_created",
        ] {
            let said = said(kind, json!({}));
            assert_ne!(said, format!("Ada: {kind}"));
        }
    }

    #[test]
    fn names_a_history_kind_it_does_not_know() {
        assert_eq!(said("moved_to_mars", json!({})), "Ada: moved_to_mars");
    }

    #[test]
    fn says_what_happened_to_a_blocker() {
        assert_eq!(
            said(
                "blocker_raised",
                json!({"reason": "gave_up", "detail": "setup failed (exit 17)"})
            ),
            "“Build it” was blocked: its agent gave up · setup failed (exit 17)"
        );
        assert_eq!(
            said("blocker_cleared", json!({})),
            "Ada cleared the Blocker on “Build it”."
        );
        assert_eq!(
            sentence_of(json!({"kind": "blocker_cleared", "reason": "Fixed the image."})),
            "Ada cleared the Blocker on “Build it”: Fixed the image."
        );
    }

    #[test]
    fn says_what_else_happened() {
        assert_eq!(
            said("ask_closed", json!({"reason": "cancelled"})),
            "An Ask about “Build it” was closed: the item was cancelled."
        );
        assert_eq!(
            said("repository_created", json!({"name": "site"})),
            "Ada created the repository site for “Build it”."
        );
    }
}
