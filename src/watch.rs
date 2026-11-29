//! The live view of a Work Order: its State, its spend, and the open Questions to its customer, kept current from
//! Matara's History stream, with answers typed in the terminal. It draws plain text on stderr, again only when
//! something changed, so it works in any terminal and in a log.

use std::{
    io::{BufRead, BufReader},
    sync::{
        Arc,
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use reqwest::Method;
use serde_json::{Value, json};

use crate::{
    api::{Client, Error, Payload},
    money,
    term::printable,
};

/// How often the view is read again when the stream brings nothing: a backstop for events the token may not
/// see (a child item's spend) and for a stream that died without closing.
const REFRESH: Duration = Duration::from_secs(30);
const FIRST_PAUSE: Duration = Duration::from_millis(500);
const LONGEST_PAUSE: Duration = Duration::from_secs(15);
/// The view is read at most this often, however many events arrive.
const FETCH_GAP: Duration = Duration::from_secs(1);
/// A stream open this long counts as healthy even if no event came, as heartbeats came.
const HEALTHY_STREAM: Duration = Duration::from_secs(20);
/// Failed streams in a row before the view says the connection is lost.
const TELL_AFTER: usize = 3;
/// A stream that brings no frame, not even a heartbeat (at most every 30 s), for this long is lost.
pub const STREAM_SILENCE: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub id: String,
    pub text: String,
    pub asked_by: String,
    pub wait: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Returned {
    pub result: String,
    /// `(label, where to get it)`.
    pub deliveries: Vec<(String, String)>,
}

/// The Floor's latest push back of the Work Order's own item.
#[derive(Debug, Clone, PartialEq)]
pub struct PushedBack {
    pub reasons: String,
    /// The push back's round, and how many the Floor allows before the supplier must commit.
    pub round: Option<i64>,
    pub rounds: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub id: String,
    pub title: String,
    pub state: String,
    pub budget_nano: i64,
    pub spent_nano: i64,
    pub questions: Vec<Question>,
    pub returned: Option<Returned>,
    pub pushed_back: Option<PushedBack>,
}

impl View {
    fn ended(&self) -> bool {
        matches!(self.state.as_str(), "accepted" | "cancelled")
    }
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_owned()
}

/// A string from Matara that is shown, never used: made printable.
fn shown(v: &Value, k: &str) -> String {
    printable(&text(v, k))
}

fn nano(v: &Value, k: &str) -> i64 {
    match v.get(k) {
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        Some(n) => n.as_i64().unwrap_or(0),
        None => 0,
    }
}

/// The view as Matara has it now.
pub fn fetch(client: &Client, id: &str) -> Result<View, Error> {
    let wo = client.get(&format!("/work_orders/{id}"))?;
    let questions = client
        .list(&format!("/work_items/{id}/questions?state=open"))?
        .into_iter()
        // A Question on the Work Order's own item is asked of its customer, unless a Station asks it.
        .filter(|q| q["asked_to"]["kind"] != "station")
        .map(|q| Question {
            id: text(&q, "id"),
            text: shown(&q, "text"),
            asked_by: shown(&q["asked_by"], "name"),
            wait: q["wait"].as_bool().unwrap_or(false),
        })
        .collect();
    let state = shown(&wo, "state");
    let returned = if state == "in_review" {
        Some(returned(client, id, &wo)?)
    } else {
        None
    };
    let pushed_back = if state == "pushed_back" {
        Some(pushed_back(client, id, &wo)?)
    } else {
        None
    };
    Ok(View {
        id: id.to_owned(),
        title: shown(&wo, "title"),
        state,
        budget_nano: nano(&wo, "budget_nano"),
        spent_nano: nano(&wo, "spent_nano"),
        questions,
        returned,
        pushed_back,
    })
}

/// The latest `pushed_back` event of the Work Order's own item: its History lists child items' push backs too.
/// Without one the reasons are empty and the round is the Work Order's own count.
pub fn pushed_back(client: &Client, id: &str, wo: &Value) -> Result<PushedBack, Error> {
    let events = client.list(&format!("/work_orders/{id}/history?kind=pushed_back"))?;
    let last = events.iter().rev().find(|e| text(e, "work_item_id") == id);
    let round = last
        .and_then(|e| e["detail"]["round"].as_i64())
        .or_else(|| wo["push_back_round"].as_i64());
    Ok(PushedBack {
        reasons: last
            .map(|e| printable(&text(&e["detail"], "reasons")))
            .unwrap_or_default(),
        round,
        rounds: wo["handoff_rounds"].as_i64(),
    })
}

/// The last return of the Work Order's own item. Its History lists the returns of child items too, so only
/// events of the Work Order's own id count.
fn returned(client: &Client, id: &str, wo: &Value) -> Result<Returned, Error> {
    let events = client.list(&format!("/work_orders/{id}/history?kind=returned"))?;
    let last = events.iter().rev().find(|e| text(e, "work_item_id") == id);
    let floor = text(wo, "floor_id");
    let deliveries = last
        .and_then(|e| e["detail"]["attachments"].as_array())
        .map(|atts| {
            atts.iter()
                .map(|a| {
                    let place = match a["file"]["sha256"].as_str() {
                        Some(sha) => {
                            format!("{}/floors/{floor}/files/{sha}/content", client.base())
                        }
                        None => text(a, "url"),
                    };
                    (shown(a, "label"), printable(&place))
                })
                .collect()
        })
        .unwrap_or_default();
    let result = text(wo, "result");
    let result = printable(&if result.is_empty() {
        last.map(|e| text(&e["detail"], "result"))
            .unwrap_or_default()
    } else {
        result
    });
    Ok(Returned { result, deliveries })
}

fn indent(s: &str, by: &str) -> String {
    s.lines()
        .map(|l| format!("{by}{l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The view as text; `can_answer` adds how to answer.
pub fn render(v: &View, can_answer: bool) -> String {
    let mut s = format!("\n== Work Order: {} ==\n", v.title);
    s.push_str(&format!("State     {}\n", v.state.replace('_', " ")));
    s.push_str(&format!(
        "Spent     {} of {}\n",
        money::dollars_and_cents(v.spent_nano),
        money::dollars_and_cents(v.budget_nano)
    ));
    s.push_str(&format!("Id        {}\n", printable(&v.id)));
    if v.state == "pushed_back" {
        let id = printable(&v.id);
        let round = match v
            .pushed_back
            .as_ref()
            .and_then(|p| p.round.map(|r| (r, p.rounds)))
        {
            Some((r, Some(of))) => format!(" (push back {r} of {of})"),
            Some((r, None)) => format!(" (push back {r})"),
            None => String::new(),
        };
        s.push_str(&format!(
            "\nThe Floor pushed it back{round}: it waits for you to amend it.\n"
        ));
        match v.pushed_back.as_ref().map(|p| p.reasons.trim_end()) {
            Some(r) if !r.is_empty() => {
                s.push_str(&format!("Its reasons:\n{}\n", indent(r, "  ")));
            }
            _ => s.push_str("Matara's History holds no reasons for it.\n"),
        }
        s.push_str(&format!(
            "To answer it, and send it back to the Floor:\n  matara wo amend {id} --reply \"<your answer>\"\n  (--reply-file <file> for a long answer; --title and --request-file change the Work Order itself)\n"
        ));
    }
    if let Some(r) = &v.returned {
        s.push_str("\nReturned for review.\n");
        if !r.result.is_empty() {
            s.push_str(&format!("{}\n", indent(&r.result, "  ")));
        }
        if !r.deliveries.is_empty() {
            s.push_str("Delivery:\n");
            for (label, place) in &r.deliveries {
                s.push_str(&format!("  {label}  {place}\n"));
            }
        }
        s.push_str(&format!(
            "To judge it:\n  matara wo download {id}\n  matara wo accept {id}\n  matara wo reject {id} --reason-file <file>\n",
            id = printable(&v.id)
        ));
    }
    if v.questions.is_empty() {
        s.push_str("\nNo open Questions.\n");
    } else {
        s.push_str(&format!("\nOpen Questions ({}):\n", v.questions.len()));
        for (n, q) in v.questions.iter().enumerate() {
            let waits = if q.wait {
                ", and waits for the answer"
            } else {
                ""
            };
            s.push_str(&format!("[{}] {} asks{waits}:\n", n + 1, q.asked_by));
            s.push_str(&format!("{}\n", indent(&q.text, "    ")));
        }
        if can_answer {
            s.push_str("Type a Question's number and Enter to answer it.\n");
        }
    }
    s.push_str("Ctrl-C detaches; the Work Order goes on.\n");
    s
}

enum Msg {
    /// A History event arrived.
    Event,
    /// The stream was lost; it is being opened again.
    Down(String),
    /// The stream is open again after being lost.
    Up,
    Fatal(String),
    Line(String),
    Eof,
    Interrupt,
}

/// The seq of the Work Order's latest event the token may see; also tells a Work Order it cannot see.
fn last_seq(client: &Client, id: &str) -> Result<i64, String> {
    let v = client
        .get(&format!(
            "/work_orders/{id}/history?before_seq={}&limit=1",
            i64::MAX
        ))
        .map_err(|e| match e {
            Error::Refused(p) if p.status == 404 => {
                format!("no Work Order {id} that this token may see")
            }
            e => e.to_string(),
        })?;
    Ok(v["data"][0]["seq"].as_i64().unwrap_or(0))
}

/// Follows the History stream from `cursor`, reconnecting with growing pauses, and wakes the view on each event.
/// The pause starts again from the shortest only after a stream brought an event or closed in order, and is never
/// shorter than the `retry:` the server asked for, so a sick server is not hammered.
fn follow(client: Arc<Client>, id: String, mut cursor: i64, tx: Sender<Msg>) {
    let path = format!("/work_orders/{id}/history/stream");
    let mut pause = FIRST_PAUSE;
    let mut retry = Duration::ZERO;
    let mut down = false;
    // Streams in a row that ended without an event and before `HEALTHY_STREAM`. A stream that ends now and then
    // is reopened without a word; only repeated failures are told.
    let mut failures = 0usize;
    loop {
        let opened = Instant::now();
        let why = match client.stream(&path, cursor, STREAM_SILENCE) {
            Ok(resp) => {
                let ended = read_events(
                    BufReader::new(resp),
                    &mut cursor,
                    &mut retry,
                    &mut down,
                    &tx,
                );
                if matches!(&ended, Ended::Lost(_, true)) || opened.elapsed() >= HEALTHY_STREAM {
                    failures = 0;
                }
                match ended {
                    Ended::Gone => return,
                    Ended::Closing(reason) if reason.starts_with("token") => {
                        let _ = tx.send(Msg::Fatal(format!(
                            "Matara closed the History stream: {}; check the token",
                            printable(&reason)
                        )));
                        return;
                    }
                    Ended::Closing(reason) => {
                        pause = FIRST_PAUSE;
                        format!("Matara closed it: {}", printable(&reason))
                    }
                    Ended::Lost(e, events) => {
                        if events {
                            pause = FIRST_PAUSE;
                        }
                        e
                    }
                }
            }
            Err(Error::Refused(p)) if matches!(p.status, 401 | 403 | 404) => {
                let _ = tx.send(Msg::Fatal(format!(
                    "following the History: {}",
                    p.message()
                )));
                return;
            }
            Err(e) => e.to_string(),
        };
        failures += 1;
        if !down && failures >= TELL_AFTER {
            down = true;
            if tx.send(Msg::Down(why)).is_err() {
                return;
            }
        }
        thread::sleep(pause.max(retry));
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

enum Ended {
    /// The view is gone.
    Gone,
    Closing(String),
    /// The connection ended; whether it brought any History event.
    Lost(String, bool),
}

/// Reads Server-Sent Events until the stream ends, moving `cursor` to each event's seq and `retry` to what the
/// server asks. Heartbeats and `retry:` do not count as events. The first event after the stream was lost
/// (`down`) says it is back.
fn read_events(
    mut r: impl BufRead,
    cursor: &mut i64,
    retry: &mut Duration,
    down: &mut bool,
    tx: &Sender<Msg>,
) -> Ended {
    let (mut event, mut data, mut id) = (String::new(), String::new(), None::<i64>);
    let mut events = false;
    let mut line = String::new();
    loop {
        line.clear();
        match r.read_line(&mut line) {
            Ok(0) => return Ended::Lost("the stream ended".to_owned(), events),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                return Ended::Lost(
                    format!("nothing heard for {} s", STREAM_SILENCE.as_secs()),
                    events,
                );
            }
            Err(e) => return Ended::Lost(e.to_string(), events),
        }
        let l = line.trim_end_matches(['\n', '\r']);
        if l.is_empty() {
            match event.as_str() {
                "history_event" => {
                    let seq = id.or_else(|| {
                        serde_json::from_str::<Value>(&data)
                            .ok()
                            .and_then(|v| v["seq"].as_i64())
                    });
                    if let Some(seq) = seq {
                        *cursor = (*cursor).max(seq);
                    }
                    events = true;
                    if *down {
                        *down = false;
                        if tx.send(Msg::Up).is_err() {
                            return Ended::Gone;
                        }
                    }
                    if tx.send(Msg::Event).is_err() {
                        return Ended::Gone;
                    }
                }
                "closing" => {
                    let reason = serde_json::from_str::<Value>(&data)
                        .ok()
                        .map(|v| text(&v, "reason"))
                        .unwrap_or_default();
                    return Ended::Closing(reason);
                }
                _ => {}
            }
            event.clear();
            data.clear();
            id = None;
            continue;
        }
        if l.starts_with(':') {
            continue;
        }
        let (field, value) = l.split_once(':').unwrap_or((l, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => event = value.to_owned(),
            "data" => {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(value);
            }
            "id" => id = value.parse().ok(),
            "retry" => {
                if let Ok(ms) = value.parse::<u64>() {
                    *retry = Duration::from_millis(ms).min(LONGEST_PAUSE);
                }
            }
            _ => {}
        }
    }
}

/// An answer being typed. A draft whose Question closed meanwhile is `stale`: it is kept, and sends nothing.
struct Draft {
    question: Question,
    number: usize,
    lines: Vec<String>,
    stale: bool,
}

/// Attaches the view to Work Order `id` until it ends (exit 0), or Ctrl-C detaches.
pub fn run(client: Arc<Client>, id: &str) -> Result<(), String> {
    let cursor = last_seq(&client, id)?;
    let mut view = fetch(&client, id).map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel();

    let mut can_answer = true;
    eprint!("{}", render(&view, can_answer));
    if view.ended() {
        return ended(&view);
    }

    let interrupt = tx.clone();
    ctrlc::set_handler(move || {
        let _ = interrupt.send(Msg::Interrupt);
    })
    .map_err(|e| format!("cannot catch Ctrl-C: {e}"))?;
    {
        let (client, id, tx) = (client.clone(), id.to_owned(), tx.clone());
        thread::spawn(move || follow(client, id, cursor, tx));
    }
    thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut line = String::new();
        loop {
            line.clear();
            match stdin.lock().read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = tx.send(Msg::Eof);
                    return;
                }
                Ok(_) => {
                    let l = line.trim_end_matches(['\n', '\r']).to_owned();
                    if tx.send(Msg::Line(l)).is_err() {
                        return;
                    }
                }
            }
        }
    });

    let mut draft: Option<Draft> = None;
    let mut redraw = false;
    let mut due = false;
    let mut last_fetch = Instant::now();
    loop {
        let wait = if due {
            FETCH_GAP.saturating_sub(last_fetch.elapsed())
        } else {
            REFRESH.saturating_sub(last_fetch.elapsed())
        };
        let mut msgs = Vec::new();
        match rx.recv_timeout(wait) {
            Ok(m) => msgs.push(m),
            Err(RecvTimeoutError::Timeout) => due = true,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
        while let Ok(m) = rx.try_recv() {
            msgs.push(m);
        }
        for m in msgs {
            match m {
                Msg::Event => due = true,
                Msg::Up => {
                    eprintln!("Following the Work Order again.");
                    due = true;
                }
                Msg::Down(why) => {
                    eprintln!("Cannot keep a connection to Matara ({why}); still trying.");
                }
                Msg::Fatal(e) => return Err(e),
                Msg::Interrupt => {
                    if let Some(d) = &draft {
                        keep_text(d);
                    }
                    eprintln!(
                        "\nDetached; the Work Order goes on. To attach again: matara wo resume {id}"
                    );
                    return Ok(());
                }
                Msg::Eof => {
                    can_answer = false;
                    if let Some(d) = draft.take() {
                        keep_text(&d);
                        redraw = true;
                    }
                }
                Msg::Line(l) => {
                    if input(&client, &view, &mut draft, &l) {
                        due = true;
                        redraw = true;
                    }
                }
            }
        }
        if due && last_fetch.elapsed() >= FETCH_GAP {
            due = false;
            last_fetch = Instant::now();
            match fetch(&client, id) {
                Ok(v) => {
                    if v != view {
                        view = v;
                        redraw = true;
                    }
                }
                Err(Error::Refused(p)) if matches!(p.status, 401 | 403 | 404) => {
                    return Err(p.message());
                }
                Err(e) => eprintln!("Could not read the Work Order ({e}); trying again."),
            }
        }
        if let Some(d) = &mut draft
            && !d.stale
            && !view.questions.iter().any(|q| q.id == d.question.id)
        {
            d.stale = true;
            eprintln!(
                "\nQuestion {} is no longer open: it was answered elsewhere, or its item ended. What you type now is not sent; a line holding only . leaves the answer, and prints what you typed.",
                d.number
            );
        }
        if redraw && draft.is_none() {
            eprint!("{}", render(&view, can_answer));
            redraw = false;
        }
        if view.ended() {
            if let Some(d) = &draft {
                keep_text(d);
            }
            return ended(&view);
        }
    }
}

/// Prints a draft that was not sent, so its text is not lost.
fn keep_text(d: &Draft) {
    let text = d.lines.join("\n");
    if !text.trim().is_empty() {
        eprintln!(
            "Not sent; your answer to Question {} was:\n{}",
            d.number,
            indent(&text, "    ")
        );
    }
}

fn ended(v: &View) -> Result<(), String> {
    eprintln!("The Work Order was {}.", v.state);
    Ok(())
}

/// Handles a typed line. `true` when an answer was sent, refused or dropped, so the view is read again.
fn input(client: &Client, view: &View, draft: &mut Option<Draft>, line: &str) -> bool {
    let Some(d) = draft else {
        let l = line.trim();
        if l.is_empty() {
            return false;
        }
        let n = view.questions.len();
        match l.parse::<usize>() {
            Ok(k) if (1..=n).contains(&k) => {
                let q = view.questions[k - 1].clone();
                eprintln!(
                    "\nAnswering Question {k}:\n{}\nType the answer. A line holding only . sends it; an empty answer sends nothing.",
                    indent(&q.text, "    ")
                );
                *draft = Some(Draft {
                    question: q,
                    number: k,
                    lines: Vec::new(),
                    stale: false,
                });
            }
            _ if n == 0 => eprintln!("There is no open Question to answer."),
            _ => eprintln!("Type the number of a Question, 1 to {n}."),
        }
        return false;
    };
    if line != "." {
        d.lines.push(line.to_owned());
        return false;
    }
    let Some(d) = draft.take() else {
        return false;
    };
    let answer = d.lines.join("\n");
    if d.stale {
        keep_text(&d);
        return true;
    }
    if answer.trim().is_empty() {
        eprintln!("Nothing was sent.");
        return true;
    }
    let key = uuid::Uuid::new_v4().to_string();
    let path = format!("/questions/{}", d.question.id);
    let body = json!({ "answer": answer });
    match client.write(Method::PATCH, &path, &key, Payload::Json(&body)) {
        Ok(_) => eprintln!("Answer to Question {} sent.", d.number),
        Err(Error::Refused(p)) if p.status == 409 => {
            let first = client.get(&path).ok();
            match first.as_ref().filter(|q| q["state"] == "answered") {
                Some(q) => eprintln!(
                    "Question {} was answered first by {}: {}",
                    d.number,
                    shown(&q["answered_by"], "name"),
                    shown(q, "answer")
                ),
                None => eprintln!("Question {} is closed: its item ended.", d.number),
            }
            keep_text(&d);
        }
        Err(e) => {
            eprintln!("Your answer to Question {} was not sent: {e}", d.number);
            keep_text(&d);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_server_sent_events() {
        let stream = "retry: 3000\n\n: heartbeat\n\nevent: history_event\nid: 7\ndata: {\"seq\":7}\n\nevent: history_event\ndata: {\"seq\":9}\n\nevent: closing\ndata: {\"reason\":\"server_shutdown\"}\n\n";
        let (tx, rx) = mpsc::channel();
        let mut cursor = 3;
        let mut retry = Duration::ZERO;
        let end = read_events(stream.as_bytes(), &mut cursor, &mut retry, &mut false, &tx);
        assert_eq!(retry, Duration::from_secs(3));
        assert!(matches!(end, Ended::Closing(r) if r == "server_shutdown"));
        assert_eq!(cursor, 9);
        assert_eq!(rx.try_iter().count(), 2);

        let mut cursor = 0;
        let end = read_events(
            "event: history_event\nid: 4\ndata: {}\n\nevent: hist".as_bytes(),
            &mut cursor,
            &mut retry,
            &mut false,
            &tx,
        );
        assert!(matches!(end, Ended::Lost(_, true)));
        let end = read_events(
            "retry: 100\n\n: heartbeat\n\n".as_bytes(),
            &mut cursor,
            &mut retry,
            &mut false,
            &tx,
        );
        assert!(
            matches!(end, Ended::Lost(_, false)),
            "heartbeats are not events"
        );
        assert_eq!(cursor, 4);
    }

    #[test]
    fn renders_why_it_was_pushed_back() {
        let mut v = View {
            id: "wo-1".into(),
            title: "T".into(),
            state: "pushed_back".into(),
            budget_nano: 6_000_000_000,
            spent_nano: 414_589_400,
            questions: vec![],
            returned: None,
            pushed_back: Some(PushedBack {
                reasons: "1. Which port?\n2. No tests named.\n".into(),
                round: Some(2),
                rounds: Some(5),
            }),
        };
        let s = render(&v, true);
        assert!(s.contains("Spent     $0.41 of $6.00\n"), "{s}");
        assert!(
            s.contains("pushed it back (push back 2 of 5): it waits for you to amend it.\nIts reasons:\n  1. Which port?\n  2. No tests named.\n"),
            "{s}"
        );
        assert!(
            s.contains("  matara wo amend wo-1 --reply \"<your answer>\""),
            "{s}"
        );
        v.pushed_back = None;
        assert!(render(&v, true).contains("holds no reasons"));
    }

    #[test]
    fn renders_the_view() {
        let mut v = View {
            id: "wo-1".into(),
            title: "ExampleMem Lite".into(),
            state: "in_work".into(),
            budget_nano: 5_000_000_000,
            spent_nano: 1_250_000_000,
            questions: vec![Question {
                id: "q1".into(),
                text: "Which port?\nAny is fine?".into(),
                asked_by: "Planner".into(),
                wait: true,
            }],
            returned: None,
            pushed_back: None,
        };
        let s = render(&v, true);
        assert!(
            s.contains("State     in work\nSpent     $1.25 of $5.00\n"),
            "{s}"
        );
        assert!(
            s.contains(
                "[1] Planner asks, and waits for the answer:\n    Which port?\n    Any is fine?\n"
            ),
            "{s}"
        );
        assert!(s.contains("Type a Question's number"), "{s}");
        v.questions.clear();
        v.state = "in_review".into();
        v.returned = Some(Returned {
            result: "Done.".into(),
            deliveries: vec![(
                "app.bundle".into(),
                "https://m/rest/v1/floors/f/files/s/content".into(),
            )],
        });
        let s = render(&v, false);
        assert!(s.contains("No open Questions."), "{s}");
        assert!(
            s.contains("Returned for review.\n  Done.\nDelivery:\n  app.bundle  https://m/"),
            "{s}"
        );
    }
}
