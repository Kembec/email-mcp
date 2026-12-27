//! `search` for Gmail and iCloud against an in-memory IMAP server. All data is made up.
#![allow(dead_code)]

use serde_json::Value;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};

#[path = "../src/attachments.rs"]
mod attachments;
#[path = "../src/config.rs"]
mod config;
#[path = "../src/fetch_cursor.rs"]
mod fetch_cursor;
#[path = "../src/fetch_pdfs.rs"]
mod fetch_pdfs;
#[path = "../src/icloud.rs"]
mod icloud;
#[path = "../src/icloud_mail.rs"]
mod icloud_mail;
#[path = "../src/imap_readonly.rs"]
mod imap_readonly;
#[path = "../src/keychain.rs"]
mod keychain;
#[path = "../src/mail_search.rs"]
mod mail_search;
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

#[derive(Clone, Copy)]
struct Server {
    user: &'static str,
    broken: &'static str,
    /// UIDs every mailbox matches.
    uids: &'static str,
    refuse_search: bool,
}

const SERVER: Server = Server {
    user: "someone",
    broken: "never",
    uids: "1 2",
    refuse_search: false,
};

type Log = Arc<Mutex<Vec<String>>>;

/// UID 4 is over the body limit; in "Sent Messages" every message is a day newer.
fn day(mailbox: &str, uid: u32) -> u32 {
    uid + if mailbox.contains("Sent") { 10 } else { 0 }
}

fn headers(mailbox: &str, uid: u32) -> String {
    let tag = mailbox.replace(['"', ' '], "");
    let id = match uid {
        9 => "same@example.com".to_string(),
        _ => format!("{tag}-{uid}@example.com"),
    };
    format!(
        "Message-ID: <{id}>\r\nFrom: =?utf-8?q?Jos=C3=A9_N=C3=BA=C3=B1ez?= <jose@example.com>\r\n\
         To: a@example.com, B <b@example.com>\r\nSubject: =?utf-8?q?Reuni=C3=B3n?= {uid}\r\n\
         Content-Type: text/html; charset=utf-8\r\n\r\n"
    )
}

fn message(mailbox: &str, uid: u32) -> String {
    let long = "palabra ".repeat(100);
    format!(
        "{}<html><body><p>Hola\r\n\r\n   señor</p><p>{long}</p></body></html>\r\n",
        headers(mailbox, uid)
    )
}

fn literal(uid: u32, item: &str, data: &str) -> String {
    format!(
        "* 1 FETCH (UID {uid} {item} {{{}}}\r\n{data})\r\n",
        data.len()
    )
}

fn fetch(mailbox: &str, command: &str) -> String {
    let (uids, items) = command.split_once(' ').unwrap();
    assert!(
        !items.contains("BODY[") && items.contains("BODY.PEEK["),
        "{items}"
    );
    uids.split(',')
        .map(|uid| {
            let uid: u32 = uid.parse().unwrap();
            if items.contains("RFC822.SIZE") {
                let size = if uid == 4 { 3 << 20 } else { 500 };
                format!(
                    "* 1 FETCH (UID {uid} RFC822.SIZE {size} INTERNALDATE \"{:2}-Mar-2026 10:00:00 -0500\")\r\n",
                    day(mailbox, uid)
                )
            } else if items == "BODY.PEEK[HEADER]" {
                literal(uid, "BODY[HEADER]", &headers(mailbox, uid))
            } else {
                assert_eq!(items, "BODY.PEEK[]");
                assert_ne!(uid, 4, "a large message is not downloaded");
                literal(uid, "BODY[]", &message(mailbox, uid))
            }
        })
        .collect()
}

async fn serve(stream: DuplexStream, server: Server, log: Log) {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    let mut mailbox = String::new();
    loop {
        line.clear();
        if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let (tag, command) = line.trim_end().split_once(' ').unwrap();
        let mut command = command.to_string();
        let mut pending = command.clone();
        // One continuation for each literal; the command goes on after its bytes.
        while let Some(length) = pending
            .strip_suffix('}')
            .and_then(|c| c.rsplit_once('{'))
            .and_then(|(_, n)| n.parse::<usize>().ok())
        {
            let mut text = vec![0; length];
            stream.write_all(b"+ go ahead\r\n").await.unwrap();
            stream.read_exact(&mut text).await.unwrap();
            let mut rest = String::new();
            stream.read_line(&mut rest).await.unwrap();
            pending = rest.strip_suffix("\r\n").unwrap().to_string();
            command = format!("{command} <{}>{pending}", String::from_utf8(text).unwrap());
        }
        log.lock().unwrap().push(command.clone());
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
                ("\\All", "All Mail"),
                ("\\Junk", "Junk"),
                ("\\Trash", "Deleted Messages"),
                ("\\Drafts", "Drafts"),
                ("\\Sent", "Sent Messages"),
            ];
            ok(boxes
                .iter()
                .filter(|(flag, _)| server.user == ACCOUNT_GMAIL || *flag != "\\All")
                .map(|(flag, name)| format!("* LIST ({flag}) \"/\" \"{name}\"\r\n"))
                .collect())
        } else if let Some(name) = command.strip_prefix("EXAMINE ") {
            mailbox = name.to_string();
            if command.contains(server.broken) {
                no
            } else {
                ok("* 1 EXISTS\r\n".to_string())
            }
        } else if command.starts_with("UID SEARCH ") {
            if server.refuse_search {
                no
            } else {
                ok(format!("* SEARCH {}\r\n", server.uids))
            }
        } else if let Some(rest) = command.strip_prefix("UID FETCH ") {
            ok(fetch(&mailbox, rest))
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

const ACCOUNT_GMAIL: &str = "someone@gmail.com";
const GMAIL: Server = Server {
    user: ACCOUNT_GMAIL,
    ..SERVER
};

struct Outcome {
    result: Result<(), &'static str>,
    lines: Vec<Value>,
    output: String,
    log: Vec<String>,
}

fn options(provider: mail_search::Provider, text: &str) -> mail_search::Options {
    mail_search::Options {
        provider,
        service: "svc".to_string(),
        login: None,
        text: text.to_string(),
        since: None,
        max: 10,
    }
}

async fn run(server: Server, text: &str, since: bool, max: usize) -> Outcome {
    let gmail = server.user == ACCOUNT_GMAIL;
    let provider = if gmail {
        mail_search::Provider::Gmail
    } else {
        mail_search::Provider::ICloud
    };
    let mut options = options(provider, text);
    options.since = since.then(|| chrono::NaiveDate::from_ymd_opt(2026, 3, 1).unwrap());
    options.max = max;
    let credential = keychain::Credential {
        account: if gmail { ACCOUNT_GMAIL } else { ACCOUNT }.to_string(),
        password: SECRET.to_string(),
    };
    let log = Log::default();
    let shared = log.clone();
    let connect = move || {
        let (client, side) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve(side, server, shared.clone()));
        std::future::ready(Ok(client))
    };
    let mut output = Vec::new();
    let result = if gmail {
        let stream = connect().await.unwrap();
        mail_search::run_gmail(stream, &credential, &options, &mut output).await
    } else {
        mail_search::run_icloud(connect, &credential, &options, &mut output).await
    };
    let output = String::from_utf8(output).unwrap();
    assert!(!output.contains(SECRET));
    let lines = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let log = log.lock().unwrap().clone();
    Outcome {
        result,
        lines,
        output,
        log,
    }
}

fn starting<'a>(log: &'a [String], prefix: &str) -> Vec<&'a str> {
    log.iter()
        .filter_map(|command| command.strip_prefix(prefix))
        .collect()
}

#[tokio::test]
async fn gmail_searches_all_mail_and_prints_the_newest_first() {
    let found = run(GMAIL, "invoice", true, 10).await;
    assert_eq!(found.result, Ok(()));
    assert_eq!(starting(&found.log, "EXAMINE "), ["\"All Mail\""]);
    assert_eq!(
        starting(&found.log, "UID SEARCH "),
        ["X-GM-RAW \"\\\"invoice\\\" -in:drafts after:2026/03/01\""]
    );
    assert_eq!(found.lines.len(), 3);
    let first = &found.lines[0];
    assert_eq!(first["id"], "AllMail-2@example.com");
    assert_eq!(first["date"], "2026-03-02T15:00:00Z");
    assert_eq!(first["from"]["name"], "José Núñez");
    assert_eq!(first["from"]["address"], "jose@example.com");
    assert_eq!(first["to"][1], "b@example.com");
    assert_eq!(first["subject"], "Reunión 2");
    let snippet = first["snippet"].as_str().unwrap();
    assert!(snippet.starts_with("Hola señor palabra"), "{snippet}");
    assert_eq!(snippet.chars().count(), 500);
    assert!(!snippet.contains('<') && !snippet.contains("  "));
    assert_eq!(found.lines[2]["messages_matched"], 2);
    assert_eq!(found.lines[2]["returned"], 2);
    assert_eq!(found.lines[2]["mailboxes_failed"], 0);
}

#[tokio::test]
async fn accents_go_as_a_utf8_literal() {
    let found = run(GMAIL, "Núñez", false, 10).await;
    assert_eq!(found.result, Ok(()));
    assert_eq!(
        starting(&found.log, "UID SEARCH "),
        ["CHARSET UTF-8 X-GM-RAW {20} <\"Núñez\" -in:drafts>"]
    );
}

#[tokio::test]
async fn gmail_requires_every_word() {
    let found = run(GMAIL, "  reunión   contrato ", true, 10).await;
    assert_eq!(found.result, Ok(()));
    let query = "\"reunión\" \"contrato\" -in:drafts after:2026/03/01";
    assert_eq!(
        starting(&found.log, "UID SEARCH "),
        [format!(
            "CHARSET UTF-8 X-GM-RAW {{{}}} <{query}>",
            query.len()
        )]
    );
}

#[tokio::test]
async fn icloud_requires_every_word() {
    for (text, command) in [
        (
            "ana contrato",
            "SINCE 1-Mar-2026 TEXT \"ana\" TEXT \"contrato\"",
        ),
        (
            "ana reunión",
            "CHARSET UTF-8 SINCE 1-Mar-2026 TEXT \"ana\" TEXT {8} <reunión>",
        ),
        (
            "Núñez contrato año",
            "CHARSET UTF-8 SINCE 1-Mar-2026 TEXT {7} <Núñez> TEXT \"contrato\" TEXT {4} <año>",
        ),
    ] {
        let found = run(SERVER, text, true, 10).await;
        assert_eq!(found.result, Ok(()), "{text}");
        assert_eq!(starting(&found.log, "UID SEARCH "), [command; 2]);
    }
    let found = run(SERVER, "año", false, 10).await;
    assert_eq!(
        starting(&found.log, "UID SEARCH ")[0],
        "CHARSET UTF-8 TEXT {4} <año>"
    );
}

#[tokio::test]
async fn operators_are_only_words() {
    let found = run(GMAIL, "ana OR from:x", false, 10).await;
    assert_eq!(
        starting(&found.log, "UID SEARCH "),
        ["X-GM-RAW \"\\\"ana\\\" \\\"OR\\\" \\\"from:x\\\" -in:drafts\""]
    );
    let found = run(SERVER, "ana OR from:x", false, 10).await;
    assert_eq!(
        starting(&found.log, "UID SEARCH ")[0],
        "TEXT \"ana\" TEXT \"OR\" TEXT \"from:x\""
    );
}

#[tokio::test]
async fn icloud_reads_sent_mail_too_and_orders_across_mailboxes() {
    let found = run(SERVER, "invoice", false, 3).await;
    assert_eq!(found.result, Ok(()));
    assert_eq!(
        starting(&found.log, "EXAMINE ")[..2],
        ["\"INBOX\"", "\"Sent Messages\""]
    );
    assert_eq!(starting(&found.log, "UID SEARCH "), ["TEXT \"invoice\""; 2]);
    let ids: Vec<&str> = found.lines[..3]
        .iter()
        .map(|line| line["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "SentMessages-2@example.com",
            "SentMessages-1@example.com",
            "INBOX-2@example.com"
        ]
    );
    assert_eq!(found.lines[3]["messages_matched"], 4);
    assert_eq!(found.lines[3]["returned"], 3);
    assert_eq!(starting(&found.log, "UID FETCH 1 BODY.PEEK[]").len(), 1);
}

#[tokio::test]
async fn a_message_in_two_mailboxes_is_returned_once() {
    let server = Server {
        uids: "9",
        ..SERVER
    };
    let found = run(server, "x", false, 10).await;
    assert_eq!(found.lines.len(), 2);
    assert_eq!(found.lines[1]["messages_matched"], 2);
    assert_eq!(found.lines[1]["returned"], 1);
}

#[tokio::test]
async fn a_large_message_is_read_from_its_headers() {
    let server = Server { uids: "4", ..GMAIL };
    let found = run(server, "x", false, 10).await;
    assert_eq!(found.result, Ok(()));
    assert_eq!(found.lines[0]["subject"], "Reunión 4");
    assert_eq!(found.lines[0]["snippet"], "");
}

#[tokio::test]
async fn only_reading_commands_are_sent() {
    for server in [GMAIL, SERVER] {
        let found = run(server, "año", true, 10).await;
        for command in &found.log {
            let allowed = ["LOGIN ", "LIST ", "EXAMINE ", "UID SEARCH ", "UID FETCH "]
                .iter()
                .any(|verb| command.starts_with(verb))
                || command == "LOGOUT";
            assert!(allowed, "{command}");
            if command.starts_with("UID FETCH ") {
                assert!(command.contains("BODY.PEEK["), "{command}");
            }
        }
        assert_eq!(found.log.last().unwrap(), "LOGOUT");
    }
}

#[tokio::test]
async fn no_match_is_success() {
    for server in [GMAIL, SERVER] {
        let server = Server { uids: "", ..server };
        let found = run(server, "nothing", false, 10).await;
        assert_eq!(found.result, Ok(()));
        assert_eq!(found.lines.len(), 1);
        assert_eq!(found.lines[0]["messages_matched"], 0);
        assert_eq!(found.lines[0]["returned"], 0);
        assert!(starting(&found.log, "UID FETCH ").is_empty());
    }
}

#[tokio::test]
async fn failures_are_codes_and_print_nothing() {
    for server in [GMAIL, SERVER] {
        let nobody = Server {
            user: if server.user == ACCOUNT_GMAIL {
                ACCOUNT_GMAIL
            } else {
                "nobody"
            },
            ..server
        };
        if server.user != ACCOUNT_GMAIL {
            let found = run(nobody, "x", false, 10).await;
            assert_eq!(found.result, Err("login_failed"));
            assert!(found.output.is_empty());
        }
        let refusing = Server {
            refuse_search: true,
            ..server
        };
        for text in ["x", "ñ"] {
            let found = run(refusing, text, false, 10).await;
            assert_eq!(found.result, Err("query_invalid"));
            assert!(found.output.is_empty());
        }
    }
}

#[tokio::test]
async fn gmail_login_failure() {
    let (client, side) = tokio::io::duplex(1 << 16);
    tokio::spawn(serve(side, SERVER, Log::default()));
    let credential = keychain::Credential {
        account: ACCOUNT_GMAIL.to_string(),
        password: SECRET.to_string(),
    };
    let options = options(mail_search::Provider::Gmail, "x");
    let mut output = Vec::new();
    let result = mail_search::run_gmail(client, &credential, &options, &mut output).await;
    assert_eq!(result, Err("login_failed"));
    assert!(output.is_empty());
}

#[tokio::test]
async fn mailboxes_that_do_not_open_are_counted() {
    let one = Server {
        broken: "Sent",
        ..SERVER
    };
    let found = run(one, "x", false, 10).await;
    assert_eq!(found.result, Ok(()));
    assert_eq!(found.lines.last().unwrap()["mailboxes_failed"], 1);

    let all = Server {
        broken: "",
        ..SERVER
    };
    let found = run(all, "x", false, 10).await;
    assert_eq!(found.result, Err("mailbox_missing"));
}

#[tokio::test]
async fn injection_attempts_stay_inside_the_text() {
    for text in ["a\r\nA1 STORE 1 +FLAGS", "a\nb", "a\rb", "a\0b", "", "   "] {
        for server in [GMAIL, SERVER] {
            let found = run(server, text, false, 10).await;
            assert_eq!(found.result, Err("query_invalid"), "{text:?}");
            assert!(found.log.is_empty(), "nothing is sent for {text:?}");
        }
    }
    assert!(mail_search::check_text(&"ñ".repeat(200)).is_ok());
    assert!(mail_search::check_text(&"a".repeat(201)).is_err());

    assert!(mail_search::check_text("1 2 3 4 5 6 7 8").is_ok());
    for bad in ["1 2 3 4 5 6 7 8 9", "\" \\ \"\""] {
        assert!(mail_search::check_text(bad).is_err(), "{bad:?}");
    }

    let found = run(SERVER, "\" ALL) STORE \\", false, 10).await;
    assert_eq!(
        starting(&found.log, "UID SEARCH ")[0],
        "TEXT \"ALL)\" TEXT \"STORE\""
    );
    // In Gmail a word cannot close its quotes and add operators.
    let found = run(GMAIL, "a\" in:trash {9}", false, 10).await;
    assert_eq!(
        starting(&found.log, "UID SEARCH ")[0],
        "X-GM-RAW \"\\\"a\\\" \\\"in:trash\\\" \\\"{9}\\\" -in:drafts\""
    );
}

#[test]
fn arguments_are_checked_before_any_connection() {
    let parse = |extra: &[&str]| {
        let mut args = vec!["--keychain-service", "svc"];
        args.extend_from_slice(extra);
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        mail_search::parse_args(&args).map(|o| o.max)
    };
    let gmail = ["--provider", "gmail", "--text", "x"];
    assert_eq!(parse(&gmail), Ok(10));
    let max = |max| parse(&[&gmail[..], &["--max", max]].concat());
    assert_eq!(max("1"), Ok(1));
    assert_eq!(max("50"), Ok(50));
    for bad in ["0", "51", "x"] {
        assert_eq!(max(bad), Err("usage_invalid"));
    }
    let client = "00000000-0000-4000-8000-000000000000";
    let outlook = [
        "--provider",
        "outlook",
        "--text",
        "x",
        "--client-id",
        client,
    ];
    assert_eq!(parse(&outlook), Ok(10));
    for bad in [
        &["--text", "x"][..],
        &["--provider", "gmail"],
        &["--provider", "other", "--text", "x"],
        &["--provider", "outlook", "--text", "x"],
        &["--provider", "icloud", "--text", "x", "--client-id", client],
        &["--provider", "gmail", "--text", "x", "--since", "2026-3-1"],
        &["--provider", "gmail", "--text", "x", "--out", "/tmp"],
    ] {
        assert_eq!(parse(bad), Err("usage_invalid"), "{bad:?}");
    }
    assert_eq!(
        parse(&[&outlook[..], &["--login", "a"]].concat()),
        Err("usage_invalid")
    );
    assert_eq!(
        parse(&["--provider", "gmail", "--text", "a\nb"]),
        Err("query_invalid")
    );
}
