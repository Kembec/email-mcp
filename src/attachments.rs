//! Provider-independent rules for attachments: what gets listed, how much may be
//! downloaded and how it lands on disk.

use anyhow::{Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;
const MAX_NAME_BYTES: usize = 200;

#[derive(Debug, Serialize, PartialEq)]
pub struct AttachmentInfo {
    pub id: String,
    pub name: String,
    pub content_type: String,
    pub size: u64,
}

#[derive(Debug, Serialize)]
pub struct SavedAttachment {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
}

/// The sender chooses the name: it must never be able to leave the directory,
/// hide the file or collide with a device name.
pub fn sanitize_file_name(raw: &str) -> String {
    let mut name: String = raw
        .chars()
        .map(|c| match c {
            '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    while name.contains("..") {
        name = name.replace("..", "_");
    }
    let mut name = name
        .trim_start_matches(['.', ' '])
        .trim_end_matches(['.', ' '])
        .to_string();
    if is_device_name(&name) {
        name.insert(0, '_');
    }
    let name = truncate_keeping_extension(&name);
    if name.is_empty() {
        "attachment".to_string()
    } else {
        name
    }
}

fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let numbered = stem.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.ends_with(|c: char| c.is_ascii_digit());
    numbered || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
}

fn truncate_keeping_extension(name: &str) -> String {
    if name.len() <= MAX_NAME_BYTES {
        return name.to_string();
    }
    let extension = name
        .rfind('.')
        .map(|at| &name[at..])
        .filter(|ext| ext.len() <= 16)
        .unwrap_or("");
    let mut end = MAX_NAME_BYTES - extension.len();
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{extension}", &name[..end])
}

/// A caller may lower the cap, never raise it.
pub fn size_limit(requested: Option<u64>) -> u64 {
    requested
        .unwrap_or(MAX_ATTACHMENT_BYTES)
        .min(MAX_ATTACHMENT_BYTES)
}

pub fn check_size(size: u64, limit: u64) -> Result<()> {
    if size > limit {
        anyhow::bail!("attachment is {size} bytes, over the {limit} byte limit");
    }
    Ok(())
}

pub fn check_directory(directory: &Path) -> Result<()> {
    if !directory.is_absolute() || !directory.is_dir() {
        anyhow::bail!(
            "directory must be an absolute path to an existing directory: {}",
            directory.display()
        );
    }
    Ok(())
}

/// Reads a successful response without ever buffering more than `limit` bytes.
pub async fn read_body(mut response: reqwest::Response, limit: u64) -> Result<Vec<u8>> {
    let status = response.status();
    if !status.is_success() {
        anyhow::bail!("attachment request failed with HTTP {status}");
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        check_size((body.len() + chunk.len()) as u64, limit)?;
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Writes a new owner-only file; an existing path (symlinks included) is an error.
pub fn save(directory: &Path, raw_name: &str, data: &[u8], limit: u64) -> Result<SavedAttachment> {
    check_size(data.len() as u64, limit)?;
    check_directory(directory)?;
    let path = directory.join(sanitize_file_name(raw_name));

    // The final name only ever holds a complete file, even if the machine stops midway.
    let partial = directory.join(format!(".{:016x}.part", rand::random::<u64>()));
    let result = write_private(&partial, data).and_then(|()| publish(&partial, &path));
    let _ = std::fs::remove_file(&partial);
    result.with_context(|| {
        format!(
            "cannot write {} (files are never overwritten)",
            path.display()
        )
    })?;

    Ok(SavedAttachment {
        path,
        bytes: data.len() as u64,
        sha256: Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    })
}

/// Gives `partial` its final name. Unlike a rename, a link never replaces a file.
fn publish(partial: &Path, path: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(partial, path) {
        // Some file systems (exFAT) have no links.
        Err(error)
            if error.kind() != std::io::ErrorKind::AlreadyExists
                && std::fs::symlink_metadata(path).is_err() =>
        {
            std::fs::rename(partial, path)
        }
        result => result,
    }
}

/// Writes a new owner-only file and syncs it; an existing path is an error.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    // The umask may have narrowed the creation mode; pin it to exactly 0600.
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    file.write_all(data)?;
    // `fetch-pdfs --cursor` never reads the message again once its mark is written.
    file.sync_all()
}
