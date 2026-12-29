//! `email-mcp search`: finds mail by text, or what arrived since a day, in one account and
//! prints one JSON line per message, newest first. Sign-in and connections are those of
//! `fetch-pdfs`; nothing is marked, moved or sent.

use crate::fetch_pdfs;
use crate::gmail_login;
use crate::icloud_mail;
use crate::imap_readonly;
use crate::keychain;
use crate::outlook_login;
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use serde_json::json;
use std::future::Future;
use std::io::Write;
use std::time::Duration;

pub use crate::mail_search_gmail::run_gmail_api;
pub use crate::mail_search_graph::run_outlook;
pub use crate::mail_search_imap::{run_gmail, run_icloud};

const USAGE: &str = "usage_invalid";
const DEFAULT_MAX: usize = 10;
const MAX_RESULTS: usize = 50;
const MAX_TEXT_CHARS: usize = 200;
const MAX_WORDS: usize = 8;
const MAX_SNIPPET_CHARS: usize = 500;
/// For the connection and for each IMAP command: a silent server ends the run.
const TIMEOUT: Duration = Duration::from_secs(60);

pub enum Provider {
    /// Over IMAP with an app password.
    Gmail,
    /// Over the Gmail API with the grant of `gmail-login`; names the entry of its client.
    GmailApi {
        client_service: String,
    },
    ICloud,
    Outlook {
        client_id: String,
    },
}

pub struct Options {
    pub provider: Provider,
    pub service: String,
    pub login: Option<String>,
    /// Without it, `since` is required and only received mail is listed.
    pub text: Option<String>,
    pub since: Option<NaiveDate>,
    pub max: usize,
    pub timeout: Duration,
}

pub(crate) struct Line {
    pub(crate) id: String,
    pub(crate) date: DateTime<Utc>,
    pub(crate) name: String,
    pub(crate) address: String,
    pub(crate) to: Vec<String>,
    pub(crate) subject: String,
    pub(crate) snippet: String,
}

pub fn parse_args(args: &[String]) -> Result<Options, &'static str> {
    let (mut provider, mut service, mut login, mut client_id) = (None, None, None, None);
    let mut client_service = None;
    let (mut text, mut since, mut max) = (None, None, DEFAULT_MAX);
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or(USAGE)?;
        match flag.as_str() {
            "--provider" => provider = Some(value.as_str()),
            "--keychain-service" => service = Some(value.clone()),
            "--login" => login = Some(value.clone()),
            "--client-id" => client_id = Some(value.clone()),
            "--client-keychain-service" => client_service = Some(value.clone()),
            "--text" => text = Some(value.clone()),
            "--since" => since = Some(fetch_pdfs::parse_day(value).ok_or(USAGE)?),
            "--max" => max = value.parse().map_err(|_| USAGE)?,
            _ => return Err(USAGE),
        }
    }
    let provider = match (provider.ok_or(USAGE)?, client_id) {
        ("gmail", None) => match client_service.take() {
            None => Provider::Gmail,
            // The grant belongs to one account: there is no other name to sign in with.
            Some(client_service) if login.is_none() => Provider::GmailApi { client_service },
            Some(_) => return Err(USAGE),
        },
        ("icloud", None) => Provider::ICloud,
        ("outlook", Some(client_id))
            if login.is_none() && outlook_login::valid_client_id(&client_id) =>
        {
            Provider::Outlook { client_id }
        }
        _ => return Err(USAGE),
    };
    if client_service.is_some() || !(1..=MAX_RESULTS).contains(&max) {
        return Err(USAGE);
    }
    let options = Options {
        provider,
        service: service.ok_or(USAGE)?,
        login,
        text,
        since,
        max,
        timeout: TIMEOUT,
    };
    match &options.text {
        Some(text) => check_text(text)?,
        None if options.since.is_none() => return Err(USAGE),
        None => {}
    }
    Ok(options)
}

/// Refused before any connection: a line break or NUL would end an IMAP command.
pub fn check_text(text: &str) -> Result<(), &'static str> {
    words(text).map(|_| ())
}

/// A message matches when it has every word, in any order and field, as on the phone.
/// Quotes and backslashes are dropped, so no word can leave the quotes it is sent in.
pub(crate) fn words(text: &str) -> Result<Vec<String>, &'static str> {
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

/// A step that outlasts `limit` ends the run: the connection is left mid-command.
pub(crate) async fn within<F: Future>(limit: Duration, step: F) -> Result<F::Output, &'static str> {
    tokio::time::timeout(limit, step)
        .await
        .map_err(|_| "connection_failed")
}

pub async fn main(args: &[String]) -> Result<(), &'static str> {
    let options = parse_args(args)?;
    let mut stdout = std::io::stdout();
    let credential = fetch_pdfs::credential_for(&options.service, options.login.as_deref())?;
    match &options.provider {
        Provider::Gmail => {
            let (host, port) = (imap_readonly::IMAP_HOST, imap_readonly::IMAP_PORT);
            let stream = within(options.timeout, fetch_pdfs::connect(host, port)).await??;
            run_gmail(stream, &credential, &options, &mut stdout).await
        }
        Provider::GmailApi { client_service } => {
            let client = gmail_login::load_client(client_service, &keychain::SystemSecurity)?;
            let at = gmail_login::Endpoints::google()?;
            let http = outlook_login::http()?;
            let session = gmail_login::renew(&http, &at, &client, &credential).await?;
            run_gmail_api(&session, &options, &mut stdout).await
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

pub(crate) fn snippet(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(MAX_SNIPPET_CHARS).collect()
}

pub(crate) fn print(line: &Line, output: &mut (dyn Write + Send)) -> Result<(), &'static str> {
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

/// `complete` is false when part of the account was not searched.
pub(crate) fn summary(
    matched: usize,
    returned: usize,
    failed: u64,
    complete: bool,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let value = json!({
        "messages_matched": matched,
        "returned": returned,
        "mailboxes_failed": failed,
        "complete": complete,
    });
    writeln!(output, "{value}").map_err(|_| "output_failed")
}
