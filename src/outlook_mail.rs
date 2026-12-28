//! The Outlook side of `fetch-pdfs`: finds the messages through Microsoft Graph and reads
//! each one whole, so its PDFs are picked and stored exactly as those of the IMAP accounts.

use crate::fetch_cursor::{Scope, Walk};
use crate::fetch_pdfs::{self, Options, Totals, MAX_MESSAGE_BYTES};
use crate::keychain::Credential;
use crate::outlook_login::Session;
use crate::pdf_parts;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Write;

/// Not what a bank sends to the inbox: what the person wrote, discarded or never trusted.
const SKIPPED_FOLDERS: [&str; 4] = ["junkemail", "deleteditems", "drafts", "sentitems"];
const MAX_PAGES: usize = 100;
/// Mail newer than this waits for the next run: one that is still being delivered could
/// otherwise land behind the mark.
const SETTLING_SECONDS: i64 = 300;
/// Graph dates have no UIDVALIDITY to go with them; they never start over.
const DATES_VALIDITY: u32 = 1;

struct Found {
    id: String,
    date: String,
}

/// By second of arrival, which is what the cursor marks.
type Arrivals = BTreeMap<u32, Vec<Found>>;

pub fn criteria(since: chrono::NaiveDate, from: &[String]) -> Result<String, &'static str> {
    let clean = |s: &String| {
        !s.trim().is_empty() && s.len() <= 100 && s.bytes().all(|b| b.is_ascii_graphic())
    };
    if !from.iter().all(clean) {
        return Err("query_invalid");
    }
    Ok(json!([since.to_string(), from]).to_string())
}

pub async fn run(
    session: &Session,
    credential: &Credential,
    since: chrono::NaiveDate,
    from: &[String],
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let criteria = criteria(since, from)?;
    let mut cursor = fetch_pdfs::open_cursor(options)?;
    let arrivals = search(session, since, from).await?;
    let matched: usize = arrivals.values().map(Vec::len).sum();
    let scope = Scope {
        host: "graph.microsoft.com",
        account: &credential.account,
        mailbox: "",
        criteria: &criteria,
        out: &options.out,
    };
    let newest_first = arrivals.keys().rev().copied().collect();
    let mut walk = Walk::new(cursor.as_ref(), &scope, Some(DATES_VALIDITY), newest_first)?;
    let mut totals = Totals::default();
    let mut read = 0;

    for second in std::mem::take(&mut walk.uids) {
        let messages = &arrivals[&second];
        // Messages of the same second share a mark, so they are read together or not at all.
        if read > 0 && read + messages.len() > options.max || totals.left > 0 {
            totals.left += messages.len();
            continue;
        }
        read += messages.len();
        let mut settled = true;
        for found in messages {
            settled &=
                save_message(session, found, credential, options, &mut totals, output).await?;
        }
        walk.done(fetch_pdfs::writable(&mut cursor, options), second, settled)?;
    }
    totals.held = walk.held();
    totals.finish(matched, cursor.is_some(), output)
}

async fn save_message(
    session: &Session,
    found: &Found,
    credential: &Credential,
    options: &Options,
    totals: &mut Totals,
    output: &mut (dyn Write + Send),
) -> Result<bool, &'static str> {
    let id = urlencoding::encode(&found.id);
    let url = format!("{}/me/messages/{id}/$value", session.graph);
    let raw = match session.get(&url, MAX_MESSAGE_BYTES).await {
        Ok(Some(raw)) => raw,
        Ok(None) => {
            totals.skip_message(&found.date, None, "message_too_large", output)?;
            return Ok(true);
        }
        // Deleted or moved between the search and now.
        Err("not_found") => {
            totals.skip_message(&found.date, None, "message_gone", output)?;
            return Ok(true);
        }
        Err(code) => return Err(code),
    };
    let Some(mail) = pdf_parts::parse(&raw) else {
        let bytes = Some(raw.len() as u64);
        totals.skip_message(&found.date, bytes, "message_unreadable", output)?;
        return Ok(true);
    };
    fetch_pdfs::save_candidates(&mail, &found.date, credential, options, totals, output)
}

async fn search(
    session: &Session,
    since: chrono::NaiveDate,
    from: &[String],
) -> Result<Arrivals, &'static str> {
    let skipped = skipped_folders(session).await?;
    let until = chrono::Utc::now() - chrono::Duration::seconds(SETTLING_SECONDS);
    let filter = format!(
        "receivedDateTime ge {since}T00:00:00Z and receivedDateTime le {} and hasAttachments eq true",
        until.format("%Y-%m-%dT%H:%M:%SZ")
    );
    let mut url = format!(
        "{}/me/messages?$select=id,receivedDateTime,from,parentFolderId&$orderby=receivedDateTime&$top=100&$filter={}",
        session.graph,
        urlencoding::encode(&filter)
    );
    let mut arrivals = Arrivals::new();
    for _ in 0..MAX_PAGES {
        let page = session.json(&url).await?;
        for message in page["value"].as_array().ok_or("provider_error")? {
            let folder = message["parentFolderId"].as_str().unwrap_or_default();
            if skipped.iter().any(|id| id == folder) || !sent_by(message, from) {
                continue;
            }
            let (second, found) = found(message).ok_or("provider_error")?;
            arrivals.entry(second).or_default().push(found);
        }
        match page["@odata.nextLink"].as_str() {
            None => return Ok(arrivals),
            // The token only goes to the address it was issued for.
            Some(next) if next.starts_with(&format!("{}/", session.graph)) => {
                url = next.to_string();
            }
            Some(_) => return Err("provider_error"),
        }
    }
    Err("too_many_messages")
}

async fn skipped_folders(session: &Session) -> Result<Vec<String>, &'static str> {
    let mut ids = Vec::new();
    for name in SKIPPED_FOLDERS {
        let url = format!("{}/me/mailFolders/{name}?$select=id", session.graph);
        match session.json(&url).await {
            Ok(folder) => ids.push(folder["id"].as_str().ok_or("provider_error")?.to_string()),
            Err("not_found") => {}
            Err(code) => return Err(code),
        }
    }
    Ok(ids)
}

fn sent_by(message: &Value, from: &[String]) -> bool {
    let address = message["from"]["emailAddress"]["address"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    from.is_empty()
        || from
            .iter()
            .any(|text| address.contains(&text.to_ascii_lowercase()))
}

fn found(message: &Value) -> Option<(u32, Found)> {
    let received = message["receivedDateTime"].as_str()?;
    let received = chrono::DateTime::parse_from_rfc3339(received).ok()?;
    let found = Found {
        id: message["id"].as_str()?.to_string(),
        date: received.format("%Y-%m-%d").to_string(),
    };
    Some((u32::try_from(received.timestamp()).ok()?, found))
}
