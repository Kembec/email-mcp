//! `email-mcp fetch-pdfs`: saves the PDF attachments matched by a Gmail search.

use crate::attachments::{self, MAX_ATTACHMENT_BYTES};
use crate::gmail_imap::{self, ImapStream, Mailbox};
use crate::keychain::{self, Credential};
use crate::pdf_parts::{self, Candidate};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

const DEFAULT_MAX: usize = 50;
const MAX_MESSAGES: usize = 200;
const MAX_MESSAGE_BYTES: u64 = 35 * 1024 * 1024;

pub struct Options {
    pub service: String,
    pub query: String,
    pub out: PathBuf,
    pub max: usize,
    pub list_only: bool,
}

#[derive(Default)]
struct Totals {
    saved: u64,
    already_saved: u64,
    skipped: u64,
}

pub fn parse_args(args: &[String]) -> Result<Options, &'static str> {
    const USAGE: &str = "usage_invalid";
    let (mut service, mut query, mut out) = (None, None, None);
    let (mut max, mut list_only) = (DEFAULT_MAX, false);
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        if flag == "--list" {
            list_only = true;
            continue;
        }
        let value = rest.next().ok_or(USAGE)?;
        match flag.as_str() {
            "--keychain-service" => service = Some(value.clone()),
            "--query" => query = Some(value.clone()),
            "--out" => out = Some(PathBuf::from(value)),
            "--max" => max = value.parse().map_err(|_| USAGE)?,
            _ => return Err(USAGE),
        }
    }
    let options = Options {
        service: service.ok_or(USAGE)?,
        query: query.ok_or(USAGE)?,
        out: out.ok_or(USAGE)?,
        max,
        list_only,
    };
    if !(1..=MAX_MESSAGES).contains(&options.max) {
        return Err(USAGE);
    }
    attachments::check_directory(&options.out).map_err(|_| "out_invalid")?;
    Ok(options)
}

pub async fn main(args: &[String]) -> Result<(), &'static str> {
    let options = parse_args(args)?;
    gmail_imap::quote_query(&options.query)?;
    let credential = keychain::load(&options.service, &keychain::SystemSecurity)?;
    let stream = crate::icloud::tls_connect(gmail_imap::IMAP_HOST, gmail_imap::IMAP_PORT)
        .await
        .map_err(|_| "connection_failed")?;
    run(stream, &credential, &options, &mut std::io::stdout()).await
}

pub async fn run<S: ImapStream>(
    stream: S,
    credential: &Credential,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let query = gmail_imap::quote_query(&options.query)?;
    let mut mailbox = Mailbox::login(stream, credential).await?;
    mailbox.open().await?;
    let uids = mailbox.search(&query).await?;
    let mut totals = Totals::default();

    for &uid in uids.iter().take(options.max) {
        let metadata = mailbox.metadata(uid).await?;
        if metadata.size > MAX_MESSAGE_BYTES {
            totals.skipped += 1;
            continue;
        }
        let raw = mailbox.message(uid).await?;
        let Some(mail) = pdf_parts::parse(&raw) else {
            totals.skipped += 1;
            continue;
        };
        let date = iso_date(&metadata.internal_date);
        for candidate in &mail.candidates {
            let digest: String = Sha256::digest(&candidate.data)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let file_name = target_name(&date, &digest, candidate, credential);
            let status = store(options, &file_name, &candidate.data)?;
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
    }
    mailbox.logout().await;

    let summary = json!({
        "messages_matched": uids.len(),
        "saved": totals.saved,
        "already_saved": totals.already_saved,
        "skipped": totals.skipped,
    });
    writeln!(output, "{summary}").map_err(|_| "output_failed")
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
    if !data.starts_with(b"%PDF-") {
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

fn same_content(path: &Path, data: &[u8]) -> bool {
    std::fs::read(path).is_ok_and(|found| found == data)
}
