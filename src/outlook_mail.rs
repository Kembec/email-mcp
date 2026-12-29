//! The Outlook side of `fetch-pdfs`: finds the messages through Microsoft Graph and reads
//! each one whole, so its PDFs are picked and stored exactly as those of the IMAP accounts.

use crate::fetch_arrivals::{self, Arrivals, Found, Reader, SETTLING_SECONDS};
use crate::fetch_cursor::Scope;
use crate::fetch_pdfs::{self, Options, MAX_MESSAGE_BYTES};
use crate::keychain::Credential;
use crate::outlook_login::Session;
use serde_json::{json, Value};
use std::io::Write;

/// Not what a bank sends to the inbox: what the person wrote, discarded or never trusted.
const SKIPPED_FOLDERS: [&str; 4] = ["junkemail", "deleteditems", "drafts", "sentitems"];
const MAX_PAGES: usize = 100;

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
    let cursor = fetch_pdfs::open_cursor(options)?;
    let arrivals = search(session, since, from).await?;
    let scope = Scope {
        host: "graph.microsoft.com",
        account: &credential.account,
        mailbox: "",
        criteria: &criteria,
        out: &options.out,
    };
    fetch_arrivals::save(
        &Outlook(session),
        &arrivals,
        cursor,
        &scope,
        credential,
        options,
        output,
    )
    .await
}

struct Outlook<'a>(&'a Session);

impl Reader for Outlook<'_> {
    async fn raw(&self, id: &str) -> Result<Option<Vec<u8>>, &'static str> {
        let id = urlencoding::encode(id);
        let url = format!("{}/me/messages/{id}/$value", self.0.graph);
        self.0.get(&url, MAX_MESSAGE_BYTES).await
    }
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
