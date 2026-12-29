//! The Gmail API side of `fetch-pdfs`, for an account signed in with `gmail-login`: the same
//! search as over IMAP, with a grant that only reads.

use crate::fetch_arrivals::{self, Arrivals, Found, Reader, DATES_VALIDITY, SETTLING_SECONDS};
use crate::fetch_cursor::Scope;
use crate::fetch_pdfs::{self, Options, MAX_MESSAGE_BYTES};
use crate::keychain::Credential;
use crate::outlook_login::Session;
use base64::alphabet::URL_SAFE;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use base64::Engine;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::io::Write;

const PAGE_SIZE: usize = 500;
const MAX_PAGES: usize = 20;
const DAY_SECONDS: u32 = 86_400;
/// A message travels in base64 inside JSON: a third larger, plus the rest of the answer.
const MAX_ANSWER_BYTES: u64 = MAX_MESSAGE_BYTES / 3 * 4 + 64 * 1024;
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &URL_SAFE,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

pub async fn run(
    session: &Session,
    credential: &Credential,
    query: &str,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let query = query.trim();
    if query.is_empty() || query.chars().any(char::is_control) || !is_closed(query) {
        return Err("query_invalid");
    }
    let cursor = fetch_pdfs::open_cursor(options)?;
    let scope = Scope {
        host: "gmail.googleapis.com",
        account: &credential.account,
        mailbox: "",
        criteria: query,
        out: &options.out,
    };
    // Each message costs a request to learn its date, so what was read long ago is not listed.
    // The day of margin leaves the exact cut to the mark.
    let last = cursor
        .as_ref()
        .and_then(|cursor| cursor.last(&scope.key(), DATES_VALIDITY));
    let query = match last {
        Some(second) => format!("({query}) after:{}", second.saturating_sub(DAY_SECONDS)),
        None => query.to_string(),
    };
    let arrivals = search(session, &query).await?;
    fetch_arrivals::save(
        &Gmail(session),
        &arrivals,
        cursor,
        &scope,
        credential,
        options,
        output,
    )
    .await
}

/// Whether the query still means the same inside parentheses: with a quote or a parenthesis
/// left open, the `after:` added to it would become part of the text searched.
fn is_closed(query: &str) -> bool {
    let (mut quoted, mut depth) = (false, 0i32);
    for c in query.chars() {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return false;
        }
    }
    !quoted && depth == 0
}

struct Gmail<'a>(&'a Session);

impl Reader for Gmail<'_> {
    async fn raw(&self, id: &str) -> Result<Option<Vec<u8>>, &'static str> {
        let url = format!("{}/users/me/messages/{id}?format=raw", self.0.graph);
        let Some(answer) = self.0.get(&url, MAX_ANSWER_BYTES).await? else {
            return Ok(None);
        };
        let answer: Value = serde_json::from_slice(&answer).map_err(|_| "provider_error")?;
        let raw = answer["raw"].as_str().ok_or("provider_error")?;
        let raw = BASE64.decode(raw).map_err(|_| "provider_error")?;
        Ok((raw.len() as u64 <= MAX_MESSAGE_BYTES).then_some(raw))
    }
}

/// Spam and trash are left out, as the API does by default.
async fn search(session: &Session, query: &str) -> Result<Arrivals, &'static str> {
    let until = Utc::now().timestamp() - SETTLING_SECONDS;
    let mut arrivals = Arrivals::new();
    for id in list(session, query).await? {
        let url = format!("{}/users/me/messages/{id}?format=minimal", session.graph);
        let message = match session.json(&url).await {
            Ok(message) => message,
            // Deleted between the list and now.
            Err("not_found") => continue,
            Err(code) => return Err(code),
        };
        let received = message["internalDate"]
            .as_str()
            .and_then(|millis| millis.parse().ok())
            .and_then(DateTime::from_timestamp_millis)
            .ok_or("provider_error")?;
        if received.timestamp() > until {
            continue;
        }
        let second = u32::try_from(received.timestamp()).map_err(|_| "provider_error")?;
        arrivals.entry(second).or_default().push(Found {
            id,
            date: received.format("%Y-%m-%d").to_string(),
        });
    }
    Ok(arrivals)
}

async fn list(session: &Session, query: &str) -> Result<Vec<String>, &'static str> {
    let first = format!(
        "{}/users/me/messages?q={}&maxResults={PAGE_SIZE}",
        session.graph,
        urlencoding::encode(query)
    );
    let (mut ids, mut url) = (Vec::new(), first.clone());
    for _ in 0..MAX_PAGES {
        let page = session.json(&url).await?;
        for message in page["messages"].as_array().into_iter().flatten() {
            // The id becomes part of an address.
            let id = message["id"]
                .as_str()
                .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()))
                .ok_or("provider_error")?;
            ids.push(id.to_string());
        }
        match page["nextPageToken"].as_str() {
            None => return Ok(ids),
            Some(token) => url = format!("{first}&pageToken={}", urlencoding::encode(token)),
        }
    }
    Err("too_many_messages")
}
