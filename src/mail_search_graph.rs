//! The Outlook side of `search`, through Microsoft Graph. No message is downloaded.

use crate::mail_search::{print, snippet, summary, words, Line, Options};
use crate::outlook_login::Session;
use chrono::DateTime;
use chrono::Utc;
use serde_json::Value;
use std::cmp::Reverse;
use std::io::Write;

const MAX_PAGES: usize = 100;
/// `$search` returns no more than this; reaching it, there may be more.
const SEARCH_CAP: usize = 1000;
/// Junk, deleted and drafts; sent mail stays in a search, because a person's own replies
/// matter.
const SKIPPED_FOLDERS: [&str; 3] = ["junkemail", "deleteditems", "drafts"];
const SELECT: &str =
    "$select=id,receivedDateTime,from,toRecipients,subject,bodyPreview,parentFolderId,isDraft";

/// Every word quoted, in the default fields or among the recipients, and all of them
/// required: no KQL operator or property in a word applies.
fn search_value(text: &str) -> Result<String, &'static str> {
    let terms: Vec<String> = words(text)?
        .iter()
        .map(|word| format!("(\\\"{word}\\\" OR participants:\\\"{word}\\\")"))
        .collect();
    Ok(format!("\"{}\"", terms.join(" AND ")))
}

/// With text, `$search`, which Graph does not combine with `$filter`: `since` is applied
/// here. Without it, a `$filter` by date of what was received.
pub async fn run_outlook(
    session: &Session,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let (query, cap, sent) = match (&options.text, options.since) {
        (Some(text), _) => {
            let search = urlencoding::encode(&search_value(text)?).into_owned();
            (format!("$search={search}"), SEARCH_CAP, None)
        }
        (None, Some(since)) => {
            let filter = format!("receivedDateTime ge {since}T00:00:00Z");
            let filter = urlencoding::encode(&filter);
            let query = format!("$filter={filter}&$orderby=receivedDateTime%20desc");
            (query, usize::MAX, Some("sentitems"))
        }
        (None, None) => return Err("usage_invalid"),
    };
    let mut skipped = Vec::new();
    for name in SKIPPED_FOLDERS.into_iter().chain(sent) {
        let url = format!("{}/me/mailFolders/{name}?$select=id", session.graph);
        match session.json(&url).await {
            Ok(folder) => skipped.push(folder["id"].as_str().ok_or("provider_error")?.to_string()),
            Err("not_found") => {}
            Err(code) => return Err(code),
        }
    }
    let mut url = format!("{}/me/messages?{query}&{SELECT}&$top=100", session.graph);
    let (mut lines, mut received, mut more) = (Vec::new(), 0, true);
    for _ in 0..MAX_PAGES {
        let page = session.json(&url).await?;
        let messages = page["value"].as_array().ok_or("provider_error")?;
        received += messages.len();
        for message in messages {
            let folder = message["parentFolderId"].as_str().unwrap_or_default();
            if skipped.iter().any(|id| id == folder) || message["isDraft"] == true {
                continue;
            }
            let line = graph_line(message).ok_or("provider_error")?;
            let day = line.date.date_naive();
            if options.since.is_none_or(|since| day >= since) {
                lines.push(line);
            }
        }
        match page["@odata.nextLink"].as_str() {
            None => {
                more = false;
                break;
            }
            // The token only goes to the address it was issued for.
            Some(next) if next.starts_with(&format!("{}/", session.graph)) => {
                url = next.to_string();
            }
            Some(_) => return Err("provider_error"),
        }
    }
    lines.sort_by_key(|line| Reverse(line.date));
    let returned = lines.len().min(options.max);
    for line in &lines[..returned] {
        print(line, output)?;
    }
    let complete = !more && received < cap;
    summary(lines.len(), returned, 0, complete, output)
}

fn graph_line(message: &Value) -> Option<Line> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let received = message["receivedDateTime"].as_str()?;
    let sender = &message["from"]["emailAddress"];
    Some(Line {
        id: message["id"].as_str()?.to_string(),
        date: DateTime::parse_from_rfc3339(received)
            .ok()?
            .with_timezone(&Utc),
        name: text(&sender["name"]),
        address: text(&sender["address"]),
        to: message["toRecipients"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|to| to["emailAddress"]["address"].as_str().map(str::to_string))
            .collect(),
        subject: text(&message["subject"]),
        snippet: snippet(&text(&message["bodyPreview"])),
    })
}
