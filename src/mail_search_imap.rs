//! The Gmail and iCloud side of `search`.

use crate::icloud_mail;
use crate::imap_readonly::{self, ImapStream, Mailbox};
use crate::keychain::Credential;
use crate::mail_search::{print, snippet, summary, within, words, Line, Options};
use async_imap::imap_proto::NameAttribute;
use chrono::{DateTime, NaiveDate, Utc};
use mail_parser::MessageParser;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::future::Future;
use std::io::Write;
use std::time::Duration;

/// A larger message is listed from its headers alone.
const MAX_BODY_BYTES: u64 = 2 * 1024 * 1024;
/// As many as one `metadata_of` command takes, so that each has its own time limit.
const DATES_PER_COMMAND: usize = 200;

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

enum Criteria {
    Plain(String),
    /// What precedes the values, then each key with its value.
    Utf8(String, Vec<(&'static str, String)>),
}

pub async fn run_gmail<S: ImapStream>(
    stream: S,
    credential: &Credential,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let criteria = gmail_criteria(options)?;
    let limit = options.timeout;
    let mut mailbox = within(limit, Mailbox::login(stream, credential)).await??;
    let all = within(limit, mailbox.all_mailbox()).await??;
    // Without All Mail, archived mail with no label is out of reach.
    let whole = all.is_some();
    let names = match all {
        Some(name) => vec![name],
        None => listed(&mut mailbox, options).await?,
    };
    run_search(mailbox, names, &criteria, whole, options, output).await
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
    let criteria = icloud_criteria(options)?;
    let signed_in = icloud_mail::sign_in(&mut connect, credential);
    let (mut mailbox, _) = within(options.timeout, signed_in).await??;
    let names = listed(&mut mailbox, options).await?;
    run_search(mailbox, names, &criteria, true, options, output).await
}

/// Every mailbox but junk, trash and drafts; sent mail only when searching for text.
async fn listed<S: ImapStream>(
    mailbox: &mut Mailbox<S>,
    options: &Options,
) -> Result<Vec<String>, &'static str> {
    let also: &[NameAttribute<'static>] = match options.text {
        Some(_) => &[],
        None => &[NameAttribute::Sent],
    };
    within(options.timeout, mailbox.mailboxes_without(also)).await?
}

fn gmail_criteria(options: &Options) -> Result<Criteria, &'static str> {
    let query = gmail_query(options, |day| day.format("%Y/%m/%d").to_string())?;
    Ok(if query.is_ascii() {
        Criteria::Plain(format!("X-GM-RAW {}", imap_readonly::quote_query(&query)?))
    } else {
        Criteria::Utf8(String::new(), vec![("X-GM-RAW", query)])
    })
}

/// What a search means in Gmail's own syntax. `day` writes the value of `after:`.
pub(crate) fn gmail_query(
    options: &Options,
    day: fn(NaiveDate) -> String,
) -> Result<String, &'static str> {
    let mut query = match &options.text {
        // Quoted, a word is searched as written: no operator in it applies.
        Some(text) => {
            let quoted: Vec<String> = words(text)?
                .iter()
                .map(|word| format!("\"{word}\""))
                .collect();
            format!("{} -in:drafts", quoted.join(" "))
        }
        None if options.since.is_none() => return Err("usage_invalid"),
        None => "-in:drafts -in:sent".to_string(),
    };
    if let Some(since) = options.since {
        query.push_str(&format!(" after:{}", day(since)));
    }
    Ok(query)
}

fn icloud_criteria(options: &Options) -> Result<Criteria, &'static str> {
    let since = options
        .since
        .map(|day| format!("SINCE {}", day.format("%-d-%b-%Y")));
    let Some(text) = &options.text else {
        return since.map(Criteria::Plain).ok_or("usage_invalid");
    };
    let words = words(text)?;
    let mut head = since.map(|since| format!("{since} ")).unwrap_or_default();
    if words.iter().all(|word| word.is_ascii()) {
        let terms = words
            .iter()
            .map(|word| Ok(format!("TEXT {}", imap_readonly::quote_query(word)?)))
            .collect::<Result<Vec<_>, &'static str>>()?;
        head.push_str(&terms.join(" "));
        return Ok(Criteria::Plain(head));
    }
    let terms = words.into_iter().map(|word| ("TEXT", word)).collect();
    Ok(Criteria::Utf8(head, terms))
}

async fn search_open<S: ImapStream>(
    mailbox: &mut Mailbox<S>,
    criteria: &Criteria,
    limit: Duration,
) -> Result<Result<Vec<u32>, &'static str>, &'static str> {
    match criteria {
        Criteria::Plain(criteria) => within(limit, mailbox.search_by(criteria)).await,
        Criteria::Utf8(head, terms) => {
            let terms: Vec<(&str, &str)> = terms
                .iter()
                .map(|(key, value)| (*key, value.as_str()))
                .collect();
            within(limit, mailbox.search_utf8(head, &terms)).await
        }
    }
}

/// Searches each mailbox and prints the newest matches of all of them. `whole` is false
/// when the listed mailboxes are not the whole account.
async fn run_search<S: ImapStream>(
    mut mailbox: Mailbox<S>,
    names: Vec<String>,
    criteria: &Criteria,
    whole: bool,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let limit = options.timeout;
    let (mut folders, mut hits) = (Vec::new(), Vec::new());
    let (mut matched, mut failed, mut opened) = (0, 0u64, 0u64);
    // The folder left open, when it is one of `folders`.
    let mut selected = usize::MAX;

    for name in names {
        selected = usize::MAX;
        let Ok(uid_validity) = within(limit, mailbox.examine(&name)).await? else {
            failed += 1;
            continue;
        };
        opened += 1;
        let Ok(uids) = search_open(&mut mailbox, criteria, limit).await? else {
            failed += 1;
            continue;
        };
        matched += uids.len();
        selected = folders.len();
        collect(&mut mailbox, selected, &uids, limit, &mut hits).await?;
        folders.push(Folder { name, uid_validity });
    }
    if opened == 0 {
        return Err("mailbox_missing");
    }
    if folders.is_empty() {
        return Err("query_invalid");
    }
    let returned = emit(&mut mailbox, &folders, hits, selected, options, output).await?;
    // Everything is printed: a server that does not answer the goodbye changes nothing.
    let _ = within(limit, mailbox.logout()).await;
    let complete = whole && failed == 0;
    summary(matched, returned, failed, complete, output)
}

/// Dates of every match, so that the newest are picked across mailboxes: a UID only says
/// when a message reached its mailbox.
async fn collect<S: ImapStream>(
    mailbox: &mut Mailbox<S>,
    folder: usize,
    uids: &[u32],
    limit: Duration,
    hits: &mut Vec<Hit>,
) -> Result<(), &'static str> {
    for chunk in uids.chunks(DATES_PER_COMMAND) {
        for (uid, metadata) in within(limit, mailbox.metadata_of(chunk)).await?? {
            hits.push(Hit {
                date: internal_date(&metadata.internal_date),
                size: metadata.size,
                mailbox: folder,
                uid,
            });
        }
    }
    Ok(())
}

async fn emit<S: ImapStream>(
    mailbox: &mut Mailbox<S>,
    folders: &[Folder],
    mut hits: Vec<Hit>,
    mut selected: usize,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<usize, &'static str> {
    hits.sort_by_key(|hit| (Reverse(hit.date), hit.mailbox, Reverse(hit.uid)));
    let mut seen = HashSet::new();
    for hit in hits {
        if seen.len() == options.max {
            break;
        }
        let folder = &folders[hit.mailbox];
        if selected != hit.mailbox {
            if within(options.timeout, mailbox.examine(&folder.name)).await?? != folder.uid_validity
            {
                return Err("mailbox_changed");
            }
            selected = hit.mailbox;
        }
        let large = hit.size > MAX_BODY_BYTES;
        let raw = if large {
            within(options.timeout, mailbox.header(hit.uid)).await??
        } else {
            within(options.timeout, mailbox.message(hit.uid)).await??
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
pub(crate) fn read_mail(
    raw: &[u8],
    fallback: String,
    date: DateTime<Utc>,
    with_body: bool,
) -> Line {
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

fn internal_date(value: &str) -> DateTime<Utc> {
    DateTime::parse_from_str(value.trim(), "%d-%b-%Y %H:%M:%S %z")
        .map(|date| date.with_timezone(&Utc))
        .unwrap_or_default()
}
