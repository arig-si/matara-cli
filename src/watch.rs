//! Follow a Work Order on stderr, and answer Asks while attached with `wo resume`.

use std::{
    io::BufRead,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Instant,
};

use serde_json::Value;

use crate::{
    api::{Client, Error, encode},
    money,
    show::{WATCH_EVERY, blocker_why, indent_block as indent, open_blockers, station_names},
    term::printable,
    work_order::{answer_ask, open_asks, order, required_nano, root_events, root_item},
};

#[derive(PartialEq)]
struct Ask {
    id: String,
    text: String,
    asked_by: String,
    wait: bool,
}

#[derive(PartialEq)]
struct Returned {
    result: String,
    deliveries: Vec<(String, String)>,
}

#[derive(PartialEq)]
struct PushedBack {
    reasons: String,
    round: Option<i64>,
    rounds: Option<i64>,
}

#[derive(PartialEq)]
struct Blocker {
    why: String,
    detail: String,
}

#[derive(PartialEq)]
struct View {
    id: String,
    title: String,
    state: String,
    budget_nano: i64,
    spent_nano: i64,
    asks: Vec<Ask>,
    returned: Option<Returned>,
    pushed_back: Option<PushedBack>,
    root_item_id: String,
    blockers: Vec<Blocker>,
}

impl View {
    fn is_terminal(&self) -> bool {
        matches!(self.state.as_str(), "accepted" | "cancelled")
    }

    fn should_stop(&self, can_answer: bool) -> bool {
        if self.is_terminal() {
            return true;
        }
        matches!(self.state.as_str(), "in_review" | "pushed_back" | "paused")
            || !self.blockers.is_empty()
            || (!can_answer && !self.asks.is_empty())
    }
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn fetch(
    client: &Client,
    id: &str,
    stations: &mut Option<std::collections::HashMap<String, String>>,
) -> Result<View, Error> {
    let wo = order(client, id)?;
    let root = text(&wo, "root_work_item_id");
    let own = root_item(&wo);
    let item = client.get(&format!("/items/{}", encode(root)))?;
    let item = &item["data"];
    let asks = open_asks(client, id, true)?;
    let stations = stations.get_or_insert_with(|| station_names(client, text(&wo, "revision_id")));
    let state = text(own, "state");
    let returned = if state == "in_review" {
        let floor = encode(text(&wo, "floor_id"));
        let deliveries = item["returned_attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| {
                let place = match a["file_sha256"].as_str() {
                    Some(sha) => format!("{}/floors/{floor}/files/{}", client.base(), encode(sha)),
                    None => text(a, "url").to_owned(),
                };
                (printable(text(a, "label")), printable(&place))
            })
            .collect();
        Some(Returned {
            result: printable(text(item, "result")),
            deliveries,
        })
    } else {
        None
    };
    let pushed_back = if state == "pushed_back" {
        let events = root_events(client, id, root, "pushed_back")?;
        let event = events.last().unwrap_or(&Value::Null);
        let detail = &event["detail"];
        Some(PushedBack {
            reasons: printable(text(event, "reasons")),
            round: detail["round"]
                .as_i64()
                .or_else(|| item["push_back_count"].as_i64()),
            rounds: detail["rounds"].as_i64(),
        })
    } else {
        None
    };
    Ok(View {
        id: id.to_owned(),
        title: printable(text(own, "title")),
        state: state.to_owned(),
        budget_nano: required_nano(own, "budget_nano").map_err(Error::Unreachable)?,
        spent_nano: required_nano(own, "spent_nano").map_err(Error::Unreachable)?,
        asks: asks
            .iter()
            .map(|q| Ask {
                id: text(q, "id").to_owned(),
                text: printable(text(q, "text")),
                asked_by: stations
                    .get(text(q, "asking_station_id"))
                    .cloned()
                    .unwrap_or_else(|| "A Station".to_owned()),
                wait: q["wait"].as_bool().unwrap_or_default(),
            })
            .collect(),
        returned,
        pushed_back,
        root_item_id: root.to_owned(),
        blockers: open_blockers(item)
            .into_iter()
            .map(|b| Blocker {
                why: blocker_why(text(b, "reason")),
                detail: printable(text(b, "detail")),
            })
            .collect(),
    })
}

/// The view as text; `can_answer` adds how to answer.
fn render(v: &View, can_answer: bool) -> String {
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
    if v.asks.is_empty() {
        s.push_str("\nNo open Asks.\n");
    } else {
        s.push_str(&format!("\nOpen Asks ({}):\n", v.asks.len()));
        for (n, q) in v.asks.iter().enumerate() {
            let waits = if q.wait {
                ", and waits for the answer"
            } else {
                ""
            };
            s.push_str(&format!("[{}] {} asks{waits}:\n", n + 1, q.asked_by));
            s.push_str(&format!("{}\n", indent(&q.text, "    ")));
        }
        if can_answer {
            s.push_str("Type an Ask's number and Enter to answer it.\n");
        } else {
            s.push_str(&format!(
                "To answer, run matara wo resume {}\n",
                printable(&v.id)
            ));
        }
    }
    if v.state == "paused" {
        s.push_str("The Work Order is paused because its budget ran out.\n");
    }
    if !v.is_terminal() {
        for b in &v.blockers {
            s.push_str(&format!("The Work Order is blocked: {}", b.why));
            if !b.detail.is_empty() {
                s.push_str(&format!(" ({})", b.detail));
            }
            s.push('\n');
        }
        if !v.blockers.is_empty() {
            s.push_str(&format!(
                "To retry, run:\n  matara wo retry {}\n",
                printable(&v.root_item_id)
            ));
        }
    }
    if !v.should_stop(can_answer) {
        s.push_str("Ctrl-C detaches; the Work Order goes on.\n");
    }
    s
}

enum Input {
    Interrupt,
    Line(String),
    Eof,
}

struct Draft {
    ask_id: String,
    number: usize,
    lines: Vec<String>,
}

impl Draft {
    fn preserve(&self) {
        let text = self.lines.join("\n");
        if !text.trim().is_empty() {
            eprintln!(
                "Your answer to Ask {} was:\n{}",
                self.number,
                indent(&printable(&text), "    ")
            );
        }
    }
}

pub fn run(client: &Client, id: &str, mut can_answer: bool) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let interrupts = tx.clone();
    ctrlc::set_handler(move || {
        let _ = interrupts.send(Input::Interrupt);
    })
    .map_err(|e| format!("cannot catch Ctrl-C: {e}"))?;
    if can_answer {
        thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if tx.send(Input::Line(line)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Input::Eof);
        });
    }

    let mut stations = None;
    let mut view = fetch(client, id, &mut stations).map_err(|e| e.to_string())?;
    let mut draft: Option<Draft> = None;
    let mut last_fetch = Instant::now();
    let mut failures = 0;
    let mut redraw = false;
    eprint!("{}", render(&view, can_answer));

    while !view.should_stop(can_answer) {
        let remaining = WATCH_EVERY.saturating_sub(last_fetch.elapsed());
        let input = if remaining.is_zero() {
            Err(RecvTimeoutError::Timeout)
        } else {
            rx.recv_timeout(remaining)
        };
        match input {
            Ok(Input::Interrupt) | Err(RecvTimeoutError::Disconnected) => {
                if let Some(draft) = &draft {
                    draft.preserve();
                }
                eprintln!(
                    "Detached; the Work Order goes on. To attach again: matara wo resume {id}"
                );
                return Ok(());
            }
            Ok(Input::Eof) => {
                can_answer = false;
                if let Some(draft) = draft.take() {
                    draft.preserve();
                }
                if !view.asks.is_empty() {
                    eprint!("{}", render(&view, can_answer));
                }
            }
            Ok(Input::Line(line)) => {
                if answer_line(client, &view, &mut draft, &line) {
                    redraw = true;
                    last_fetch = Instant::now()
                        .checked_sub(WATCH_EVERY)
                        .unwrap_or(last_fetch);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                last_fetch = Instant::now();
                match fetch(client, id, &mut stations) {
                    Ok(next) => {
                        failures = 0;
                        // Choices refer to the last view actually displayed.
                        if (redraw || view != next)
                            && (draft.is_none() || next.should_stop(can_answer))
                        {
                            eprint!("{}", render(&next, can_answer));
                            redraw = false;
                            view = next;
                        }
                    }
                    Err(e) => {
                        failures += 1;
                        if failures >= 10
                            || matches!(&e, Error::Refused(p) if matches!(p.status, 401 | 403 | 404))
                        {
                            if let Some(draft) = &draft {
                                draft.preserve();
                            }
                            return Err(e.to_string());
                        }
                        eprintln!("Could not read the Work Order ({e}); trying again.");
                    }
                }
            }
        }
    }
    if let Some(draft) = draft {
        draft.preserve();
    }
    Ok(())
}

fn answer_line(client: &Client, view: &View, draft: &mut Option<Draft>, line: &str) -> bool {
    if let Some(current) = draft.as_mut() {
        if line != "." {
            current.lines.push(line.to_owned());
            return false;
        }
        let current = draft.take().expect("draft is present");
        let answer = current.lines.join("\n");
        if answer.trim().is_empty() {
            eprintln!("Nothing was sent.");
            return false;
        }
        match answer_ask(client, &current.ask_id, &answer) {
            Ok(_) => eprintln!("Answer to Ask {} sent.", current.number),
            Err(Error::Refused(p)) if p.status == 409 => {
                let path = format!("/orders/{}/asks?state=answered", encode(&view.id));
                let answered = client
                    .list(&path)
                    .ok()
                    .and_then(|asks| asks.into_iter().find(|q| q["id"] == current.ask_id));
                if let Some(q) = answered {
                    eprintln!(
                        "Ask {} was already answered:\n{}",
                        current.number,
                        indent(&printable(text(&q, "answer")), "    ")
                    );
                } else {
                    eprintln!("Matara refused the answer: {p}", p = p.message());
                }
                current.preserve();
            }
            Err(e) => {
                eprintln!("Matara did not confirm the answer: {e}");
                current.preserve();
            }
        }
        return true;
    }

    if line.trim().is_empty() {
        return false;
    }
    if let Some((number, ask)) = line
        .trim()
        .parse::<usize>()
        .ok()
        .and_then(|n| view.asks.get(n.checked_sub(1)?).map(|q| (n, q)))
    {
        eprintln!(
            "\nAnswering Ask {number}:\n{}\nType the answer. A line holding only . sends it.",
            indent(&ask.text, "    ")
        );
        *draft = Some(Draft {
            ask_id: ask.id.clone(),
            number,
            lines: Vec::new(),
        });
    } else if view.asks.is_empty() {
        eprintln!("There is no open Ask to answer.");
    } else {
        eprintln!("Type the number of an Ask, 1 to {}.", view.asks.len());
    }
    false
}
