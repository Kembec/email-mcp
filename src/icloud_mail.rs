//! What is specific to reading PDFs from iCloud Mail: its search criteria, its
//! login name, the walk over its mailboxes and which messages are worth
//! downloading. It has no `\All` mailbox and no `X-GM-RAW`.

use crate::fetch_cursor::{Scope, Walk};
use crate::fetch_pdfs::{self, Options, Totals};
use crate::imap_readonly::{self, ImapStream, Mailbox};
use crate::keychain::Credential;
use crate::pdf_parts;
use async_imap::imap_proto::BodyStructure;
use serde_json::json;
use std::future::Future;
use std::io::Write;

pub const IMAP_HOST: &str = "imap.mail.me.com";
pub const IMAP_PORT: u16 = 993;

/// `SINCE <day>`, narrowed to any of the senders when some are given.
pub fn criteria(since: chrono::NaiveDate, from: &[String]) -> Result<String, &'static str> {
    let mut senders: Option<String> = None;
    for text in from.iter().rev() {
        let term = format!("FROM {}", imap_readonly::quote_query(text)?);
        senders = Some(match senders {
            Some(rest) => format!("OR {term} {rest}"),
            None => term,
        });
    }
    let since = format!("SINCE {}", since.format("%-d-%b-%Y"));
    Ok(match senders {
        Some(senders) => format!("{since} {senders}"),
        None => since,
    })
}

const APPLE_DOMAINS: [&str; 3] = ["icloud.com", "me.com", "mac.com"];

/// The name Apple asks for: the part before the `@`. An address on the owner's
/// own domain has none, because its short name can be someone else's account.
fn short_name(address: &str) -> Option<&str> {
    let (name, domain) = address.split_once('@')?;
    APPLE_DOMAINS
        .iter()
        .any(|apple| domain.eq_ignore_ascii_case(apple))
        .then_some(name)
}

/// Signs in with the short name when there is one, and once more with the whole
/// address. Returns the name that worked.
pub(crate) async fn sign_in<'a, S, F, Fut>(
    connect: &mut F,
    credential: &'a Credential,
) -> Result<(Mailbox<S>, &'a str), &'static str>
where
    S: ImapStream,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<S, &'static str>>,
{
    let full = credential.account.as_str();
    if let Some(short) = short_name(full) {
        let first = Mailbox::login_as(connect().await?, short, &credential.password).await;
        if let Ok(mailbox) = first {
            return Ok((mailbox, short));
        }
    }
    let mailbox = Mailbox::login_as(connect().await?, full, &credential.password).await?;
    Ok((mailbox, full))
}

pub async fn run<S, F, Fut>(
    mut connect: F,
    credential: &Credential,
    criteria: &str,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str>
where
    S: ImapStream,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<S, &'static str>>,
{
    let mut cursor = fetch_pdfs::open_cursor(options)?;
    let (mut mailbox, user) = sign_in(&mut connect, credential).await?;
    let names = mailbox.received_mailboxes().await?;
    let mut totals = Totals::default();
    let (mut matched, mut failed, mut opened, mut searched) = (0, 0u64, 0u64, 0u64);
    let mut remaining = options.max;

    for name in &names {
        let Ok(uid_validity) = mailbox.examine(name).await else {
            failed += 1;
            continue;
        };
        opened += 1;
        let Ok(uids) = mailbox.search_by(criteria).await else {
            failed += 1;
            continue;
        };
        searched += 1;
        matched += uids.len();
        let scope = Scope {
            host: IMAP_HOST,
            account: &credential.account,
            mailbox: name,
            criteria,
            out: &options.out,
        };
        let mut walk = Walk::new(cursor.as_ref(), &scope, uid_validity, uids)?;
        let batch: Vec<u32> = walk.uids.iter().copied().take(remaining).collect();
        totals.left += walk.uids.len() - batch.len();
        remaining -= batch.len();
        for uid in batch {
            match mailbox.inspect(uid, may_hold_pdf).await {
                Ok(Some(false)) => {
                    walk.done(fetch_pdfs::writable(&mut cursor, options), uid, true)?;
                    continue;
                }
                Ok(_) => {}
                // A structure that cannot be parsed leaves the connection
                // unusable: start over and download the message.
                Err(_) => {
                    mailbox =
                        Mailbox::login_as(connect().await?, user, &credential.password).await?;
                    if mailbox.examine(name).await? != uid_validity {
                        return Err("mailbox_changed");
                    }
                }
            }
            let settled = fetch_pdfs::save_message(
                &mut mailbox,
                uid,
                credential,
                options,
                &mut totals,
                output,
            )
            .await?;
            walk.done(fetch_pdfs::writable(&mut cursor, options), uid, settled)?;
        }
        totals.held |= walk.held();
    }
    mailbox.logout().await;
    if opened == 0 {
        return Err("mailbox_missing");
    }
    if searched == 0 {
        return Err("query_invalid");
    }

    let mut summary = json!({
        "messages_matched": matched,
        "saved": totals.saved,
        "already_saved": totals.already_saved,
        "skipped": totals.skipped,
        "mailboxes_failed": failed,
    });
    if cursor.is_some() {
        summary["unread_left"] = json!(totals.left);
    }
    writeln!(output, "{summary}").map_err(|_| "output_failed")?;
    totals.outcome()
}

/// Whether any part is a PDF, is named like one, is an attached message, or has
/// an encoded name that cannot be judged from here.
pub fn may_hold_pdf(structure: &BodyStructure<'_>) -> bool {
    let common = match structure {
        BodyStructure::Multipart { bodies, .. } => return bodies.iter().any(may_hold_pdf),
        BodyStructure::Message { .. } => return true,
        BodyStructure::Basic { common, .. } => common,
        BodyStructure::Text { common, .. } => common,
    };
    let is = |found: &str, wanted: &str| found.eq_ignore_ascii_case(wanted);
    let kind = &common.ty;
    if (is(&kind.ty, "application") && is(&kind.subtype, "pdf"))
        || (is(&kind.ty, "message") && is(&kind.subtype, "rfc822"))
    {
        return true;
    }
    let disposition = common.disposition.as_ref().and_then(|d| d.params.as_ref());
    [kind.params.as_ref(), disposition]
        .into_iter()
        .flatten()
        .flatten()
        .any(|(key, value)| {
            let names_file = ["name", "filename"].iter().any(|k| is(key, k));
            let encoded = key.contains('*') || value.contains("=?");
            encoded || (names_file && pdf_parts::has_pdf_extension(value))
        })
}
