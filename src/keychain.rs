//! Reads one mail credential from the macOS keychain through `/usr/bin/security`.

use std::io::{self, Write};
use std::process::{Command, Stdio};

/// Deliberately neither `Debug` nor `Serialize`: it must never reach any output.
pub struct Credential {
    pub account: String,
    pub password: String,
}

/// Runs `security` with the given arguments; `Ok(None)` when it exits non-zero.
pub trait SecurityRunner {
    fn run(&self, args: &[&str]) -> io::Result<Option<Vec<u8>>>;
}

pub struct SystemSecurity;

impl SecurityRunner for SystemSecurity {
    fn run(&self, args: &[&str]) -> io::Result<Option<Vec<u8>>> {
        let output = Command::new("/usr/bin/security")
            .args(args)
            .stderr(Stdio::null())
            .output()?;
        Ok(output.status.success().then_some(output.stdout))
    }
}

pub fn valid_service(service: &str) -> bool {
    (1..=100).contains(&service.len())
        && service
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The address goes inside a quoted `security` command, so only plain ones pass.
pub fn valid_account(account: &str) -> bool {
    (3..=254).contains(&account.len())
        && account.contains('@')
        && account
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b'@'))
}

/// Creates or replaces the entry. The secret goes through stdin: an argument would show
/// in the process list.
pub fn store(service: &str, account: &str, secret: &str) -> Result<(), &'static str> {
    const FAILED: &str = "keychain_write_failed";
    let plain = |b: u8| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\' | b'\'');
    if !valid_service(service) || !valid_account(account) || !secret.bytes().all(plain) {
        return Err(FAILED);
    }
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| FAILED)?;
    let command =
        format!("add-generic-password -U -s \"{service}\" -a \"{account}\" -w \"{secret}\"\n");
    let written = child
        .stdin
        .take()
        .ok_or(FAILED)?
        .write_all(command.as_bytes());
    let status = child.wait().map_err(|_| FAILED)?;
    // `security -i` can exit 0 after a refused command, so what was kept is read back.
    let kept = load(service, &SystemSecurity).is_ok_and(|c| c.password == secret);
    if written.is_err() || !status.success() || !kept {
        return Err(FAILED);
    }
    Ok(())
}

pub fn load(service: &str, runner: &dyn SecurityRunner) -> Result<Credential, &'static str> {
    const MISSING: &str = "keychain_entry_missing";
    if !valid_service(service) {
        return Err("service_invalid");
    }
    let read = |args: &[&str]| -> Result<String, &'static str> {
        let stdout = runner.run(args).map_err(|_| MISSING)?.ok_or(MISSING)?;
        String::from_utf8(stdout).map_err(|_| MISSING)
    };

    let attributes = read(&["find-generic-password", "-s", service])?;
    let account = attributes
        .lines()
        .find_map(|line| line.trim().strip_prefix("\"acct\"<blob>=\""))
        .and_then(|rest| rest.strip_suffix('"'))
        .ok_or(MISSING)?
        .to_string();
    // Google shows app passwords in groups of four.
    let password: String = read(&["find-generic-password", "-s", service, "-w"])?
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if account.is_empty() || password.is_empty() {
        return Err(MISSING);
    }
    Ok(Credential { account, password })
}
