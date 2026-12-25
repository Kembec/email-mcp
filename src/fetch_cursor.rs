//! Where `fetch-pdfs --cursor` remembers how far each search got in each mailbox.
//!
//! A UID only means something under the UIDVALIDITY it was read with, so a mark is the
//! pair. The file holds digests and numbers, never an account, a sender or a mailbox name.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

const VERSION: u32 = 1;
const INVALID: &str = "cursor_invalid";
const WRITE_FAILED: &str = "cursor_write_failed";

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Mark {
    uid_validity: u32,
    last_uid: u32,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    marks: BTreeMap<String, Mark>,
}

pub struct Cursor {
    path: PathBuf,
    marks: BTreeMap<String, Mark>,
}

/// What a mark belongs to. Changing any of these starts over instead of skipping mail that
/// the earlier search never looked at.
pub struct Scope<'a> {
    pub host: &'a str,
    pub account: &'a str,
    pub mailbox: &'a str,
    pub criteria: &'a str,
    pub out: &'a Path,
}

impl Scope<'_> {
    pub fn key(&self) -> String {
        let out = self.out.to_string_lossy();
        let mut digest = Sha256::new();
        for part in [self.host, self.account, self.mailbox, self.criteria, &out] {
            digest.update((part.len() as u64).to_be_bytes());
            digest.update(part.as_bytes());
        }
        digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

impl Cursor {
    /// A missing file is an empty cursor. A damaged one is an error: reading it as empty
    /// would hide that it was lost.
    pub fn open(path: &Path) -> Result<Self, &'static str> {
        let in_directory = path.parent().is_some_and(Path::is_dir);
        if !path.is_absolute() || !in_directory || path.file_name().is_none() {
            return Err(INVALID);
        }
        let marks = match std::fs::read(path) {
            Ok(raw) => {
                let stored: Stored = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
                if stored.version != VERSION {
                    return Err(INVALID);
                }
                stored.marks
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(_) => return Err(INVALID),
        };
        Ok(Self {
            path: path.to_path_buf(),
            marks,
        })
    }

    /// The UIDs past the mark, oldest first, so a run cut short leaves nothing behind it.
    pub fn unread(&self, key: &str, uid_validity: u32, uids: &[u32]) -> Vec<u32> {
        let last = self
            .marks
            .get(key)
            .filter(|mark| mark.uid_validity == uid_validity)
            .map_or(0, |mark| mark.last_uid);
        let mut unread: Vec<u32> = uids.iter().copied().filter(|&uid| uid > last).collect();
        unread.sort_unstable();
        unread
    }

    /// Call only once everything wanted from `uid` is on disk.
    pub fn advance(&mut self, key: &str, uid_validity: u32, uid: u32) -> Result<(), &'static str> {
        let mark = Mark {
            uid_validity,
            last_uid: uid,
        };
        self.marks.insert(key.to_string(), mark);
        self.write().map_err(|_| WRITE_FAILED)
    }

    fn write(&self) -> std::io::Result<()> {
        let stored = Stored {
            version: VERSION,
            marks: self.marks.clone(),
        };
        let mut name = self.path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{}.tmp", std::process::id()));
        let temporary = self.path.with_file_name(name);
        let result = write_synced(&temporary, &serde_json::to_vec(&stored)?)
            .and_then(|()| std::fs::rename(&temporary, &self.path));
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
}

fn write_synced(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(data)?;
    file.sync_all()
}

/// The walk over one mailbox: which UIDs to read, and the mark that follows them.
pub struct Walk {
    pub uids: Vec<u32>,
    mark: Option<(String, u32)>,
}

impl Walk {
    /// Without a cursor the UIDs keep the order they came in, newest first.
    pub fn new(
        cursor: Option<&Cursor>,
        scope: &Scope<'_>,
        uid_validity: Option<u32>,
        uids: Vec<u32>,
    ) -> Result<Self, &'static str> {
        let Some(cursor) = cursor else {
            return Ok(Self { uids, mark: None });
        };
        // Without UIDVALIDITY the server does not promise that a UID means the same tomorrow.
        let uid_validity = uid_validity.ok_or("cursor_unsupported")?;
        let key = scope.key();
        let uids = cursor.unread(&key, uid_validity, &uids);
        Ok(Self {
            uids,
            mark: Some((key, uid_validity)),
        })
    }

    /// `settled` is false when something of `uid` could not be kept: the mark stays before
    /// it for the rest of the run, and the next run reads it again.
    pub fn done(
        &mut self,
        cursor: Option<&mut Cursor>,
        uid: u32,
        settled: bool,
    ) -> Result<(), &'static str> {
        if !settled {
            self.mark = None;
        }
        match (cursor, &self.mark) {
            (Some(cursor), Some((key, uid_validity))) => cursor.advance(key, *uid_validity, uid),
            _ => Ok(()),
        }
    }
}
