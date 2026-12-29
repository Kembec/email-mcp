//! The Gmail API side of `search`, for an account signed in with `gmail-login`. Only the
//! headers and Gmail's own preview of each message are read.

use crate::mail_search::{print, snippet, summary, within, Line, Options};
use crate::mail_search_imap::{gmail_query, read_mail};
use crate::outlook_login::Session;
use chrono::{DateTime, NaiveDate, NaiveTime};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::io::Write;

const PAGE_SIZE: usize = 500;
const MAX_PAGES: usize = 20;
/// Past this many unreadable messages the run stops asking.
const MAX_FAILED: u64 = 10;
const HEADERS: [&str; 4] = ["Message-ID", "From", "To", "Subject"];

/// Gmail lists matches newest first, so only the first ones are fetched. Spam and trash are
/// left out, as the API does by default.
pub async fn run_gmail_api(
    session: &Session,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let query = gmail_query(options, start_of_day)?;
    let (ids, more) = list(session, &query, options).await?;
    let (mut lines, mut seen, mut failed) = (Vec::new(), HashSet::new(), 0);
    for id in &ids {
        if lines.len() == options.max || failed == MAX_FAILED {
            break;
        }
        match message(session, id, options).await {
            // Copies with one Message-ID are one message.
            Ok(line) => {
                if seen.insert(line.id.clone()) {
                    lines.push(line);
                }
            }
            Err("login_expired") => return Err("login_expired"),
            Err(_) => failed += 1,
        }
    }
    lines.sort_by_key(|line| Reverse(line.date));
    for line in &lines {
        print(line, output)?;
    }
    let complete = !more && failed == 0;
    summary(ids.len(), lines.len(), failed, complete, output)
}

/// The API reads a plain date as midnight in California, which would leave out the first hours
/// of the day: seconds start it at 00:00 UTC, as in Outlook.
fn start_of_day(day: NaiveDate) -> String {
    day.and_time(NaiveTime::MIN)
        .and_utc()
        .timestamp()
        .to_string()
}

/// The ids of the matches, and whether there are more than were listed.
async fn list(
    session: &Session,
    query: &str,
    options: &Options,
) -> Result<(Vec<String>, bool), &'static str> {
    let first = format!(
        "{}/users/me/messages?q={}&maxResults={PAGE_SIZE}",
        session.graph,
        urlencoding::encode(query)
    );
    let (mut ids, mut url) = (Vec::new(), first.clone());
    for _ in 0..MAX_PAGES {
        let page = within(options.timeout, session.json(&url)).await??;
        for message in page["messages"].as_array().into_iter().flatten() {
            // The id becomes part of an address.
            let id = message["id"]
                .as_str()
                .filter(|id| id.bytes().all(|b| b.is_ascii_alphanumeric()))
                .ok_or("provider_error")?;
            ids.push(id.to_string());
        }
        match page["nextPageToken"].as_str() {
            None => return Ok((ids, false)),
            Some(token) => url = format!("{first}&pageToken={}", urlencoding::encode(token)),
        }
    }
    Ok((ids, true))
}

async fn message(session: &Session, id: &str, options: &Options) -> Result<Line, &'static str> {
    let wanted: String = HEADERS
        .iter()
        .map(|name| format!("&metadataHeaders={name}"))
        .collect();
    let url = format!(
        "{}/users/me/messages/{id}?format=metadata{wanted}",
        session.graph
    );
    let message = within(options.timeout, session.json(&url)).await??;
    let date = message["internalDate"]
        .as_str()
        .and_then(|millis| millis.parse().ok())
        .and_then(DateTime::from_timestamp_millis)
        .ok_or("provider_error")?;
    let mut line = read_mail(
        header_block(&message).as_bytes(),
        id.to_string(),
        date,
        false,
    );
    line.snippet = snippet(&unescape(message["snippet"].as_str().unwrap_or_default()));
    Ok(line)
}

/// The headers as a message would carry them, so that they are decoded as over IMAP.
fn header_block(message: &Value) -> String {
    let mut block = String::new();
    for header in message["payload"]["headers"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let name = header["name"].as_str().unwrap_or_default();
        if !HEADERS
            .iter()
            .any(|wanted| wanted.eq_ignore_ascii_case(name))
        {
            continue;
        }
        let value = header["value"].as_str().unwrap_or_default();
        block.push_str(&format!("{name}: {}\r\n", value.replace(['\r', '\n'], " ")));
    }
    block.push_str("\r\n");
    block
}

/// Gmail's preview arrives escaped as HTML.
fn unescape(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        plain.push_str(&rest[..start]);
        rest = &rest[start..];
        let entity = rest
            .find(';')
            .and_then(|end| Some((character(&rest[1..end])?, end)));
        match entity {
            Some((found, end)) => {
                plain.push(found);
                rest = &rest[end + 1..];
            }
            None => {
                plain.push('&');
                rest = &rest[1..];
            }
        }
    }
    plain.push_str(rest);
    plain
}

fn character(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => entity
            .strip_prefix('#')
            .and_then(|number| number.parse().ok())
            .and_then(char::from_u32),
    }
}
