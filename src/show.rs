//! `matara wo show` and `matara wo list`: a Work Order at a glance, in plain words. Everything shown is read
//! from Matara's API, including open Asks, waiting ApprovalRequests and History. The watch view draws again
//! at each poll.

use std::{
    collections::HashMap,
    fmt::Write as _,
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
    work_order::{ApprovalRequest, open_asks, order, root_events, waiting_approvals},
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

fn visible_hold(state: &str, item_or_order: &Value) -> bool {
    matches!(state, "in_handoff" | "in_work") && item_or_order["held_kind"].is_string()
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
    pub asks_for_caller: Vec<Value>,
    pub approvals: Vec<ApprovalRequest>,
    /// The latest events that matter, newest first.
    pub events: Vec<Value>,
    pub pushed_back: Option<Value>,
}

/// Reads the Work Order, tree, Asks and recent History. Revision metadata is fetched once.
pub fn fetch(client: &Client, id: &str, fixed: &mut Option<Fixed>) -> Result<Snapshot, Error> {
    let wo = order(client, id)?;
    let path = format!("/orders/{}", encode(id));
    let root = text(&wo, "root_item_id");
    let items = tree_order(client.list(&format!("{path}/items"))?, &root);
    let fixed = fixed
        .get_or_insert_with(|| revision_metadata(client, &wo))
        .clone();
    let asks = open_asks(client, id, false)?;
    let asks_for_caller = open_asks(client, id, true)?;
    let approvals = waiting_approvals(client, id)?;
    let response = client.get(&format!("{path}/history?order=desc&limit={RECENT_READ}"))?;
    let events = response["data"].as_array().cloned().unwrap_or_default();
    let pushed_back = if wo["state"] == "pushed_back" {
        root_events(client, id, &root, "pushed_back")?.pop()
    } else {
        None
    };
    Ok(Snapshot {
        wo,
        items,
        fixed,
        asks,
        asks_for_caller,
        approvals,
        events,
        pushed_back,
    })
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
    pub needs_you: Vec<Need>,
    pub trouble: Vec<Trouble>,
    pub recent: Vec<Recent>,
    /// True when the Work Order has ended or waits for the user: `--watch` stops.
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
    pub activity: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Need {
    pub kind: String,
    pub what: String,
    pub text: Option<String>,
    pub command: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Trouble {
    pub item: String,
    pub station: String,
    pub what: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup_output: Option<String>,
    #[serde(skip_serializing)]
    retry_item_id: Option<String>,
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
        ("pushed_back", true) => ("↩", "pushed back, needs your reply"),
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

/// Whether `item`'s session report belongs to the run the infrastructure reports: an older one is a late report of
/// an earlier start and says nothing about now.
fn current_session(item: &Value) -> Option<&Value> {
    let s = item.get("session").filter(|s| s.is_object())?;
    let a = item.get("actual").filter(|a| a.is_object())?;
    (s["run"] == a["run"]).then_some(s)
}

/// What the agent last reported. A report is only repeated when it changes, so its age is how long the agent has
/// been in that status, not a sign of silence.
fn session_words(item: &Value, now: DateTime<Utc>) -> Option<String> {
    let should_run = text(&item["wanted"], "value") == "running";
    if item.get("actual").is_none_or(Value::is_null) {
        return should_run.then(|| "starting: no runner has reported yet".to_owned());
    }
    let s = current_session(item)?;
    let for_ = secs(when(s, "since"), now)
        .map(|n| format!("for {}", span(n)))
        .unwrap_or_default();
    let reason = text(s, "reason");
    let reason = if reason.is_empty() {
        String::new()
    } else {
        format!(": {}", short(&printable(&reason), 80))
    };
    Some(match text(s, "status").as_str() {
        "working" => match s["turn"].as_i64() {
            Some(t) => format!("agent is working, turn {t}, {for_} so far"),
            None => format!("agent is working, {for_} so far"),
        },
        "idle" => format!("agent is between turns {for_}"),
        "waiting" if s["waiting_for"] == "approval" => return None,
        "waiting" => format!(
            "agent is waiting for {} {for_}",
            printable(&text(s, "waiting_for"))
        ),
        "retrying" => format!(
            "agent hit an error and is retrying ({} of {}){reason}",
            s["retry"].as_i64().unwrap_or(0),
            s["retries"].as_i64().unwrap_or(0)
        ),
        "gave_up" => format!("agent gave up{reason}"),
        other => format!("agent: {}", printable(other)),
    })
}

/// What Matara has recorded as wrong with an item: it is held, its runner crashed, or its runner waits for
/// something. Nothing is judged here from ages or thresholds.
fn trouble_of(item: &Value, station: &str, root: bool, now: DateTime<Utc>) -> Vec<Trouble> {
    let state = text(item, "state");
    if matches!(state.as_str(), "accepted" | "cancelled") {
        return vec![];
    }
    let mut out = Vec::new();
    let mut record = |what, setup_output, retry_item_id| {
        out.push(Trouble {
            item: shown(item, "title"),
            station: station.to_owned(),
            what,
            setup_output,
            retry_item_id,
        });
    };
    let since = |v: &Value| {
        secs(when(v, "since"), now)
            .map(|n| format!(", since {} ago", span(n)))
            .unwrap_or_default()
    };
    let wanted = &item["wanted"];
    let reason = wanted["reason"].as_str().unwrap_or_default();
    let why = match reason {
        "held_gave_up" => Some("its agent gave up"),
        "held_crashes" => Some("its runner kept crashing"),
        "held_image_incompatible" => Some("its Station image is incompatible"),
        _ => None,
    };
    if let Some(why) = why {
        let clears = if root {
            "An explicit retry, amend, reject or cancel clears the hold; this CLI has `matara wo amend` (for a push back), `matara wo reject` (for a delivery) and `matara wo cancel`"
        } else {
            "An explicit retry, amend, reject or cancel by the Station that ordered it clears the hold; the Floor Manager does that, or the API"
        };
        let setup_output = item["setup_output"]
            .as_str()
            .filter(|tail| !tail.is_empty())
            .map(str::to_owned);
        let retry_item_id = (reason == "held_image_incompatible")
            .then(|| shown(item, "id"))
            .filter(|id| !id.is_empty());
        record(
            format!(
                "held, nobody runs it: {why} ({}){}. {clears}.",
                short(&shown(wanted, "detail"), 160),
                since(wanted)
            ),
            setup_output,
            retry_item_id,
        );
    }
    if let Some(a) = item.get("actual").filter(|a| a.is_object()) {
        let reason = shown(a, "reason");
        let reason = if reason.is_empty() {
            String::new()
        } else {
            format!(": {}", short(&reason, 160))
        };
        match text(a, "value").as_str() {
            "crashed" => record(
                format!(
                    "its runner crashed ({} in a row){reason}{}",
                    a["crashes"].as_i64().unwrap_or(0),
                    since(a)
                ),
                None,
                None,
            ),
            "waiting" => record(
                format!(
                    "its runner is waiting for {}{reason}{}",
                    shown(a, "waiting_for"),
                    since(a)
                ),
                None,
                None,
            ),
            _ => {}
        }
    }
    if item["not_responding"].is_object() {
        record(
            format!(
                "its runner is not responding{}",
                since(&item["not_responding"])
            ),
            None,
            None,
        );
    }
    out
}

fn sentence(
    e: &Value,
    titles: &HashMap<String, String>,
    stations: &HashMap<String, String>,
) -> String {
    let actor = {
        let a = shown(&e["actor"], "name");
        if a.is_empty() {
            "Someone".to_owned()
        } else {
            a
        }
    };
    let item = titles
        .get(&text(e, "work_item_id"))
        .map(|t| format!("“{}”", short(t, 50)))
        .unwrap_or_else(|| "an item".to_owned());
    let d = &e["detail"];
    let first = |k: &str| short(&printable(&text(d, k)), 110);
    let target = stations
        .get(&text(e, "target_station_id"))
        .cloned()
        .unwrap_or_default();
    let approval = |verb: &str, outcome: &str| {
        let mut sentence = format!("{actor} {verb} {item}");
        for detail in [first("tool_name").as_str(), outcome] {
            if !detail.is_empty() {
                sentence.push_str(" · ");
                sentence.push_str(detail);
            }
        }
        sentence.push('.');
        sentence
    };
    match text(e, "kind").as_str() {
        "submitted" => format!("{actor} submitted the Work Order."),
        "created" if !target.is_empty() => format!("{actor} handed {item} to {target}."),
        "created" => format!("{actor} created {item}."),
        "committed" => format!("{actor} took on {item}."),
        "pushed_back" => format!("{actor} pushed back {item}: {}", first("reasons")),
        "amended" => format!("{actor} answered the push back on {item}."),
        "returned" => format!("{actor} returned {item}."),
        "accepted" => format!("{actor} accepted {item}."),
        "rejected" => format!("{actor} sent {item} back: {}", first("reason")),
        "paused" => format!("{item} was paused: the budget ran out."),
        "resumed" => format!("{item} was resumed."),
        "cancelled" => format!("{actor} cancelled {item}."),
        "ask_asked" => format!("{actor} made an Ask about {item}: {}", first("text")),
        "ask_answered" => format!("{actor} answered an Ask: {}", first("answer")),
        "ask_closed" => match first("reason") {
            reason if reason.is_empty() => format!("An Ask about {item} was closed."),
            reason => format!("An Ask about {item} was closed: the item was {reason}."),
        },
        "blocker_raised" => {
            let why = match text(d, "reason").as_str() {
                "gave_up" => "its agent gave up".to_owned(),
                "crashes" => "its runner kept crashing".to_owned(),
                "not_responding" => "its runner stopped responding".to_owned(),
                "image_incompatible" => "its Station image is incompatible".to_owned(),
                _ => first("reason"),
            };
            match first("detail") {
                detail if detail.is_empty() => format!("{item} was blocked: {why}."),
                detail => format!("{item} was blocked: {why} · {detail}"),
            }
        }
        "blocker_cleared" => match first("reason") {
            reason if reason.is_empty() => format!("{actor} cleared the Blocker on {item}."),
            reason => format!("{actor} cleared the Blocker on {item}: {reason}"),
        },
        "approval_request_raised" => approval("requested approval for", ""),
        "approval_request_answered" => {
            let action = shown(d, "action");
            let label = match action.as_str() {
                "allow_once" => "Allow once",
                "allow_for_work_item" => "Allow for this Work Item",
                "reject" => "Reject",
                _ => &action,
            };
            approval("answered an approval request for", label)
        }
        "approval_request_closed" => approval(
            "closed an approval request for",
            &shown(d, "close_reason").replace('_', " "),
        ),
        "approval_untranslatable" => approval("made an untranslatable approval request for", ""),
        "budget_changed" => format!("{actor} changed the budget of {item}."),
        "profile_changed" => match first("profile") {
            profile if profile.is_empty() => format!("{actor} changed the Profile of {item}."),
            profile => format!("{actor} changed the Profile of {item} to {profile}."),
        },
        "repository_created" => {
            format!(
                "{actor} created the repository {} for {item}.",
                first("name")
            )
        }
        other => format!("{actor}: {}", printable(other)),
    }
}

pub(crate) fn approval_wait_status(state: &str, status: String, waiting: bool) -> String {
    match (waiting, state) {
        (false, _) | (_, "accepted" | "cancelled") => status,
        (true, "in_handoff" | "in_work") => "waiting for an approval".to_owned(),
        (true, _) => format!("{status} · waiting for an approval"),
    }
}

pub fn approval_heading(approval: &ApprovalRequest) -> String {
    format!(
        "ApprovalRequest {} · {} · {}",
        printable(&approval.id),
        printable(&approval.station_name),
        printable(&approval.tool_name),
    )
}

pub fn approval_details(approval: &ApprovalRequest) -> String {
    let mut details = printable(&approval.title);
    if let Some(reason) = &approval.reason {
        details.push_str(&format!("\nReason: {}", printable(reason)));
    }
    let mut arguments = String::new();
    for c in format!("{:#}", approval.arguments).chars() {
        if c.is_control() && c != '\n' {
            let _ = write!(arguments, "\\u{:04x}", u32::from(c));
        } else {
            arguments.push(c);
        }
    }
    details.push_str(&format!(
        "\nArguments:\n{}\nOffered actions: {}",
        indent_block(&arguments, "  "),
        printable(&approval.offered_actions.join(", ")),
    ));
    details
}

/// What a snapshot means, at `now`.
pub fn analyze(s: &Snapshot, now: DateTime<Utc>) -> Report {
    let wo = &s.wo;
    let id = text(wo, "id");
    let root = s.items.first().unwrap_or(&Value::Null);
    let state = text(wo, "state");
    let only_item_held = s.items.len() == 1 && visible_hold(&state, root);
    let budget = nano(wo, "budget_nano");
    let spent = nano(wo, "spent_nano");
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

    let mut needs = Vec::new();
    for q in &s.asks_for_caller {
        let station = name_of(&text(q, "asking_station_id"));
        let waits = if q["wait"].as_bool().unwrap_or_default() {
            " and waits for the answer"
        } else {
            ""
        };
        needs.push(Need {
            kind: "ask".to_owned(),
            what: format!("{station} asks{waits}"),
            text: Some(shown(q, "text")),
            command: Some(format!("matara wo resume {id}")),
        });
    }
    for approval in &s.approvals {
        needs.push(Need {
            kind: "approval_request".to_owned(),
            what: approval_heading(approval),
            text: Some(approval_details(approval)),
            command: Some(format!(
                "matara wo answer-approval {} ACTION",
                printable(&approval.id)
            )),
        });
    }
    match state.as_str() {
        "in_review" => needs.push(Need {
            kind: "review".to_owned(),
            what: "The Floor returned the Work Order for your review".to_owned(),
            text: Some(short(&shown(root, "result"), 400)).filter(|t| !t.is_empty()),
            command: Some(format!(
                "matara wo download {id}, then matara wo accept {id} or matara wo reject {id} --reason-file FILE"
            )),
        }),
        "pushed_back" => {
            let d = s.pushed_back.as_ref().map(|e| &e["detail"]);
            let round = d
                .and_then(|d| d["round"].as_i64())
                .or(root["push_back_count"].as_i64());
            needs.push(Need {
                kind: "push_back".to_owned(),
                what: format!(
                    "The Floor pushed the request back{}",
                    match (round, d.and_then(|d| d["rounds"].as_i64())) {
                        (Some(r), Some(n)) => format!(" (push back {r} of {n})"),
                        _ => String::new(),
                    }
                ),
                text: d.map(|d| printable(&text(d, "reasons"))),
                command: Some(format!("matara wo amend {id} --reply-file FILE")),
            });
        }
        _ => {}
    }

    let mut trouble = Vec::new();
    let mut items = Vec::new();
    for (n, i) in s.items.iter().enumerate() {
        let root = n == 0;
        let (mark, plain) = state_words(i, root);
        let st = text(i, "state");
        let since_at = when(i, "state_changed_at");
        let final_ = matches!(st.as_str(), "accepted" | "cancelled");
        let station = name_of(&text(i, "station_id"));
        let found = trouble_of(i, &station, root, now);
        let has_trouble = !found.is_empty();
        trouble.extend(found);
        let attempt = i["attempt"].as_i64().unwrap_or(1);
        let activity = if final_ || only_item_held {
            None
        } else if i["approval_waiting"] != true && matches!(st.as_str(), "in_handoff" | "in_work") {
            session_words(i, now)
        } else {
            None
        };
        items.push(Line {
            id: text(i, "id"),
            depth: i["depth"].as_i64().unwrap_or(0),
            station,
            title: shown(i, "title"),
            state: st.clone(),
            status: approval_wait_status(
                &st,
                if only_item_held { "held" } else { plain }.to_owned(),
                i["approval_waiting"] == true,
            ),
            mark: if only_item_held || has_trouble && !final_ {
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
            activity,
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
            sentence: sentence(e, &titles, &s.fixed.stations),
        })
        .collect();

    if state == "paused" {
        needs.push(Need {
            kind: "budget".to_owned(),
            what: "The Work Order is paused because its budget ran out".to_owned(),
            text: None,
            command: None,
        });
    }
    if root["held_kind"].is_string() && !matches!(state.as_str(), "accepted" | "cancelled") {
        needs.push(Need {
            kind: "hold".to_owned(),
            what: "The Work Order is on hold".to_owned(),
            text: None,
            command: Some(format!("matara wo cancel {id}")),
        });
    }
    let waiting_ask = s.asks.iter().any(|q| q["wait"].as_bool().unwrap_or(false));
    let approval_waiting = wo["approval_waiting"] == true;
    let status = match state.as_str() {
        "accepted" => "accepted: done".to_owned(),
        "cancelled" => "cancelled".to_owned(),
        _ if only_item_held => "held".to_owned(),
        _ if waiting_ask && !approval_waiting => "waiting for an answer".to_owned(),
        "in_handoff" => "the Floor is reading the request".to_owned(),
        "in_work" if !s.asks.is_empty() => "being worked on with an open Ask".to_owned(),
        "in_work" => "being worked on".to_owned(),
        "in_review" => "returned for your review".to_owned(),
        "pushed_back" => "pushed back, needs your reply".to_owned(),
        "paused" => "paused: the budget ran out".to_owned(),
        other => printable(other),
    };
    let status = approval_wait_status(&state, status, approval_waiting);
    let submitted = when(wo, "created_at");
    Report {
        id,
        title: shown(wo, "title"),
        settled: matches!(state.as_str(), "accepted" | "cancelled") || !needs.is_empty(),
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
        needs_you: needs,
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
        if let Some(a) = &i.activity {
            o.push_str(&format!("  {pad}    {a}\n"));
        }
    }

    o.push_str("\nNeeds you\n");
    if r.needs_you.is_empty() {
        o.push_str("  Nothing; the Floor is not waiting for you.\n");
    }
    for n in &r.needs_you {
        o.push_str(&format!("  {}\n", n.what));
        if let Some(t) = &n.text {
            o.push_str(&format!("{}\n", indent_block(t, "    ")));
        }
        if let Some(c) = &n.command {
            o.push_str(&format!("    Run: {c}\n"));
        }
    }

    o.push_str("\nTrouble\n");
    if r.trouble.is_empty() {
        o.push_str("  None recorded: nothing is held, crashed or waiting.\n");
    }
    for t in &r.trouble {
        let who = if t.station.is_empty() {
            String::new()
        } else {
            format!("{}, ", t.station)
        };
        o.push_str(&format!("  ! {who}“{}”: {}\n", short(&t.item, 40), t.what));
        if let Some(id) = &t.retry_item_id {
            let _ = writeln!(
                o,
                "    After fixing the image, run:\n    matara wo retry {id}"
            );
        }
        if let Some(tail) = &t.setup_output {
            o.push_str("    Setup output:\n");
            let _ = writeln!(o, "{}", indent_block(&printable(tail), "    "));
        }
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
                            "Stopped watching: the Work Order ended or is waiting for you."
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
        "held" => "held",
        "in_work" => "working",
        "in_review" => "needs your review",
        "pushed_back" => "needs your reply",
        "paused" => "paused",
        "accepted" => "done",
        "cancelled" => "cancelled",
        _ => "unknown",
    }
}

fn list_state(order: &Value) -> Option<&str> {
    let state = order["state"].as_str()?;
    if visible_hold(state, order) {
        Some("held")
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
                    json!({
                        "id": w["id"], "title": w["title"], "state": list_state(w),
                        "budget_nano": w["budget_nano"], "spent_nano": w["spent_nano"],
                        "created_at": w["created_at"], "floor_id": w["floor_id"],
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
                let age = secs(when(w, "created_at"), now)
                    .map(|n| format!("{} ago", span(n)))
                    .unwrap_or_default();
                emit(&format!(
                    "{:<17}  {:>8} of {:<8}  {:<15}  {}  {}\n",
                    list_words(list_state(w).unwrap_or_default()),
                    money::dollars_and_cents(nano(w, "spent_nano")),
                    money::dollars_and_cents(nano(w, "budget_nano")),
                    age,
                    short(&shown(w, "title"), 60),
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
               "wanted": {"value": "running", "reason": null, "detail": null, "since": "2026-11-28T13:00:00Z"},
               "actual": {"value": "running", "since": "2026-11-28T13:00:01Z", "crashes": 0},
               "session": {"status": "working", "turn": 2, "since": "2026-11-28T13:59:00Z"}})
    }

    #[test]
    fn a_healthy_item_has_no_trouble() {
        assert!(trouble_of(&item("in_work"), "builder", false, now()).is_empty());
    }

    #[test]
    fn finds_what_is_wrong() {
        let mut i = item("in_work");
        i["wanted"] = json!({"value": "idle", "reason": "held_crashes", "detail": "crashed 3 times in a row: image missing", "since": "2026-11-28T13:00:00Z"});
        i["actual"] = json!({"value": "waiting", "waiting_for": "image", "reason": "pull failed", "since": "2026-11-28T13:50:00Z", "crashes": 0});
        let t = trouble_of(&i, "builder", false, now());
        assert!(
            t[0].what.starts_with("held, nobody runs it") && t[0].what.contains("image missing"),
            "{t:?}"
        );

        let mut i = item("in_work");
        i["actual"] = json!({"value": "waiting", "waiting_for": "image", "reason": "pull failed", "since": "2026-11-28T13:50:00Z", "crashes": 0});
        let t = trouble_of(&i, "builder", false, now());
        assert_eq!(t.len(), 1);
        assert!(
            t[0].what
                .contains("waiting for image: pull failed, since 10 min ago"),
            "{t:?}"
        );

        let mut i = item("in_work");
        i["session"]["since"] = json!("2026-11-28T13:00:00Z");
        let t = trouble_of(&i, "builder", false, now());
        assert!(t.is_empty(), "a long quiet turn is not trouble: {t:?}");

        assert!(trouble_of(&item("accepted"), "builder", false, now()).is_empty());
    }

    fn said(kind: &str, detail: Value) -> String {
        let event =
            json!({"kind": kind, "work_item_id": "i1", "actor": {"name": "Ada"}, "detail": detail});
        sentence(
            &event,
            &HashMap::from([("i1".to_owned(), "Build it".to_owned())]),
            &HashMap::new(),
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
            "profile_changed",
            "ask_asked",
            "ask_answered",
            "ask_closed",
            "blocker_raised",
            "blocker_cleared",
            "repository_created",
            "approval_request_raised",
            "approval_request_answered",
            "approval_request_closed",
            "approval_untranslatable",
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
            said("blocker_cleared", json!({"reason": "Fixed the image."})),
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
            said("profile_changed", json!({"profile": "large"})),
            "Ada changed the Profile of “Build it” to large."
        );
        assert_eq!(
            said("repository_created", json!({"name": "site"})),
            "Ada created the repository site for “Build it”."
        );
        assert_eq!(
            said(
                "approval_untranslatable",
                json!({"tool_name": "write_file"})
            ),
            "Ada made an untranslatable approval request for “Build it” · write_file."
        );
    }

    #[test]
    fn describes_the_agent() {
        let s = session_words(&item("in_work"), now()).unwrap();
        assert_eq!(s, "agent is working, turn 2, for 1 min so far");
    }
}
