//! `email-mcp search`: finds mail by text in one account and prints one JSON line per
//! message, newest first. Sign-in and connections are those of `fetch-pdfs`; nothing is
//! marked, moved or sent.

use crate::fetch_pdfs;
use crate::icloud_mail;
use crate::imap_readonly::{self, ImapStream, Mailbox};
use crate::keychain::Credential;
use crate::outlook_login::{self, Session};
use async_imap::imap_proto::NameAttribute;
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use mail_parser::MessageParser;
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::future::Future;
use std::io::Write;

const USAGE: &str = "usage_invalid";
const DEFAULT_MAX: usize = 10;
const MAX_RESULTS: usize = 50;
const MAX_TEXT_CHARS: usize = 200;
const MAX_WORDS: usize = 8;
const MAX_SNIPPET_CHARS: usize = 500;
/// A larger message is listed from its headers alone.
const MAX_BODY_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PAGES: usize = 100;
/// Junk, deleted and drafts; sent mail stays, because a person's own replies matter.
const SKIPPED_FOLDERS: [&str; 3] = ["junkemail", "deleteditems", "drafts"];

pub enum Provider {
    Gmail,
    ICloud,
    Outlook { client_id: String },
}

pub struct Options {
    pub provider: Provider,
    pub service: String,
    pub login: Option<String>,
    pub text: String,
    pub since: Option<NaiveDate>,
    pub max: usize,
}

struct Line {
    id: String,
    date: DateTime<Utc>,
    name: String,
    address: String,
    to: Vec<String>,
    subject: String,
    snippet: String,
}

/// One match of an IMAP search, before anything of it is downloaded.
struct Hit {
    date: DateTime<Utc>,
    size: u64,
    mailbox: usize,
    uid: u32,
}

struct Folder {
    name: String,
    uid_validity: Option<u32>,
}

pub fn parse_args(args: &[String]) -> Result<Options, &'static str> {
    let (mut provider, mut service, mut login, mut client_id) = (None, None, None, None);
    let (mut text, mut since, mut max) = (None, None, DEFAULT_MAX);
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or(USAGE)?;
        match flag.as_str() {
            "--provider" => provider = Some(value.as_str()),
            "--keychain-service" => service = Some(value.clone()),
            "--login" => login = Some(value.clone()),
            "--client-id" => client_id = Some(value.clone()),
            "--text" => text = Some(value.clone()),
            "--since" => since = Some(fetch_pdfs::parse_day(value).ok_or(USAGE)?),
            "--max" => max = value.parse().map_err(|_| USAGE)?,
            _ => return Err(USAGE),
        }
    }
    let provider = match (provider.ok_or(USAGE)?, client_id) {
        ("gmail", None) => Provider::Gmail,
        ("icloud", None) => Provider::ICloud,
        ("outlook", Some(client_id))
            if login.is_none() && outlook_login::valid_client_id(&client_id) =>
        {
            Provider::Outlook { client_id }
        }
        _ => return Err(USAGE),
    };
    if !(1..=MAX_RESULTS).contains(&max) {
        return Err(USAGE);
    }
    let options = Options {
        provider,
        service: service.ok_or(USAGE)?,
        login,
        text: text.ok_or(USAGE)?,
        since,
        max,
    };
    check_text(&options.text)?;
    Ok(options)
}

/// Refused before any connection: a line break or NUL would end an IMAP command.
pub fn check_text(text: &str) -> Result<(), &'static str> {
    words(text).map(|_| ())
}

/// A message matches when it has every word, in any order and field, as on the phone.
/// Quotes and backslashes are dropped, so no word can leave the quotes it is sent in.
fn words(text: &str) -> Result<Vec<String>, &'static str> {
    let bad = text.chars().count() > MAX_TEXT_CHARS || text.chars().any(char::is_control);
    let words: Vec<String> = text
        .split_whitespace()
        .map(|word| word.replace(['"', '\\'], ""))
        .filter(|word| !word.is_empty())
        .collect();
    if bad || words.is_empty() || words.len() > MAX_WORDS {
        return Err("query_invalid");
    }
    Ok(words)
}

pub async fn main(args: &[String]) -> Result<(), &'static str> {
    let options = parse_args(args)?;
    let mut stdout = std::io::stdout();
    let credential = fetch_pdfs::credential_for(&options.service, options.login.as_deref())?;
    match &options.provider {
        Provider::Gmail => {
            let (host, port) = (imap_readonly::IMAP_HOST, imap_readonly::IMAP_PORT);
            let stream = fetch_pdfs::connect(host, port).await?;
            run_gmail(stream, &credential, &options, &mut stdout).await
        }
        Provider::ICloud => {
            let open = || fetch_pdfs::connect(icloud_mail::IMAP_HOST, icloud_mail::IMAP_PORT);
            run_icloud(open, &credential, &options, &mut stdout).await
        }
        Provider::Outlook { client_id } => {
            let session =
                fetch_pdfs::outlook_session(&options.service, client_id, &credential).await?;
            run_outlook(&session, &options, &mut stdout).await
        }
    }
}

pub async fn run_gmail<S: ImapStream>(
    stream: S,
    credential: &Credential,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    // Quoted, a word is searched as written: no operator in it applies.
    let quoted: Vec<String> = words(&options.text)?
        .iter()
        .map(|word| format!("\"{word}\""))
        .collect();
    let mut query = format!("{} -in:drafts", quoted.join(" "));
    if let Some(since) = options.since {
        query.push_str(&format!(" after:{}", since.format("%Y/%m/%d")));
    }
    let mut mailbox = Mailbox::login(stream, credential).await?;
    let opened = mailbox.open().await?;
    let uids = if query.is_ascii() {
        let quoted = imap_readonly::quote_query(&query)?;
        mailbox.search(&quoted).await?
    } else {
        mailbox.search_utf8("", &[("X-GM-RAW", &query)]).await?
    };
    let folders = [Folder {
        name: opened.name,
        uid_validity: opened.uid_validity,
    }];
    let mut hits = Vec::new();
    collect(&mut mailbox, 0, &uids, &mut hits).await?;
    let returned = emit(&mut mailbox, &folders, hits, 0, options.max, output).await?;
    mailbox.logout().await;
    summary(uids.len(), returned, 0, output)
}

pub async fn run_icloud<S, F, Fut>(
    mut connect: F,
    credential: &Credential,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str>
where
    S: ImapStream,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<S, &'static str>>,
{
    let words = words(&options.text)?;
    let terms: Vec<(&str, &str)> = words.iter().map(|word| ("TEXT", word.as_str())).collect();
    let ascii = words
        .iter()
        .all(|word| word.is_ascii())
        .then(|| {
            words
                .iter()
                .map(|word| Ok(format!("TEXT {}", imap_readonly::quote_query(word)?)))
                .collect::<Result<Vec<_>, &'static str>>()
                .map(|terms| terms.join(" "))
        })
        .transpose()?;
    let since = options
        .since
        .map(|day| format!("SINCE {} ", day.format("%-d-%b-%Y")))
        .unwrap_or_default();
    let (mut mailbox, _) = icloud_mail::sign_in(&mut connect, credential).await?;
    let names = mailbox.mailboxes_without(&[] as &[NameAttribute]).await?;
    let (mut folders, mut hits) = (Vec::new(), Vec::new());
    let (mut matched, mut failed, mut opened) = (0, 0u64, 0u64);

    for name in names {
        let Ok(uid_validity) = mailbox.examine(&name).await else {
            failed += 1;
            continue;
        };
        opened += 1;
        let found = match &ascii {
            Some(criteria) => mailbox.search_by(&format!("{since}{criteria}")).await,
            None => mailbox.search_utf8(&since, &terms).await,
        };
        let Ok(uids) = found else {
            failed += 1;
            continue;
        };
        matched += uids.len();
        collect(&mut mailbox, folders.len(), &uids, &mut hits).await?;
        folders.push(Folder { name, uid_validity });
    }
    if opened == 0 {
        return Err("mailbox_missing");
    }
    if folders.is_empty() {
        return Err("query_invalid");
    }
    // The mailbox left open is the last one that opened, searched or not.
    let selected = usize::MAX;
    let returned = emit(&mut mailbox, &folders, hits, selected, options.max, output).await?;
    mailbox.logout().await;
    summary(matched, returned, failed, output)
}

/// Dates of every match, so that the newest are picked across mailboxes: a UID only says
/// when a message reached its mailbox.
async fn collect<S: ImapStream>(
    mailbox: &mut Mailbox<S>,
    folder: usize,
    uids: &[u32],
    hits: &mut Vec<Hit>,
) -> Result<(), &'static str> {
    for (uid, metadata) in mailbox.metadata_of(uids).await? {
        hits.push(Hit {
            date: internal_date(&metadata.internal_date),
            size: metadata.size,
            mailbox: folder,
            uid,
        });
    }
    Ok(())
}

async fn emit<S: ImapStream>(
    mailbox: &mut Mailbox<S>,
    folders: &[Folder],
    mut hits: Vec<Hit>,
    mut selected: usize,
    max: usize,
    output: &mut (dyn Write + Send),
) -> Result<usize, &'static str> {
    hits.sort_by_key(|hit| (Reverse(hit.date), hit.mailbox, Reverse(hit.uid)));
    let mut seen = HashSet::new();
    for hit in hits {
        if seen.len() == max {
            break;
        }
        let folder = &folders[hit.mailbox];
        if selected != hit.mailbox {
            if mailbox.examine(&folder.name).await? != folder.uid_validity {
                return Err("mailbox_changed");
            }
            selected = hit.mailbox;
        }
        let large = hit.size > MAX_BODY_BYTES;
        let raw = if large {
            mailbox.header(hit.uid).await?
        } else {
            mailbox.message(hit.uid).await?
        };
        let fallback = format!(
            "uid:{}:{}:{}",
            folder.uid_validity.unwrap_or(0),
            hit.uid,
            folder.name
        );
        let line = read_mail(&raw, fallback, hit.date, !large);
        // A message to oneself is in two mailboxes; it is one message.
        if seen.insert(line.id.clone()) {
            print(&line, output)?;
        }
    }
    Ok(seen.len())
}

/// The `Message-ID` is the id when there is one: it survives a move between mailboxes.
fn read_mail(raw: &[u8], fallback: String, date: DateTime<Utc>, with_body: bool) -> Line {
    let mut line = Line {
        id: fallback,
        date,
        name: String::new(),
        address: String::new(),
        to: Vec::new(),
        subject: String::new(),
        snippet: String::new(),
    };
    let Some(message) = MessageParser::default().parse(raw) else {
        return line;
    };
    if let Some(id) = message.message_id() {
        line.id = id.to_string();
    }
    if let Some(from) = message.from().and_then(|from| from.first()) {
        line.name = from.name().unwrap_or_default().to_string();
        line.address = from.address().unwrap_or_default().to_string();
    }
    line.to = message
        .to()
        .into_iter()
        .flat_map(|to| to.iter())
        .filter_map(|address| address.address().map(str::to_string))
        .collect();
    line.subject = message.subject().unwrap_or_default().to_string();
    if with_body {
        line.snippet = snippet(&message.body_text(0).unwrap_or_default());
    }
    line
}

fn snippet(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(MAX_SNIPPET_CHARS).collect()
}

fn internal_date(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_str(value.trim(), "%d-%b-%Y %H:%M:%S %z")
        .map(|date| date.with_timezone(&Utc))
        .unwrap_or_default()
}

fn print(line: &Line, output: &mut (dyn Write + Send)) -> Result<(), &'static str> {
    let value = json!({
        "id": line.id,
        "date": line.date.to_rfc3339_opts(SecondsFormat::Secs, true),
        "from": { "name": line.name, "address": line.address },
        "to": line.to,
        "subject": line.subject,
        "snippet": line.snippet,
    });
    writeln!(output, "{value}").map_err(|_| "output_failed")
}

fn summary(
    matched: usize,
    returned: usize,
    failed: u64,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let value = json!({
        "messages_matched": matched,
        "returned": returned,
        "mailboxes_failed": failed,
    });
    writeln!(output, "{value}").map_err(|_| "output_failed")
}

/// Every word quoted and joined by `AND` inside the quoted `$search` value, so that no
/// KQL operator or property in a word applies.
fn graph_search(text: &str) -> Result<String, &'static str> {
    let quoted: Vec<String> = words(text)?
        .iter()
        .map(|word| format!("\\\"{word}\\\""))
        .collect();
    Ok(format!("\"{}\"", quoted.join(" AND ")))
}

/// Graph does not combine `$search` with `$filter`, so `since` and the folders are
/// applied here.
pub async fn run_outlook(
    session: &Session,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let search = graph_search(&options.text)?;
    let mut skipped = Vec::new();
    for name in SKIPPED_FOLDERS {
        let url = format!("{}/me/mailFolders/{name}?$select=id", session.graph);
        match session.json(&url).await {
            Ok(folder) => skipped.push(folder["id"].as_str().ok_or("provider_error")?.to_string()),
            Err("not_found") => {}
            Err(code) => return Err(code),
        }
    }
    let mut url = format!(
        "{}/me/messages?$search={}&$select=id,receivedDateTime,from,toRecipients,subject,\
         bodyPreview,parentFolderId,isDraft&$top=100",
        session.graph,
        urlencoding::encode(&search)
    );
    let mut lines = Vec::new();
    for _ in 0..MAX_PAGES {
        let page = session.json(&url).await?;
        for message in page["value"].as_array().ok_or("provider_error")? {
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
                lines.sort_by_key(|line| Reverse(line.date));
                for line in lines.iter().take(options.max) {
                    print(line, output)?;
                }
                return summary(lines.len(), lines.len().min(options.max), 0, output);
            }
            // The token only goes to the address it was issued for.
            Some(next) if next.starts_with(&format!("{}/", session.graph)) => {
                url = next.to_string();
            }
            Some(_) => return Err("provider_error"),
        }
    }
    Err("too_many_messages")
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
