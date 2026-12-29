//! `fetch-pdfs --cursor` against an in-memory IMAP server, for both providers.
#![allow(dead_code)]

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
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

/// One mailbox whose message `n` carries `n.pdf`, except those listed as plain text.
#[derive(Clone)]
struct Server {
    uids: Vec<u32>,
    uid_validity: Option<u32>,
    without_pdf: Vec<u32>,
    /// The connection drops when this message is downloaded.
    drops_at: Option<u32>,
}

fn server(uids: &[u32]) -> Server {
    Server {
        uids: uids.to_vec(),
        uid_validity: Some(7),
        without_pdf: Vec::new(),
        drops_at: None,
    }
}

type Log = Arc<Mutex<Vec<u32>>>;

/// Logs the UID of every message downloaded.
async fn serve(stream: DuplexStream, server: Server, downloaded: Log) {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let (tag, command) = line.trim_end().split_once(' ').unwrap();
        let data = if command.starts_with("LOGIN ") {
            String::new()
        } else if command.starts_with("LIST ") {
            "* LIST () \"/\" \"INBOX\"\r\n".to_string()
        } else if command.starts_with("EXAMINE ") {
            let validity = server.uid_validity.map_or(String::new(), |value| {
                format!("* OK [UIDVALIDITY {value}] UIDs valid\r\n")
            });
            format!("* 9 EXISTS\r\n{validity}")
        } else if command.starts_with("UID SEARCH ") {
            let uids: Vec<String> = server.uids.iter().map(u32::to_string).collect();
            format!("* SEARCH {}\r\n", uids.join(" "))
        } else if let Some(fetch) = command.strip_prefix("UID FETCH ") {
            let (uid, items) = fetch.split_once(' ').unwrap();
            let uid: u32 = uid.parse().unwrap();
            if items == "(BODYSTRUCTURE)" {
                let part = if server.without_pdf.contains(&uid) {
                    "(\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 10 1)"
                } else {
                    "(\"APPLICATION\" \"PDF\" NIL NIL NIL \"7BIT\" 100)"
                };
                format!("* 1 FETCH (UID {uid} BODYSTRUCTURE {part})\r\n")
            } else if items.contains("RFC822.SIZE") {
                format!("* 1 FETCH (UID {uid} RFC822.SIZE 500 INTERNALDATE \"05-Mar-2026 10:00:00 +0000\")\r\n")
            } else {
                if server.drops_at == Some(uid) {
                    return;
                }
                downloaded.lock().unwrap().push(uid);
                let mail = format!(
                    "From: Bank <alerts@bank.example>\r\nContent-Type: application/pdf\r\n\
                     Content-Disposition: attachment; filename=\"{uid}.pdf\"\r\n\r\n%PDF-1.7\n{uid}\n%%EOF\r\n"
                );
                format!(
                    "* 1 FETCH (UID {uid} BODY[] {{{}}}\r\n{mail})\r\n",
                    mail.len()
                )
            }
        } else if command == "LOGOUT" {
            "* BYE\r\n".to_string()
        } else {
            panic!("forbidden command: {command}");
        };
        let reply = format!("{data}{tag} OK done\r\n");
        if stream.write_all(reply.as_bytes()).await.is_err() {
            return;
        }
    }
}

struct Job {
    out: PathBuf,
    cursor: PathBuf,
    max: usize,
    list_only: bool,
    sender: &'static str,
}

fn job(tag: &str) -> Job {
    let base = std::env::temp_dir().join(format!("email-mcp-cursor-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let out = base.join("out");
    std::fs::create_dir_all(&out).unwrap();
    Job {
        out,
        cursor: base.join("cursor.json"),
        max: 50,
        list_only: false,
        sender: "bank",
    }
}

type Outcome = (Result<(), &'static str>, Vec<u32>, Value);

fn outcome(result: Result<(), &'static str>, output: &[u8], downloaded: Log) -> Outcome {
    let output = std::str::from_utf8(output).unwrap();
    let last = output.lines().last().unwrap_or("null");
    let downloaded = downloaded.lock().unwrap().clone();
    (result, downloaded, serde_json::from_str(last).unwrap())
}

fn options(job: &Job, source: fetch_pdfs::Source) -> fetch_pdfs::Options {
    fetch_pdfs::Options {
        service: "svc".to_string(),
        login: None,
        source,
        out: job.out.clone(),
        max: job.max,
        list_only: job.list_only,
        cursor: Some(job.cursor.clone()),
    }
}

fn credential() -> keychain::Credential {
    keychain::Credential {
        account: ACCOUNT.to_string(),
        password: SECRET.to_string(),
    }
}

async fn gmail(job: &Job, server: &Server) -> Outcome {
    let query = format!("from:{}", job.sender);
    let options = options(job, fetch_pdfs::Source::Gmail { query });
    let log = Log::default();
    let (client, side) = tokio::io::duplex(1 << 16);
    tokio::spawn(serve(side, server.clone(), log.clone()));
    let mut output = Vec::new();
    let result = fetch_pdfs::run(client, &credential(), &options, &mut output).await;
    outcome(result, &output, log)
}

async fn icloud(job: &Job, server: &Server) -> Outcome {
    let since = chrono::NaiveDate::from_ymd_opt(2026, 3, 1).unwrap();
    let from = vec![job.sender.to_string()];
    let criteria = icloud_mail::criteria(since, &from).unwrap();
    let options = options(job, fetch_pdfs::Source::ICloud { since, from });
    let log = Log::default();
    let (server, shared) = (server.clone(), log.clone());
    let connect = move || {
        let (client, side) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve(side, server.clone(), shared.clone()));
        std::future::ready(Ok(client))
    };
    let mut output = Vec::new();
    let result = icloud_mail::run(connect, &credential(), &criteria, &options, &mut output).await;
    outcome(result, &output, log)
}

fn files(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[tokio::test]
async fn a_second_run_downloads_only_what_arrived_since() {
    let job = job("gmail");
    let (result, downloaded, summary) = gmail(&job, &server(&[1, 2, 3])).await;
    assert_eq!((result, downloaded), (Ok(()), vec![1, 2, 3]));
    assert_eq!(summary["unread_left"], 0);
    let (_, downloaded, _) = gmail(&job, &server(&[1, 2, 3])).await;
    assert!(downloaded.is_empty());
    let (_, downloaded, _) = gmail(&job, &server(&[1, 2, 3, 9])).await;
    assert_eq!(downloaded, [9]);
    assert_eq!(files(&job.out), 4);
}

#[tokio::test]
async fn icloud_marks_messages_without_a_pdf_too() {
    let job = job("icloud");
    let mut first = server(&[1, 2]);
    first.without_pdf = vec![2];
    let (result, downloaded, _) = icloud(&job, &first).await;
    assert_eq!((result, downloaded), (Ok(()), vec![1]));
    // Were 2 not marked, this run would download it.
    let (_, downloaded, _) = icloud(&job, &server(&[1, 2, 5])).await;
    assert_eq!(downloaded, [5]);
}

#[tokio::test]
async fn max_takes_the_oldest_and_the_rest_comes_in_later_runs() {
    for provider in ["gmail", "icloud"] {
        let mut job = job(&format!("max-{provider}"));
        job.max = 2;
        for (expected, left) in [(vec![1, 2], 3), (vec![3, 4], 1), (vec![5], 0)] {
            let server = server(&[5, 4, 3, 2, 1]);
            let (result, downloaded, summary) = match provider {
                "gmail" => gmail(&job, &server).await,
                _ => icloud(&job, &server).await,
            };
            assert_eq!((result, downloaded), (Ok(()), expected), "{provider}");
            assert_eq!(summary["unread_left"], left, "{provider}");
        }
    }
}

#[tokio::test]
async fn a_run_cut_short_resumes_at_the_message_it_did_not_finish() {
    let job = job("cut");
    let mut dropping = server(&[1, 2, 3]);
    dropping.drops_at = Some(2);
    let (result, downloaded, _) = gmail(&job, &dropping).await;
    assert_eq!((result, downloaded), (Err("fetch_failed"), vec![1]));
    let (_, downloaded, _) = gmail(&job, &server(&[1, 2, 3])).await;
    assert_eq!(downloaded, [2, 3]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_pdf_that_could_not_be_written_is_read_again() {
    use std::os::unix::fs::PermissionsExt;
    let job = job("readonly");
    let mode = |mode| std::fs::set_permissions(&job.out, PermissionsExt::from_mode(mode)).unwrap();
    mode(0o500);
    let (result, _, _) = gmail(&job, &server(&[1])).await;
    mode(0o700);
    assert_eq!(result, Err("write_failed"));
    assert!(!job.cursor.exists());
    let (_, downloaded, _) = gmail(&job, &server(&[1])).await;
    assert_eq!((downloaded, files(&job.out)), (vec![1], 1));
}

#[tokio::test]
async fn a_name_conflict_holds_the_mark_and_ends_the_run_with_an_error() {
    let job = job("conflict");
    assert_eq!(gmail(&job, &server(&[1])).await.0, Ok(()));
    let saved = std::fs::read_dir(&job.out).unwrap().next().unwrap();
    std::fs::write(saved.unwrap().path(), "%PDF-other").unwrap();
    std::fs::remove_file(&job.cursor).unwrap();
    for _ in 0..2 {
        let (result, downloaded, summary) = gmail(&job, &server(&[1, 2])).await;
        assert_eq!((result, downloaded), (Err("name_conflict"), vec![1, 2]));
        assert_eq!(summary["skipped"], 1);
    }
    let (result, _, _) = icloud(&job, &server(&[1])).await;
    assert_eq!(result, Err("name_conflict"));
}

#[tokio::test]
async fn what_a_crash_left_half_written_blocks_nothing() {
    let job = job("partial");
    std::fs::write(job.out.join(".0123456789abcdef.part"), "%PDF-1.7\nha").unwrap();
    let (result, downloaded, summary) = gmail(&job, &server(&[1])).await;
    assert_eq!((result, downloaded), (Ok(()), vec![1]));
    assert_eq!(summary["saved"], 1);
    assert!(gmail(&job, &server(&[1])).await.1.is_empty());
    assert_eq!(files(&job.out), 2, "the leftover and the complete PDF");
}

#[tokio::test]
async fn a_renumbered_mailbox_or_another_search_starts_over() {
    let mut job = job("renumbered");
    assert_eq!(gmail(&job, &server(&[8, 9])).await.0, Ok(()));
    let mut renumbered = server(&[1, 2]);
    renumbered.uid_validity = Some(8);
    assert_eq!(gmail(&job, &renumbered).await.1, [1, 2]);
    assert!(gmail(&job, &renumbered).await.1.is_empty());
    job.sender = "other";
    assert_eq!(gmail(&job, &renumbered).await.1, [1, 2]);
}

#[tokio::test]
async fn list_marks_nothing() {
    let mut job = job("list");
    job.list_only = true;
    assert_eq!(gmail(&job, &server(&[1])).await.0, Ok(()));
    assert!(!job.cursor.exists());
    assert_eq!(icloud(&job, &server(&[1])).await.0, Ok(()));
    assert!(!job.cursor.exists());
}

#[tokio::test]
async fn a_damaged_cursor_or_a_server_without_uidvalidity_is_refused() {
    let job = job("damaged");
    for bad in ["", "{", "{\"version\":2,\"marks\":{}}"] {
        std::fs::write(&job.cursor, bad).unwrap();
        let (result, downloaded, _) = gmail(&job, &server(&[1])).await;
        assert_eq!((result, downloaded), (Err("cursor_invalid"), vec![]));
        assert_eq!(std::fs::read_to_string(&job.cursor).unwrap(), bad);
    }
    std::fs::remove_file(&job.cursor).unwrap();
    let mut unstable = server(&[1]);
    unstable.uid_validity = None;
    let (result, downloaded, _) = gmail(&job, &unstable).await;
    assert_eq!((result, downloaded), (Err("cursor_unsupported"), vec![]));
}

#[tokio::test]
async fn the_file_is_private_and_names_nobody() {
    let job = job("private");
    assert_eq!(gmail(&job, &server(&[1])).await.0, Ok(()));
    let stored = std::fs::read_to_string(&job.cursor).unwrap();
    for text in [ACCOUNT, SECRET, "INBOX", "bank"] {
        assert!(!stored.contains(text));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&job.cursor).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(files(job.cursor.parent().unwrap()), 2);
}
