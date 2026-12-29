//! `fetch-pdfs` against an in-memory IMAP server and a fake keychain.
#![allow(dead_code)]

use serde_json::Value;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

#[path = "../src/attachments.rs"]
mod attachments;
#[path = "../src/config.rs"]
mod config;
#[path = "../src/fetch_arrivals.rs"]
mod fetch_arrivals;
#[path = "../src/fetch_cursor.rs"]
mod fetch_cursor;
#[path = "../src/fetch_pdfs.rs"]
mod fetch_pdfs;
#[path = "../src/gmail_login.rs"]
mod gmail_login;
#[path = "../src/gmail_mail.rs"]
mod gmail_mail;
#[path = "../src/icloud.rs"]
mod icloud;
#[path = "../src/icloud_mail.rs"]
mod icloud_mail;
#[path = "../src/imap_readonly.rs"]
mod imap_readonly;
#[path = "../src/keychain.rs"]
mod keychain;
#[path = "../src/outlook_login.rs"]
mod outlook_login;
#[path = "../src/outlook_mail.rs"]
mod outlook_mail;
#[path = "../src/pdf_parts.rs"]
mod pdf_parts;
#[path = "../src/policy.rs"]
mod policy;

const ACCOUNT: &str = "someone@example.com";
const SECRET: &str = "abcdefghijklmnop";
const PDF: &str = "%PDF-1.7\nbody /Encrypt\n%%EOF";

struct FakeSecurity {
    missing: bool,
    calls: Mutex<Vec<Vec<String>>>,
}

impl keychain::SecurityRunner for FakeSecurity {
    fn run(&self, args: &[&str]) -> io::Result<Option<Vec<u8>>> {
        self.calls
            .lock()
            .unwrap()
            .push(args.iter().map(|a| a.to_string()).collect());
        if self.missing {
            return Ok(None);
        }
        Ok(Some(if args.contains(&"-w") {
            b"abcd efgh ijkl mnop\n".to_vec()
        } else {
            format!("class: \"genp\"\nattributes:\n    \"acct\"<blob>=\"{ACCOUNT}\"\n").into_bytes()
        }))
    }
}

fn security(missing: bool) -> FakeSecurity {
    FakeSecurity {
        missing,
        calls: Mutex::new(Vec::new()),
    }
}

fn mail(parts: &[(&str, &str, &str)]) -> String {
    let mut raw = "From: Bank <alerts@bank.example>\r\nSubject: private subject\r\n\
        Content-Type: multipart/mixed; boundary=b\r\n\r\n"
        .to_string();
    for (kind, name, body) in parts {
        raw.push_str(&format!(
            "--b\r\nContent-Type: {kind}\r\nContent-Disposition: attachment; filename=\"{name}\"\r\n\r\n{body}\r\n"
        ));
    }
    raw.push_str("--b--\r\n");
    raw
}

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    None,
    Login,
    Examine,
    Search,
    Huge,
}

/// Panics on any command outside the read-only set.
async fn serve(stream: DuplexStream, message: String, fault: Fault) -> Vec<String> {
    let mut stream = BufReader::new(stream);
    let mut seen = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        if stream.read_line(&mut line).await.unwrap() == 0 {
            return seen;
        }
        let (tag, command) = line.trim_end().split_once(' ').unwrap();
        seen.push(command.to_string());
        let ok = |data: String| format!("{data}{tag} OK done\r\n");
        let no = format!("{tag} NO rejected {SECRET} {ACCOUNT}\r\n");
        let reply = if command.starts_with("LOGIN ") {
            if fault == Fault::Login {
                no
            } else {
                ok(String::new())
            }
        } else if command.starts_with("LIST ") {
            ok("* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n\
                * LIST (\\HasNoChildren \\All) \"/\" \"[Gmail]/Todos\"\r\n"
                .to_string())
        } else if command.starts_with("EXAMINE ") {
            if fault == Fault::Examine {
                no
            } else {
                ok("* 1 EXISTS\r\n".to_string())
            }
        } else if command.starts_with("UID SEARCH ") {
            if fault == Fault::Search {
                no
            } else {
                ok("* SEARCH 7\r\n".to_string())
            }
        } else if command.starts_with("UID FETCH 7 ") && command.contains("BODY.PEEK[") {
            let size = if fault == Fault::Huge {
                40_000_000
            } else {
                message.len()
            };
            ok(if command.contains("RFC822.SIZE") {
                format!("* 1 FETCH (UID 7 RFC822.SIZE {size} INTERNALDATE \"05-Mar-2026 10:00:00 +0000\")\r\n")
            } else {
                assert!(fault != Fault::Huge, "oversized message was downloaded");
                format!(
                    "* 1 FETCH (UID 7 BODY[] {{{}}}\r\n{message})\r\n",
                    message.len()
                )
            })
        } else if command == "LOGOUT" {
            ok("* BYE\r\n".to_string())
        } else {
            panic!("forbidden command: {command}");
        };
        stream.write_all(reply.as_bytes()).await.unwrap();
    }
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("email-mcp-pdf-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn run(
    out: &std::path::Path,
    message: &str,
    fault: Fault,
    list_only: bool,
) -> (Result<(), &'static str>, String, Vec<String>) {
    let credential = keychain::load("svc", &security(false)).ok().unwrap();
    let options = fetch_pdfs::Options {
        service: "svc".to_string(),
        login: None,
        source: fetch_pdfs::Source::Gmail {
            query: "from:\"a\\b\" has:attachment".to_string(),
        },
        out: out.to_path_buf(),
        max: 50,
        list_only,
        cursor: None,
    };
    let (client, server) = tokio::io::duplex(1 << 16);
    let server = tokio::spawn(serve(server, message.to_string(), fault));
    let mut output = Vec::new();
    let result = fetch_pdfs::run(client, &credential, &options, &mut output).await;
    let output = String::from_utf8(output).unwrap();
    (result, output, server.await.unwrap())
}

fn lines(output: &str) -> Vec<Value> {
    output
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn files(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn password_spaces_are_removed_and_the_runner_gets_separate_arguments() {
    let fake = security(false);
    let credential = keychain::load("my.svc-1", &fake).ok().unwrap();
    assert_eq!(credential.password, SECRET);
    assert_eq!(credential.account, ACCOUNT);
    assert_eq!(
        fake.calls.lock().unwrap()[1],
        ["find-generic-password", "-s", "my.svc-1", "-w"]
    );
}

#[test]
fn bad_service_names_and_missing_entries_are_refused() {
    for bad in ["", "a b", "a;b", "../x", &"a".repeat(101)] {
        let fake = security(false);
        assert_eq!(keychain::load(bad, &fake).err(), Some("service_invalid"));
        assert!(fake.calls.lock().unwrap().is_empty());
    }
    assert_eq!(
        keychain::load("svc", &security(true)).err(),
        Some("keychain_entry_missing")
    );
}

#[test]
fn queries_are_quoted_and_line_breaks_or_non_ascii_refused() {
    assert_eq!(
        imap_readonly::quote_query("a\"b\\c").unwrap(),
        "\"a\\\"b\\\\c\""
    );
    for bad in ["a\r\nb", "a\0b", "estado de cuentá", ""] {
        assert_eq!(imap_readonly::quote_query(bad), Err("query_invalid"));
    }
}

#[tokio::test]
async fn saves_once_and_a_second_run_does_not_duplicate() {
    let out = temp("twice");
    let message = mail(&[("application/pdf", "statement.pdf", PDF)]);
    let (result, output, commands) = run(&out, &message, Fault::None, false).await;
    assert_eq!(result, Ok(()));
    let first = lines(&output);
    assert_eq!(first[0]["status"], "saved");
    assert_eq!(first[0]["date"], "2026-03-05");
    assert_eq!(first[0]["sender_domain"], "bank.example");
    assert_eq!(first[0]["encrypted"], true);
    assert_eq!(first[1]["messages_matched"], 1);
    assert!(commands.contains(&"EXAMINE \"[Gmail]/Todos\"".to_string()));
    assert!(commands
        .iter()
        .any(|c| c.starts_with("UID SEARCH X-GM-RAW \"")));
    for text in ["private subject", "alerts@", ACCOUNT, SECRET] {
        assert!(!output.contains(text));
    }

    let (_, output, _) = run(&out, &message, Fault::None, false).await;
    assert_eq!(lines(&output)[0]["status"], "already_saved");
    assert_eq!(lines(&output)[1]["already_saved"], 1);
    assert_eq!(files(&out).len(), 1);
}

#[tokio::test]
async fn hostile_names_stay_inside_and_fake_pdfs_are_not_saved() {
    let out = temp("hostile");
    let name = format!("../../{ACCOUNT}-{SECRET}\u{1}.pdf");
    let message = mail(&[
        ("application/octet-stream", &name, PDF),
        ("application/pdf", "fake.pdf", "<html>no</html>"),
    ]);
    let (result, output, _) = run(&out, &message, Fault::None, false).await;
    assert_eq!(result, Ok(()));
    let saved = files(&out);
    assert_eq!(saved.len(), 1);
    assert!(!saved[0].contains("..") && !saved[0].chars().any(char::is_control));
    for text in [ACCOUNT, SECRET] {
        assert!(!output.contains(text) && !saved[0].contains(text));
    }
    let lines = lines(&output);
    assert_eq!(lines[1]["status"], "not_pdf");
    assert_eq!(lines[2]["skipped"], 1);
}

#[tokio::test]
async fn a_pdf_whose_header_comes_after_a_few_bytes_is_saved_unchanged() {
    let out = temp("late-header");
    let late = format!("\u{feff}\n{PDF}");
    let too_late = format!("{}{PDF}", "x".repeat(1024));
    let message = mail(&[
        ("application/pdf", "late.pdf", &late),
        ("application/pdf", "too-late.pdf", &too_late),
    ]);
    let (result, output, _) = run(&out, &message, Fault::None, false).await;
    assert_eq!(result, Ok(()));
    let lines = lines(&output);
    assert_eq!(lines[0]["status"], "saved");
    assert_eq!(lines[0]["bytes"], late.len());
    assert_eq!(lines[1]["status"], "not_pdf");
}

#[tokio::test]
async fn list_writes_nothing_and_oversized_messages_are_not_downloaded() {
    let out = temp("list");
    let message = mail(&[("application/pdf", "statement.pdf", PDF)]);
    let (_, output, _) = run(&out, &message, Fault::None, true).await;
    assert_eq!(lines(&output)[0]["status"], "listed");
    let (_, output, _) = run(&out, &message, Fault::Huge, false).await;
    assert_eq!(lines(&output)[0]["status"], "message_too_large");
    assert_eq!(lines(&output)[0]["date"], "2026-03-05");
    assert_eq!(lines(&output)[1]["skipped"], 1);
    assert!(files(&out).is_empty());
}

#[tokio::test]
async fn server_refusals_become_codes_without_server_text() {
    let out = temp("errors");
    for (fault, code) in [
        (Fault::Login, "login_failed"),
        (Fault::Examine, "mailbox_missing"),
        (Fault::Search, "query_invalid"),
    ] {
        let (result, output, _) = run(&out, "", fault, false).await;
        assert_eq!(result, Err(code));
        assert!(output.is_empty());
    }
}
