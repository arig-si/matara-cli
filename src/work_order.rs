//! A Work Order as written: a Markdown file with optional YAML front matter, or a folder holding `work-order.md`
//! and `inputs/`.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Client, Error, encode};

/// The file a Work Order folder holds.
pub const FOLDER_FILE: &str = "work-order.md";
/// The folder of inputs a Work Order folder may hold.
pub const FOLDER_INPUTS: &str = "inputs";

/// The keys the front matter may set. Each is a string as written, so `budget: 12.50` stays `12.50` and is never
/// read as a floating point number.
#[derive(Debug, Default, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrontMatter {
    pub floor: Option<String>,
    pub title: Option<String>,
    pub budget: Option<String>,
    pub customer: Option<String>,
    pub acceptance: Option<String>,
    pub due: Option<String>,
    pub profile: Option<String>,
}

pub const FRONT_MATTER_KEYS: &str = "floor, title, budget, customer, acceptance, due, profile";

#[derive(Debug)]
pub struct Source {
    /// The Markdown file read.
    pub file: PathBuf,
    /// `inputs/` beside it when the Work Order is a folder and has one.
    pub inputs: Option<PathBuf>,
    pub front: FrontMatter,
    /// The body after the front matter, byte for byte, without the blank lines that follow the front matter.
    pub body: String,
}

/// Reads a Work Order from a Markdown file or a folder.
pub fn load(path: &Path) -> Result<Source, String> {
    let (file, inputs) = if path.is_dir() {
        let file = path.join(FOLDER_FILE);
        if !file.is_file() {
            return Err(format!(
                "{} is a folder without {FOLDER_FILE}; give a Markdown file, or a folder holding {FOLDER_FILE}",
                path.display()
            ));
        }
        let inputs = path.join(FOLDER_INPUTS);
        (file, inputs.is_dir().then_some(inputs))
    } else if path.is_file() {
        (path.to_path_buf(), None)
    } else {
        return Err(format!("{}: no such file or folder", path.display()));
    };
    let bytes = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let text =
        String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8 text", file.display()))?;
    let (front, body) = split(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(Source {
        file,
        inputs,
        front,
        body: body.to_owned(),
    })
}

/// Splits the front matter from the body. The front matter is YAML between a first line `---` and the next line
/// `---` (or `...`); a file that does not start with `---` has none.
pub fn split(text: &str) -> Result<(FrontMatter, &str), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(rest) = strip_line(text, "---") else {
        return Ok((FrontMatter::default(), skip_blank_lines(text)));
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        if bare == "---" || bare == "..." {
            let yaml = &rest[..offset];
            let body = &rest[offset + line.len()..];
            return Ok((parse_front(yaml)?, skip_blank_lines(body)));
        }
        offset += line.len();
    }
    Err("the front matter has no closing `---` line".to_owned())
}

fn strip_line<'a>(text: &'a str, line: &str) -> Option<&'a str> {
    let rest = text.strip_prefix(line)?;
    rest.strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
}

fn skip_blank_lines(mut text: &str) -> &str {
    loop {
        let end = text.find('\n').map_or(text.len(), |i| i + 1);
        if end == 0 || !text[..end].trim().is_empty() {
            return text;
        }
        if end == text.len() && !text.ends_with('\n') {
            return text;
        }
        text = &text[end..];
    }
}

fn parse_front(yaml: &str) -> Result<FrontMatter, String> {
    if yaml.trim().is_empty() {
        return Ok(FrontMatter::default());
    }
    serde_norway::from_str::<Option<FrontMatter>>(yaml)
        .map(Option::unwrap_or_default)
        .map_err(|e| {
            let e = e.to_string();
            if e.contains("unknown field") {
                format!("front matter: {e}")
                    .split(", expected")
                    .next()
                    .map(|s| format!("{s}; the keys are {FRONT_MATTER_KEYS}"))
                    .unwrap_or(e)
            } else {
                format!("front matter: {e}")
            }
        })
}

/// The first ATX heading of the body (`# Title`, any level), outside fenced code.
pub fn first_heading(body: &str) -> Option<String> {
    let mut fence: Option<&str> = None;
    for line in body.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if indent <= 3 {
            for marker in ["```", "~~~"] {
                if trimmed.starts_with(marker) {
                    fence = match fence {
                        None => Some(marker),
                        Some(open) if open == marker => None,
                        open => open,
                    };
                }
            }
        }
        if fence.is_some() || indent > 3 {
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if !(1..=6).contains(&hashes) {
            continue;
        }
        let rest = &trimmed[hashes..];
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            continue;
        }
        let title = rest.trim().trim_end_matches('#').trim_end();
        if !title.is_empty() {
            return Some(title.to_owned());
        }
    }
    None
}

/// Loads the Work Order's metadata. Its customer actions target the separate root item.
pub fn order(client: &Client, id: &str) -> Result<Value, Error> {
    let id = encode(id);
    let mut response = client.get(&format!("/orders/{id}"))?;
    Ok(response["data"].take())
}

/// The Work Order's own item: its title, state, budget and spend are the Work Order's.
pub fn root_item(order: &Value) -> &Value {
    &order["root_work_item"]
}

pub fn root_id(order: &Value) -> Result<&str, String> {
    order["root_work_item_id"]
        .as_str()
        .ok_or_else(|| "Matara returned no root item id for the Work Order".to_owned())
}

/// Resolve an order id to its root item. An id absent from orders is sent as an item id.
pub fn order_or_item_id(client: &Client, id: &str) -> Result<String, String> {
    match order(client, id) {
        Ok(wo) => root_id(&wo).map(str::to_owned),
        Err(Error::Refused(p)) if p.status == 404 => Ok(id.to_owned()),
        Err(e) => Err(e.to_string()),
    }
}

pub fn answer_ask(client: &Client, ask_id: &str, answer: &str) -> Result<(), Error> {
    let path = format!("/asks/{}/answer", encode(ask_id));
    client.write(Method::PUT, &path, Some(&json!({ "answer": answer })))?;
    Ok(())
}

#[derive(Clone, Deserialize, PartialEq)]
pub struct ApprovalRequest {
    pub id: String,
    pub station_name: String,
    pub tool_name: String,
    pub title: String,
    pub arguments: Value,
    pub reason: Option<String>,
    pub work_item_id: String,
    pub offered_actions: Vec<String>,
}

pub fn waiting_approvals(client: &Client, order_id: &str) -> Result<Vec<ApprovalRequest>, Error> {
    client
        .list(&format!(
            "/approval-requests?work_order_id={}",
            encode(order_id)
        ))?
        .into_iter()
        .map(|record| {
            serde_json::from_value(record).map_err(|e| {
                Error::Unreachable(format!("invalid ApprovalRequest from Matara: {e}"))
            })
        })
        .collect()
}

pub fn answer_approval(client: &Client, id: &str, action: &str) -> Result<Value, Error> {
    let path = format!("/approval-requests/{}/answer", encode(id));
    let (_, mut response) = client.write(Method::PUT, &path, Some(&json!({ "action": action })))?;
    Ok(response["data"].take())
}

pub fn item_action(
    client: &Client,
    item_id: &str,
    action: &str,
    body: &Value,
) -> Result<Value, Error> {
    let path = format!("/items/{}/{}", encode(item_id), action.replace('_', "-"));
    let (_, mut response) = client.write(Method::POST, &path, Some(body))?;
    Ok(response["data"].take())
}

/// Open Asks in Matara's order, optionally limited to the caller.
pub fn open_asks(client: &Client, id: &str, for_me: bool) -> Result<Vec<Value>, Error> {
    let query = if for_me {
        "state=open&addressed_to=me"
    } else {
        "state=open"
    };
    client.list(&format!("/orders/{}/asks?{query}", encode(id)))
}

/// The current Run of each Work Item of the Work Order that has one, by Work Item id.
pub fn runs(client: &Client, id: &str) -> Result<HashMap<String, Value>, Error> {
    Ok(client
        .list(&format!("/orders/{}/runs", encode(id)))?
        .into_iter()
        .filter_map(|run| Some((run["work_item_id"].as_str()?.to_owned(), run)))
        .collect())
}

/// Events of this kind for the Work Order's own item, oldest first.
pub fn root_events(client: &Client, id: &str, root: &str, kind: &str) -> Result<Vec<Value>, Error> {
    let id = encode(id);
    Ok(client
        .list(&format!("/orders/{id}/history?kind={kind}"))?
        .into_iter()
        .filter(|e| e["work_item_id"] == root)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_front_matter_as_written() {
        let text = "---\nbudget: 12.50\nfloor: product-development\ndue: 2026-12-01\n---\n\n# Title\n\nBody\n";
        let (front, body) = split(text).unwrap();
        assert_eq!(front.budget.as_deref(), Some("12.50"));
        assert_eq!(front.floor.as_deref(), Some("product-development"));
        assert_eq!(front.due.as_deref(), Some("2026-12-01"));
        assert_eq!(body, "# Title\n\nBody\n");
    }

    #[test]
    fn keeps_numbers_as_their_text() {
        for (yaml, budget) in [
            ("budget: 5", "5"),
            ("budget: 0.1", "0.1"),
            ("budget: 12.500", "12.500"),
            ("budget: \"$7\"", "$7"),
            ("budget: 0.000000001", "0.000000001"),
        ] {
            let (front, _) = split(&format!("---\n{yaml}\n---\nx\n")).unwrap();
            assert_eq!(front.budget.as_deref(), Some(budget), "{yaml}");
        }
    }

    #[test]
    fn takes_a_multiline_acceptance() {
        let text = "---\nacceptance: |\n  It runs.\n  It is tested.\n---\nBody";
        let (front, body) = split(text).unwrap();
        assert_eq!(
            front.acceptance.as_deref(),
            Some("It runs.\nIt is tested.\n")
        );
        assert_eq!(body, "Body");
    }

    #[test]
    fn sends_the_body_byte_for_byte() {
        let body = "# T\r\n\r\n  indented\n\n\ntrailing  \n\n";
        let text = format!("---\r\nbudget: 1\r\n---\r\n\r\n\n{body}");
        let (_, got) = split(&text).unwrap();
        assert_eq!(got, body);
        let (front, got) = split(body).unwrap();
        assert_eq!((front, got), (FrontMatter::default(), body));
    }

    #[test]
    fn without_front_matter_drops_only_leading_blank_lines() {
        assert_eq!(split("\n\n# T\n").unwrap().1, "# T\n");
        assert_eq!(split("").unwrap().1, "");
        assert_eq!(split("   ").unwrap().1, "   ");
    }

    #[test]
    fn empty_front_matter_is_none() {
        let (front, body) = split("---\n---\nBody").unwrap();
        assert_eq!(front, FrontMatter::default());
        assert_eq!(body, "Body");
    }

    #[test]
    fn refuses_bad_front_matter() {
        let e = split("---\nbudget: 5\n# T\n").unwrap_err();
        assert!(e.contains("no closing"), "{e}");
        let e = split("---\nbudjet: 5\n---\n").unwrap_err();
        assert!(e.contains("budjet") && e.contains("the keys are"), "{e}");
        let e = split("---\n- a\n---\n").unwrap_err();
        assert!(e.starts_with("front matter:"), "{e}");
    }

    #[test]
    fn finds_the_first_heading() {
        assert_eq!(
            first_heading("intro\n\n# ExampleMem Lite — a store\n\n## Deliver\n").as_deref(),
            Some("ExampleMem Lite — a store")
        );
        assert_eq!(first_heading("## Closed ##\n").as_deref(), Some("Closed"));
        assert_eq!(
            first_heading("```\n# not this\n```\n# This\n").as_deref(),
            Some("This")
        );
        assert_eq!(first_heading("#hashtag\n    # code\n").as_deref(), None);
        assert_eq!(first_heading("no heading").as_deref(), None);
    }
}
