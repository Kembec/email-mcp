//! Read-only Gmail and iCloud access over IMAP: LOGIN, LIST, EXAMINE, UID SEARCH, UID FETCH
//! with PEEK and LOGOUT. Nothing here can change a mailbox or send mail.
//!
//! Server text is never propagated: it could echo the credential.

use crate::keychain::Credential;
use async_imap::imap_proto::{
    AttributeValue, BodyStructure, MailboxDatum, NameAttribute, Response, ResponseCode, Status,
};
use async_imap::Session;
use std::fmt::Debug;
use tokio::io::{AsyncRead, AsyncWrite};

pub const IMAP_HOST: &str = "imap.gmail.com";
pub const IMAP_PORT: u16 = 993;
const FETCH_FAILED: &str = "fetch_failed";

pub trait ImapStream: AsyncRead + AsyncWrite + Unpin + Debug + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Debug + Send> ImapStream for T {}

pub struct Metadata {
    pub size: u64,
    /// `INTERNALDATE` as sent by the server, e.g. `17-Jul-2026 02:44:25 -0700`.
    pub internal_date: String,
}

/// A mailbox opened without write access. Its UIDs hold only under `uid_validity`.
pub struct Opened {
    pub name: String,
    pub uid_validity: Option<u32>,
}

pub struct Mailbox<S: ImapStream> {
    session: Session<S>,
}

/// Quotes a Gmail search for `X-GM-RAW`. Non-ASCII text is refused.
pub fn quote_query(query: &str) -> Result<String, &'static str> {
    let printable = |b: u8| (b' '..=b'~').contains(&b);
    if query.trim().is_empty() || !query.bytes().all(printable) {
        return Err("query_invalid");
    }
    Ok(format!(
        "\"{}\"",
        query.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// A line break ends the command: what follows it would be another one, of any kind.
fn is_one_line(text: &str) -> bool {
    !text.contains(['\r', '\n', '\0'])
}

impl<S: ImapStream> Mailbox<S> {
    pub async fn login(stream: S, credential: &Credential) -> Result<Self, &'static str> {
        Self::login_as(stream, &credential.account, &credential.password).await
    }

    pub async fn login_as(stream: S, user: &str, password: &str) -> Result<Self, &'static str> {
        let session = async_imap::Client::new(stream)
            .login(user, password)
            .await
            .map_err(|_| "login_failed")?;
        Ok(Self { session })
    }

    /// Sends one command and hands every untagged response to `on_data`. The
    /// library's own readers treat a tagged `NO` or `BAD` as an empty result.
    async fn command(
        &mut self,
        command: &str,
        failure: &'static str,
        mut on_data: impl FnMut(&Response<'_>),
    ) -> Result<(), &'static str> {
        if !is_one_line(command) {
            return Err(failure);
        }
        let id = self
            .session
            .run_command(command)
            .await
            .map_err(|_| failure)?;
        loop {
            let data = match self.session.read_response().await {
                Some(Ok(data)) => data,
                _ => return Err(failure),
            };
            match data.parsed() {
                Response::Done { tag, status, .. } if *tag == id => {
                    return match status {
                        Status::Ok => Ok(()),
                        _ => Err(failure),
                    };
                }
                // The server waits for a literal nobody will send: neither side would go on.
                Response::Continue { .. } => return Err(failure),
                other => on_data(other),
            }
        }
    }

    /// Opens the mailbox flagged `\All` (its name is localized), else `INBOX`,
    /// without write access.
    pub async fn open(&mut self) -> Result<Opened, &'static str> {
        const MISSING: &str = "mailbox_missing";
        let mut all = None;
        self.command("LIST \"\" \"*\"", MISSING, |response| {
            if let Response::MailboxData(MailboxDatum::List {
                name_attributes,
                name,
                ..
            }) = response
            {
                if name_attributes.contains(&NameAttribute::All) {
                    all = Some(name.to_string());
                }
            }
        })
        .await?;
        let name = all.unwrap_or_else(|| "INBOX".to_string());
        if !is_one_line(&name) {
            return Err(MISSING);
        }
        // The parsed name keeps the escapes of the quoted string it came in.
        let uid_validity = self.examine_quoted(&name).await?;
        Ok(Opened { name, uid_validity })
    }

    /// The mailbox flagged `\All`, when the server shows one. Unlike `open`, it does not
    /// stand in another for it.
    pub async fn all_mailbox(&mut self) -> Result<Option<String>, &'static str> {
        let mut all = None;
        self.command("LIST \"\" \"*\"", "mailbox_missing", |response| {
            if let Response::MailboxData(MailboxDatum::List {
                name_attributes,
                name,
                ..
            }) = response
            {
                if name_attributes.contains(&NameAttribute::All) {
                    all = Some(name.to_string());
                }
            }
        })
        .await?;
        Ok(all)
    }

    /// Opens a name already escaped and returns its UIDVALIDITY.
    async fn examine_quoted(&mut self, name: &str) -> Result<Option<u32>, &'static str> {
        let mut uid_validity = None;
        let command = format!("EXAMINE \"{name}\"");
        self.command(&command, "mailbox_missing", |response| {
            if let Response::Data {
                code: Some(ResponseCode::UidValidity(value)),
                ..
            } = response
            {
                uid_validity = Some(*value);
            }
        })
        .await?;
        Ok(uid_validity)
    }

    /// Names of the mailboxes that can be opened and are not junk, trash,
    /// drafts or sent mail, as the server wrote them.
    pub async fn received_mailboxes(&mut self) -> Result<Vec<String>, &'static str> {
        self.mailboxes_without(&[NameAttribute::Sent]).await
    }

    /// As `received_mailboxes`, with sent mail unless `also` names it.
    pub async fn mailboxes_without(
        &mut self,
        also: &[NameAttribute<'static>],
    ) -> Result<Vec<String>, &'static str> {
        let mut names = Vec::new();
        self.command("LIST \"\" \"*\"", "mailbox_missing", |response| {
            if let Response::MailboxData(MailboxDatum::List {
                name_attributes,
                name,
                ..
            }) = response
            {
                let excluded = name_attributes.iter().any(|attribute| {
                    matches!(
                        attribute,
                        NameAttribute::NoSelect
                            | NameAttribute::Junk
                            | NameAttribute::Trash
                            | NameAttribute::Drafts
                    ) || also.contains(attribute)
                });
                if !excluded {
                    names.push(name.to_string());
                }
            }
        })
        .await?;
        Ok(names)
    }

    /// Opens a listed mailbox without write access and returns its UIDVALIDITY.
    pub async fn examine(&mut self, name: &str) -> Result<Option<u32>, &'static str> {
        if !is_one_line(name) {
            return Err("mailbox_missing");
        }
        self.examine_quoted(&escaped_name(name)).await
    }

    /// Matching UIDs of a search as typed in Gmail, newest first.
    pub async fn search(&mut self, query: &str) -> Result<Vec<u32>, &'static str> {
        let quoted = quote_query(query)?;
        self.search_by(&format!("X-GM-RAW {quoted}")).await
    }

    /// Matching UIDs for IMAP search criteria, newest first. The criteria are sent as they
    /// come, so this stays inside the crate.
    #[allow(dead_code)] // the library uses only a part of this file
    pub(crate) async fn search_by(&mut self, criteria: &str) -> Result<Vec<u32>, &'static str> {
        let mut uids = Vec::new();
        let command = format!("UID SEARCH {criteria}");
        self.command(&command, "query_invalid", |response| {
            if let Response::MailboxData(MailboxDatum::Search(found)) = response {
                uids.extend_from_slice(found);
            }
        })
        .await?;
        uids.sort_unstable_by(|a, b| b.cmp(a));
        uids.dedup();
        Ok(uids)
    }

    /// Matching UIDs, newest first, for `criteria` followed by each key and its value. A
    /// value that is not ASCII goes as a UTF-8 literal, one continuation each: its bytes
    /// are counted, so none of them is read as IMAP syntax. The criteria and the keys are sent
    /// as they come, so this stays inside the crate.
    #[allow(dead_code)] // the library uses only a part of this file
    pub(crate) async fn search_utf8(
        &mut self,
        criteria: &str,
        terms: &[(&str, &str)],
    ) -> Result<Vec<u32>, &'static str> {
        const FAILED: &str = "query_invalid";
        let mut texts = terms.iter().flat_map(|(key, value)| [key, value]);
        if !is_one_line(criteria) || !texts.all(|text| is_one_line(text)) {
            return Err(FAILED);
        }
        let mut line = format!("UID SEARCH CHARSET UTF-8 {criteria}")
            .trim_end()
            .to_string();
        // What is sent after each continuation: a literal and the command up to the next.
        let mut rest = Vec::new();
        for (key, value) in terms {
            line.push_str(&format!(" {key} "));
            if value.is_ascii() {
                line.push_str(&quote_query(value)?);
            } else {
                line.push_str(&format!("{{{}}}", value.len()));
                rest.push(std::mem::replace(&mut line, value.to_string()));
            }
        }
        rest.push(line);
        let mut lines = rest.into_iter();
        let command = lines.next().ok_or(FAILED)?;
        let id = self
            .session
            .run_command(&command)
            .await
            .map_err(|_| FAILED)?;
        let mut uids = Vec::new();
        loop {
            let data = match self.session.read_response().await {
                Some(Ok(data)) => data,
                _ => return Err(FAILED),
            };
            match data.parsed() {
                Response::Continue { .. } => {
                    let next = lines.next().ok_or(FAILED)?;
                    self.session
                        .run_command_untagged(&next)
                        .await
                        .map_err(|_| FAILED)?;
                }
                Response::Done { tag, status, .. } if *tag == id => {
                    if lines.len() > 0 || !matches!(status, Status::Ok) {
                        return Err(FAILED);
                    }
                    break;
                }
                Response::MailboxData(MailboxDatum::Search(found)) => {
                    uids.extend_from_slice(found);
                }
                _ => {}
            }
        }
        uids.sort_unstable_by(|a, b| b.cmp(a));
        uids.dedup();
        Ok(uids)
    }

    /// `metadata` of several messages at once; one the server no longer has is left out.
    pub async fn metadata_of(
        &mut self,
        uids: &[u32],
    ) -> Result<Vec<(u32, Metadata)>, &'static str> {
        const PER_COMMAND: usize = 200;
        let mut found = Vec::new();
        for chunk in uids.chunks(PER_COMMAND) {
            let set: Vec<String> = chunk.iter().map(u32::to_string).collect();
            let command = format!(
                "UID FETCH {} (RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER.FIELDS (DATE)])",
                set.join(",")
            );
            self.command(&command, FETCH_FAILED, |response| {
                let Response::Fetch(_, values) = response else {
                    return;
                };
                let (mut uid, mut size, mut date) = (None, None, None);
                for value in values {
                    match value {
                        AttributeValue::Uid(value) => uid = Some(*value),
                        AttributeValue::Rfc822Size(bytes) => size = Some(u64::from(*bytes)),
                        AttributeValue::InternalDate(text) => date = Some(text.to_string()),
                        _ => {}
                    }
                }
                if let (Some(uid), Some(size)) = (uid, size) {
                    if chunk.contains(&uid) {
                        let internal_date = date.unwrap_or_default();
                        found.push((
                            uid,
                            Metadata {
                                size,
                                internal_date,
                            },
                        ));
                    }
                }
            })
            .await?;
        }
        Ok(found)
    }

    /// The headers alone, for a message too large to download.
    pub async fn header(&mut self, uid: u32) -> Result<Vec<u8>, &'static str> {
        let command = format!("UID FETCH {uid} BODY.PEEK[HEADER]");
        let mut raw = None;
        self.command(&command, FETCH_FAILED, |response| {
            for value in attributes_of(response, uid) {
                if let AttributeValue::BodySection {
                    data: Some(data), ..
                }
                | AttributeValue::Rfc822Header(Some(data)) = value
                {
                    raw = Some(data.to_vec());
                }
            }
        })
        .await?;
        raw.ok_or(FETCH_FAILED)
    }

    /// What `judge` says of the message's `BODYSTRUCTURE`; `None` when the
    /// server sent none. After an error the connection may be unusable.
    pub async fn inspect(
        &mut self,
        uid: u32,
        judge: fn(&BodyStructure<'_>) -> bool,
    ) -> Result<Option<bool>, &'static str> {
        let command = format!("UID FETCH {uid} (BODYSTRUCTURE)");
        let mut verdict = None;
        self.command(&command, FETCH_FAILED, |response| {
            for value in attributes_of(response, uid) {
                if let AttributeValue::BodyStructure(structure) = value {
                    verdict = Some(judge(structure));
                }
            }
        })
        .await?;
        Ok(verdict)
    }

    pub async fn metadata(&mut self, uid: u32) -> Result<Metadata, &'static str> {
        let command =
            format!("UID FETCH {uid} (RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER.FIELDS (DATE)])");
        let (mut size, mut date) = (None, None);
        self.command(&command, FETCH_FAILED, |response| {
            for value in attributes_of(response, uid) {
                match value {
                    AttributeValue::Rfc822Size(bytes) => size = Some(u64::from(*bytes)),
                    AttributeValue::InternalDate(text) => date = Some(text.to_string()),
                    _ => {}
                }
            }
        })
        .await?;
        Ok(Metadata {
            size: size.ok_or(FETCH_FAILED)?,
            internal_date: date.unwrap_or_default(),
        })
    }

    pub async fn message(&mut self, uid: u32) -> Result<Vec<u8>, &'static str> {
        let command = format!("UID FETCH {uid} BODY.PEEK[]");
        let mut raw = None;
        self.command(&command, FETCH_FAILED, |response| {
            for value in attributes_of(response, uid) {
                if let AttributeValue::BodySection {
                    section: None,
                    data: Some(data),
                    ..
                } = value
                {
                    raw = Some(data.to_vec());
                }
            }
        })
        .await?;
        raw.ok_or(FETCH_FAILED)
    }

    pub async fn logout(mut self) {
        let _ = self.session.logout().await;
    }
}

/// A name from a quoted string keeps its escapes; one sent as a literal does
/// not. Existing escapes are kept and bare quotes or backslashes get one.
fn escaped_name(name: &str) -> String {
    let mut escaped = String::with_capacity(name.len());
    let mut chars = name.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                escaped.push('\\');
                escaped.push(chars.next_if(|n| matches!(n, '"' | '\\')).unwrap_or('\\'));
            }
            '"' => escaped.push_str("\\\""),
            other => escaped.push(other),
        }
    }
    escaped
}

/// The attributes of a `FETCH` response for `uid`; others are unsolicited.
fn attributes_of<'r, 'a>(response: &'r Response<'a>, uid: u32) -> &'r [AttributeValue<'a>] {
    match response {
        Response::Fetch(_, values)
            if values
                .iter()
                .any(|v| matches!(v, AttributeValue::Uid(found) if *found == uid)) =>
        {
            values
        }
        _ => &[],
    }
}
