//! The walk of `fetch-pdfs` over an account read through its provider's API: messages by
//! second of arrival, which is what the cursor marks.

use crate::fetch_cursor::{Cursor, Scope, Walk};
use crate::fetch_pdfs::{self, Options, Totals};
use crate::keychain::Credential;
use crate::pdf_parts;
use std::collections::BTreeMap;
use std::io::Write;

/// Mail newer than this waits for the next run: one that is still being delivered could
/// otherwise land behind the mark.
pub const SETTLING_SECONDS: i64 = 300;
/// Dates have no UIDVALIDITY to go with them; they never start over.
pub const DATES_VALIDITY: u32 = 1;

pub struct Found {
    pub id: String,
    pub date: String,
}

pub type Arrivals = BTreeMap<u32, Vec<Found>>;

pub trait Reader {
    /// One message as it was sent. `None` when it is over the size limit.
    async fn raw(&self, id: &str) -> Result<Option<Vec<u8>>, &'static str>;
}

pub async fn save(
    reader: &impl Reader,
    arrivals: &Arrivals,
    mut cursor: Option<Cursor>,
    scope: &Scope<'_>,
    credential: &Credential,
    options: &Options,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let matched: usize = arrivals.values().map(Vec::len).sum();
    let newest_first = arrivals.keys().rev().copied().collect();
    let mut walk = Walk::new(cursor.as_ref(), scope, Some(DATES_VALIDITY), newest_first)?;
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
                save_message(reader, found, credential, options, &mut totals, output).await?;
        }
        walk.done(fetch_pdfs::writable(&mut cursor, options), second, settled)?;
    }
    totals.held = walk.held();
    totals.finish(matched, cursor.is_some(), output)
}

async fn save_message(
    reader: &impl Reader,
    found: &Found,
    credential: &Credential,
    options: &Options,
    totals: &mut Totals,
    output: &mut (dyn Write + Send),
) -> Result<bool, &'static str> {
    let raw = match reader.raw(&found.id).await {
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
