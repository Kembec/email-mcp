//! `fetch-pdfs --provider icloud` against an in-memory IMAP server.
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

const ACCOUNT: &str = "someone@icloud.com";
const SECRET: &str = "abcdefghijklmnop";
const MESSAGE: &str = "From: Bank <alerts@bank.example>\r\nContent-Type: application/pdf\r\n\
    Content-Disposition: attachment; filename=\"a.pdf\"\r\n\r\n%PDF-1.7\n%%EOF\r\n";
const PDF_PART: &str = "(\"APPLICATION\" \"PDF\" (\"NAME\" \"a.pdf\") NIL NIL \"7BIT\" 100)";
const TEXT_PART: &str = "(\"TEXT\" \"PLAIN\" (\"CHARSET\" \"utf-8\") NIL NIL \"7BIT\" 10 1)";

/// UID 1 has no PDF, UID 3 has a structure that does not parse.
fn structure(uid: u32) -> String {
    match uid {
        1 => TEXT_PART.to_string(),
        3 => "(broken)".to_string(),
        _ => format!("({TEXT_PART}{PDF_PART} \"MIXED\")"),
    }
}

#[derive(Clone, Copy)]
struct Server {
    /// The only login name accepted.
    user: &'static str,
    /// Mailboxes whose name contains this do not open.
    broken: &'static str,
    uids: &'static str,
}

const SERVER: Server = Server {
    user: "someone",
    broken: "never",
    uids: "2",
};

type Log = Arc<Mutex<Vec<(usize, String)>>>;

async fn serve(stream: DuplexStream, server: Server, connection: usize, log: Log) {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let (tag, command) = line.trim_end().split_once(' ').unwrap();
        log.lock().unwrap().push((connection, command.to_string()));
        let ok = |data: String| format!("{data}{tag} OK done\r\n");
        let no = format!("{tag} NO rejected {SECRET} {ACCOUNT}\r\n");
        let reply = if let Some(login) = command.strip_prefix("LOGIN ") {
            if login.starts_with(&format!("\"{}\" ", server.user)) {
                ok(String::new())
            } else {
                no
            }
        } else if command.starts_with("LIST ") {
            let boxes = [
                ("", "INBOX"),
                ("", "Archive"),
                ("", "Bank \\\"x\\\" &AOk-"),
                ("\\Noselect", "Parent"),
                ("\\Junk", "Junk"),
                ("\\Trash", "Deleted Messages"),
                ("\\Drafts", "Drafts"),
                ("\\Sent", "Sent Messages"),
            ];
            ok(boxes
                .iter()
                .map(|(flag, name)| format!("* LIST ({flag}) \"/\" \"{name}\"\r\n"))
                .collect())
        } else if command.starts_with("EXAMINE ") {
            if command.contains(server.broken) {
                no
            } else {
                ok("* 1 EXISTS\r\n".to_string())
            }
        } else if command.starts_with("UID SEARCH ") {
            ok(format!("* SEARCH {}\r\n", server.uids))
        } else if let Some(fetch) = command.strip_prefix("UID FETCH ") {
            let (uid, items) = fetch.split_once(' ').unwrap();
            let uid: u32 = uid.parse().unwrap();
            ok(if items == "(BODYSTRUCTURE)" {
                format!("* 1 FETCH (UID {uid} BODYSTRUCTURE {})\r\n", structure(uid))
            } else if items.contains("RFC822.SIZE") {
                format!("* 1 FETCH (UID {uid} RFC822.SIZE 500 INTERNALDATE \"05-Mar-2026 10:00:00 +0000\")\r\n")
            } else {
                assert_eq!(items, "BODY.PEEK[]");
                format!(
                    "* 1 FETCH (UID {uid} BODY[] {{{}}}\r\n{MESSAGE})\r\n",
                    MESSAGE.len()
                )
            })
        } else if command == "LOGOUT" {
            ok("* BYE\r\n".to_string())
        } else {
            panic!("forbidden command: {command}");
        };
        if stream.write_all(reply.as_bytes()).await.is_err() {
            return;
        }
    }
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("email-mcp-icloud-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

type Outcome = (Result<(), &'static str>, String, Vec<(usize, String)>);

async fn run(out: &Path, server: Server, max: usize) -> Outcome {
    run_as(ACCOUNT, out, server, max).await
}

async fn run_as(account: &str, out: &Path, server: Server, max: usize) -> Outcome {
    let credential = keychain::Credential {
        account: account.to_string(),
        password: SECRET.to_string(),
    };
    let since = chrono::NaiveDate::from_ymd_opt(2026, 3, 1).unwrap();
    let options = fetch_pdfs::Options {
        service: "svc".to_string(),
        login: None,
        source: fetch_pdfs::Source::ICloud {
            since,
            from: Vec::new(),
        },
        out: out.to_path_buf(),
        max,
        list_only: false,
        cursor: None,
    };
    let log = Log::default();
    let mut connections = 0;
    let shared = log.clone();
    let connect = move || {
        connections += 1;
        let (client, side) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve(side, server, connections, shared.clone()));
        std::future::ready(Ok(client))
    };
    let criteria = icloud_mail::criteria(since, &[]).unwrap();
    let mut output = Vec::new();
    let result = icloud_mail::run(connect, &credential, &criteria, &options, &mut output).await;
    let commands = log.lock().unwrap().clone();
    (result, String::from_utf8(output).unwrap(), commands)
}

fn summary(output: &str) -> Value {
    serde_json::from_str(output.lines().last().unwrap()).unwrap()
}

fn count(commands: &[(usize, String)], prefix: &str) -> usize {
    commands
        .iter()
        .filter(|(_, c)| c.starts_with(prefix))
        .count()
}

#[tokio::test]
async fn reads_every_received_mailbox_and_keeps_one_copy() {
    let out = temp("boxes");
    let (result, output, commands) = run(&out, SERVER, 50).await;
    assert_eq!(result, Ok(()));
    let examined: Vec<&str> = commands
        .iter()
        .filter_map(|(_, c)| c.strip_prefix("EXAMINE "))
        .collect();
    assert_eq!(
        examined,
        ["\"INBOX\"", "\"Archive\"", "\"Bank \\\"x\\\" &AOk-\""]
    );
    let summary = summary(&output);
    assert_eq!(summary["messages_matched"], 3);
    assert_eq!(summary["saved"], 1);
    assert_eq!(summary["already_saved"], 2);
    assert_eq!(summary["mailboxes_failed"], 0);
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);
    assert!(!output.contains(ACCOUNT) && !output.contains(SECRET));
    assert_eq!(count(&commands, "UID SEARCH SINCE 1-Mar-2026"), 3);
}

#[tokio::test]
async fn max_counts_across_mailboxes() {
    let (_, output, commands) = run(&temp("max"), SERVER, 2).await;
    assert_eq!(summary(&output)["messages_matched"], 3);
    assert_eq!(count(&commands, "UID FETCH 2 BODY.PEEK[]"), 2);
}

#[tokio::test]
async fn login_uses_the_short_name_then_the_address_on_a_new_connection() {
    let (result, _, commands) = run(&temp("short"), SERVER, 50).await;
    assert_eq!(result, Ok(()));
    assert_eq!(count(&commands, "LOGIN "), 1);

    let full = Server {
        user: ACCOUNT,
        ..SERVER
    };
    let (result, _, commands) = run(&temp("full"), full, 50).await;
    assert_eq!(result, Ok(()));
    let logins: Vec<usize> = commands
        .iter()
        .filter(|(_, c)| c.starts_with("LOGIN "))
        .map(|(n, _)| *n)
        .collect();
    assert_eq!(logins, [1, 2]);

    let nobody = Server {
        user: "nobody",
        ..SERVER
    };
    let (result, output, commands) = run(&temp("nobody"), nobody, 50).await;
    assert_eq!(result, Err("login_failed"));
    assert!(output.is_empty());
    assert_eq!(count(&commands, "LOGIN "), 2);
}

#[tokio::test]
async fn an_own_domain_never_logs_in_with_the_short_name() {
    const OWN: &str = "someone@example.com";
    let own = Server {
        user: OWN,
        ..SERVER
    };
    let (result, _, commands) = run_as(OWN, &temp("own"), own, 50).await;
    assert_eq!(result, Ok(()));
    assert_eq!(count(&commands, "LOGIN "), 1);

    // SERVER accepts only the short name, which must not be tried.
    let (result, _, commands) = run_as(OWN, &temp("own-short"), SERVER, 50).await;
    assert_eq!(result, Err("login_failed"));
    assert_eq!(count(&commands, "LOGIN "), 1);
}

#[tokio::test]
async fn a_message_without_pdf_is_not_downloaded_and_a_broken_structure_is() {
    let server = Server {
        uids: "1",
        ..SERVER
    };
    let (_, output, commands) = run(&temp("nopdf"), server, 50).await;
    assert_eq!(summary(&output)["saved"], 0);
    assert_eq!(count(&commands, "UID FETCH 1 BODY.PEEK"), 0);

    let server = Server {
        uids: "3",
        ..SERVER
    };
    let (result, output, commands) = run(&temp("broken"), server, 1).await;
    assert_eq!(result, Ok(()));
    assert_eq!(summary(&output)["saved"], 1);
    assert_eq!(count(&commands, "LOGIN "), 2);
}

#[tokio::test]
async fn mailboxes_that_do_not_open_are_counted() {
    let one = Server {
        broken: "Archive",
        ..SERVER
    };
    let (result, output, _) = run(&temp("one"), one, 50).await;
    assert_eq!(result, Ok(()));
    assert_eq!(summary(&output)["mailboxes_failed"], 1);

    let all = Server {
        broken: "",
        ..SERVER
    };
    let (result, output, _) = run(&temp("all"), all, 50).await;
    assert_eq!(result, Err("mailbox_missing"));
    assert!(output.is_empty());
}

#[test]
fn senders_become_nested_ors() {
    let since = chrono::NaiveDate::from_ymd_opt(2026, 11, 9).unwrap();
    let from = ["a\"b".to_string(), "c".to_string(), "d".to_string()];
    assert_eq!(
        icloud_mail::criteria(since, &from).unwrap(),
        "SINCE 9-Nov-2026 OR FROM \"a\\\"b\" OR FROM \"c\" FROM \"d\""
    );
    assert_eq!(
        icloud_mail::criteria(since, &["a\r\nb".to_string()]),
        Err("query_invalid")
    );
}

#[test]
fn options_of_the_other_provider_are_refused() {
    let parse = |extra: &[&str]| {
        let mut args = vec!["--keychain-service", "svc", "--out", "/nonexistent-dir"];
        args.extend_from_slice(extra);
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        fetch_pdfs::parse_args(&args).err()
    };
    let icloud = ["--provider", "icloud", "--since", "2026-03-01"];
    // The directory is checked last: these options are otherwise accepted.
    assert_eq!(parse(&icloud), Some("out_invalid"));
    assert_eq!(parse(&["--query", "x"]), Some("out_invalid"));
    for bad in [
        &["--query", "x", "--since", "2026-03-01"][..],
        &["--query", "x", "--from", "a"],
        &["--provider", "icloud"],
        &["--provider", "icloud", "--since", "2026-3-1"],
        &[
            "--provider",
            "icloud",
            "--since",
            "2026-03-01",
            "--query",
            "x",
        ],
        &["--provider", "outlook", "--query", "x"],
    ] {
        assert_eq!(parse(bad), Some("usage_invalid"), "{bad:?}");
    }
    let mut many = icloud.to_vec();
    for _ in 0..21 {
        many.extend(["--from", "a"]);
    }
    assert_eq!(parse(&many), Some("usage_invalid"));
}
