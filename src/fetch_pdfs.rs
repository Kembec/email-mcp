//! `email-mcp fetch-pdfs`: saves the PDF attachments matched by a mail search.

use crate::attachments::{self, MAX_ATTACHMENT_BYTES};
use crate::fetch_cursor::{Cursor, Scope, Walk};
use crate::gmail_login;
use crate::gmail_mail;
use crate::icloud_mail;
use crate::imap_readonly::{self, ImapStream, Mailbox};
use crate::keychain::{self, Credential};
use crate::outlook_login::{self, Endpoints, Session};
use crate::outlook_mail;
use crate::pdf_parts::{self, Candidate, ParsedMail};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

const DEFAULT_MAX: usize = 50;
const MAX_MESSAGES: usize = 200;
const MAX_SENDERS: usize = 20;
pub const MAX_MESSAGE_BYTES: u64 = 35 * 1024 * 1024;

/// Which account is read and how its messages are chosen.
pub enum Source {
    Gmail {
        query: String,
    },
    /// Over the Gmail API with the grant of `gmail-login`; names the entry of its client.
    GmailApi {
        query: String,
        client_service: String,
    },
    ICloud {
        since: chrono::NaiveDate,
        from: Vec<String>,
    },
    Outlook {
        since: chrono::NaiveDate,
        from: Vec<String>,
        client_id: String,
    },
}

pub struct Options {
    pub service: String,
    /// Signs in with this name instead of the account of the keychain entry.
    pub login: Option<String>,
    pub source: Source,
    pub out: PathBuf,
    pub max: usize,
    pub list_only: bool,
    pub cursor: Option<PathBuf>,
}

#[derive(Default)]
pub struct Totals {
    pub saved: u64,
    pub already_saved: u64,
    pub skipped: u64,
    /// A name conflict stopped a cursor's mark.
    pub held: bool,
    /// Past the mark but over `--max`; reported only with a cursor.
    pub left: usize,
}

pub fn parse_args(args: &[String]) -> Result<Options, &'static str> {
    const USAGE: &str = "usage_invalid";
    let (mut service, mut query, mut out, mut cursor) = (None, None, None, None);
    let (mut login, mut client_id, mut client_service) = (None, None, None);
    let (mut max, mut list_only) = (DEFAULT_MAX, false);
    let (mut provider, mut since, mut from) = (None, None, Vec::new());
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        if flag == "--list" {
            list_only = true;
            continue;
        }
        let value = rest.next().ok_or(USAGE)?;
        match flag.as_str() {
            "--keychain-service" => service = Some(value.clone()),
            "--login" => login = Some(value.clone()),
            "--client-id" => client_id = Some(value.clone()),
            "--client-keychain-service" => client_service = Some(value.clone()),
            "--query" => query = Some(value.clone()),
            "--provider" => provider = Some(value.as_str()),
            "--since" => since = Some(parse_day(value).ok_or(USAGE)?),
            "--from" => from.push(value.clone()),
            "--out" => out = Some(PathBuf::from(value)),
            "--cursor" => cursor = Some(PathBuf::from(value)),
            "--max" => max = value.parse().map_err(|_| USAGE)?,
            _ => return Err(USAGE),
        }
    }
    let provider = provider.unwrap_or("gmail");
    if (provider == "outlook") != client_id.is_some() {
        return Err(USAGE);
    }
    let source = match provider {
        "gmail" if since.is_none() && from.is_empty() => {
            let query = query.ok_or(USAGE)?;
            match client_service.take() {
                None => Source::Gmail { query },
                // The grant belongs to one account: there is no other name to sign in with.
                Some(client_service) if login.is_none() => Source::GmailApi {
                    query,
                    client_service,
                },
                Some(_) => return Err(USAGE),
            }
        }
        "icloud" if query.is_none() && from.len() <= MAX_SENDERS => Source::ICloud {
            since: since.ok_or(USAGE)?,
            from,
        },
        "outlook" if query.is_none() && login.is_none() && from.len() <= MAX_SENDERS => {
            Source::Outlook {
                since: since.ok_or(USAGE)?,
                from,
                client_id: client_id
                    .filter(|id| outlook_login::valid_client_id(id))
                    .ok_or(USAGE)?,
            }
        }
        _ => return Err(USAGE),
    };
    let options = Options {
        service: service.ok_or(USAGE)?,
        login,
        source,
        out: out.ok_or(USAGE)?,
        max,
        list_only,
        cursor,
    };
    if client_service.is_some() || !(1..=MAX_MESSAGES).contains(&options.max) {
        return Err(USAGE);
    }
    attachments::check_directory(&options.out).map_err(|_| "out_invalid")?;
    Ok(options)
}

pub async fn main(args: &[String]) -> Result<(), &'static str> {
    let options = parse_args(args)?;
    let mut stdout = std::io::stdout();
    match &options.source {
        Source::Gmail { query } => {
            imap_readonly::quote_query(query)?;
            let credential = credential_for(&options.service, options.login.as_deref())?;
            let stream = connect(imap_readonly::IMAP_HOST, imap_readonly::IMAP_PORT).await?;
            run(stream, &credential, &options, &mut stdout).await
        }
        Source::GmailApi {
            query,
            client_service,
        } => {
            let credential = credential_for(&options.service, None)?;
            let session = gmail_session(client_service, &credential).await?;
            gmail_mail::run(&session, &credential, query, &options, &mut stdout).await
        }
        Source::ICloud { since, from } => {
            let criteria = icloud_mail::criteria(*since, from)?;
            let credential = credential_for(&options.service, options.login.as_deref())?;
            let open = || connect(icloud_mail::IMAP_HOST, icloud_mail::IMAP_PORT);
            icloud_mail::run(open, &credential, &criteria, &options, &mut stdout).await
        }
        Source::Outlook {
            since,
            from,
            client_id,
        } => {
            outlook_mail::criteria(*since, from)?;
            let credential = credential_for(&options.service, options.login.as_deref())?;
            let session = outlook_session(&options.service, client_id, &credential).await?;
            outlook_mail::run(&session, &credential, *since, from, &options, &mut stdout).await
        }
    }
}

pub(crate) fn credential_for(
    service: &str,
    login: Option<&str>,
) -> Result<Credential, &'static str> {
    let mut credential = keychain::load(service, &keychain::SystemSecurity)?;
    if let Some(login) = login {
        credential.account = login.to_string();
    }
    Ok(credential)
}

pub(crate) async fn gmail_session(
    client_service: &str,
    credential: &Credential,
) -> Result<Session, &'static str> {
    let client = gmail_login::load_client(client_service, &keychain::SystemSecurity)?;
    let google = gmail_login::Endpoints::google()?;
    gmail_login::renew(&outlook_login::http()?, &google, &client, credential).await
}

/// Renews the saved grant; its replacement goes back to the same keychain entry.
pub(crate) async fn outlook_session(
    service: &str,
    client_id: &str,
    credential: &Credential,
) -> Result<Session, &'static str> {
    let save = |token: &str| keychain::store(service, &credential.account, token);
    let http = outlook_login::http()?;
    let microsoft = Endpoints::microsoft();
    outlook_login::renew(&http, &microsoft, client_id, credential, &save).await
}

pub(crate) async fn connect(
    host: &'static str,
    port: u16,
) -> Result<impl ImapStream, &'static str> {
    crate::icloud::tls_connect(host, port)
        .await
        .map_err(|_| "connection_failed")
}

/// The Gmail flow.
pub async fn run<S: ImapStream>(
    stream: S,
    credential: &Credential,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let Source::Gmail { query } = &options.source else {
        return Err("usage_invalid");
    };
    let typed = query;
    let query = imap_readonly::quote_query(typed)?;
    let mut cursor = open_cursor(options)?;
    let mut mailbox = Mailbox::login(stream, credential).await?;
    let opened = mailbox.open().await?;
    let uids = mailbox.search(typed).await?;
    let matched = uids.len();
    let mut totals = Totals::default();
    let scope = Scope {
        host: imap_readonly::IMAP_HOST,
        account: &credential.account,
        mailbox: &opened.name,
        criteria: &query,
        out: &options.out,
    };
    let mut walk = Walk::new(cursor.as_ref(), &scope, opened.uid_validity, uids)?;
    let batch: Vec<u32> = walk.uids.iter().copied().take(options.max).collect();
    totals.left = walk.uids.len() - batch.len();

    for uid in batch {
        let settled =
            save_message(&mut mailbox, uid, credential, options, &mut totals, output).await?;
        walk.done(writable(&mut cursor, options), uid, settled)?;
    }
    totals.held = walk.held();
    mailbox.logout().await;

    totals.finish(matched, cursor.is_some(), output)
}

impl Totals {
    pub fn finish(
        &self,
        matched: usize,
        with_cursor: bool,
        output: &mut (dyn Write + Send),
    ) -> Result<(), &'static str> {
        let mut summary = json!({
            "messages_matched": matched,
            "saved": self.saved,
            "already_saved": self.already_saved,
            "skipped": self.skipped,
        });
        if with_cursor {
            summary["unread_left"] = json!(self.left);
        }
        writeln!(output, "{summary}").map_err(|_| "output_failed")?;
        self.outcome()
    }

    /// A message skipped whole is named, because a cursor will not come back to it.
    pub fn skip_message(
        &mut self,
        date: &str,
        bytes: Option<u64>,
        status: &str,
        output: &mut (dyn Write + Send),
    ) -> Result<(), &'static str> {
        self.skipped += 1;
        let line = json!({ "date": date, "bytes": bytes, "status": status });
        writeln!(output, "{line}").map_err(|_| "output_failed")
    }

    /// The error a run ends with after its summary, if any.
    pub fn outcome(&self) -> Result<(), &'static str> {
        if self.held {
            return Err("name_conflict");
        }
        Ok(())
    }
}

pub fn open_cursor(options: &Options) -> Result<Option<Cursor>, &'static str> {
    options.cursor.as_deref().map(Cursor::open).transpose()
}

/// `--list` saves nothing, so it must not mark anything as read.
pub fn writable<'a>(cursor: &'a mut Option<Cursor>, options: &Options) -> Option<&'a mut Cursor> {
    cursor.as_mut().filter(|_| !options.list_only)
}

/// Downloads one message of the open mailbox and stores its PDF attachments. `false` when
/// one of them could not be kept because another file has its name.
pub async fn save_message<S: ImapStream>(
    mailbox: &mut Mailbox<S>,
    uid: u32,
    credential: &Credential,
    options: &Options,
    totals: &mut Totals,
    output: &mut (dyn Write + Send),
) -> Result<bool, &'static str> {
    let metadata = mailbox.metadata(uid).await?;
    let date = iso_date(&metadata.internal_date);
    let size = Some(metadata.size);
    if metadata.size > MAX_MESSAGE_BYTES {
        totals.skip_message(&date, size, "message_too_large", output)?;
        return Ok(true);
    }
    let raw = mailbox.message(uid).await?;
    let Some(mail) = pdf_parts::parse(&raw) else {
        totals.skip_message(&date, size, "message_unreadable", output)?;
        return Ok(true);
    };
    save_candidates(&mail, &date, credential, options, totals, output)
}

/// Stores the PDFs of one message, with one line for each. `false` as in `save_message`.
pub fn save_candidates(
    mail: &ParsedMail,
    date: &str,
    credential: &Credential,
    options: &Options,
    totals: &mut Totals,
    output: &mut (dyn Write + Send),
) -> Result<bool, &'static str> {
    let mut settled = true;
    for candidate in &mail.candidates {
        let digest: String = Sha256::digest(&candidate.data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let file_name = target_name(date, &digest, candidate, credential);
        let status = store(options, &file_name, &candidate.data)?;
        settled &= status != "name_conflict";
        match status {
            "saved" => totals.saved += 1,
            "already_saved" => totals.already_saved += 1,
            "listed" => {}
            _ => totals.skipped += 1,
        }
        let line = json!({
            "date": date,
            "sender_domain": mail.sender_domain,
            "file_name": file_name,
            "bytes": candidate.data.len(),
            "sha256": digest,
            "encrypted": candidate.data.windows(8).any(|w| w == b"/Encrypt"),
            "status": status,
        });
        writeln!(output, "{line}").map_err(|_| "output_failed")?;
    }
    Ok(settled)
}

pub(crate) fn parse_day(value: &str) -> Option<chrono::NaiveDate> {
    let shaped = value.len() == 10 && value.bytes().all(|b| b.is_ascii_digit() || b == b'-');
    shaped
        .then(|| chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").ok())
        .flatten()
}

fn iso_date(internal_date: &str) -> String {
    let day = internal_date.trim().split(' ').next().unwrap_or("");
    chrono::NaiveDate::parse_from_str(day, "%d-%b-%Y")
        .map(|date| date.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|_| "0000-00-00".to_string())
}

/// `<date>-<sha8>-<sender's name>`, with the credential blanked out in case the
/// sender put the address in the name.
fn target_name(date: &str, digest: &str, candidate: &Candidate, credential: &Credential) -> String {
    let mut name = attachments::sanitize_file_name(&candidate.name);
    for secret in [&credential.account, &credential.password] {
        let needle = attachments::sanitize_file_name(secret).to_ascii_lowercase();
        while let Some(at) = name.to_ascii_lowercase().find(&needle) {
            name.replace_range(at..at + needle.len(), "_");
        }
    }
    if !pdf_parts::has_pdf_extension(&name) {
        name.push_str(".pdf");
    }
    attachments::sanitize_file_name(&format!("{date}-{}-{name}", &digest[..8]))
}

fn store(options: &Options, file_name: &str, data: &[u8]) -> Result<&'static str, &'static str> {
    if !has_pdf_header(data) {
        return Ok("not_pdf");
    }
    if data.len() as u64 > MAX_ATTACHMENT_BYTES {
        return Ok("too_large");
    }
    let path = options.out.join(file_name);
    if let Ok(existing) = std::fs::symlink_metadata(&path) {
        return Ok(if existing.is_file() && same_content(&path, data) {
            "already_saved"
        } else {
            "name_conflict"
        });
    }
    if options.list_only {
        return Ok("listed");
    }
    attachments::save(&options.out, file_name, data, MAX_ATTACHMENT_BYTES)
        .map_err(|_| "write_failed")?;
    Ok("saved")
}

/// Readers accept the header anywhere in the first 1024 bytes, and some banks
/// put a few bytes before it.
fn has_pdf_header(data: &[u8]) -> bool {
    let start = &data[..data.len().min(1024)];
    start.windows(5).any(|window| window == b"%PDF-")
}

fn same_content(path: &Path, data: &[u8]) -> bool {
    std::fs::read(path).is_ok_and(|found| found == data)
}
