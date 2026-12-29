//! `search` for Gmail and iCloud against an in-memory IMAP server.
#![allow(dead_code)]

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
mod imap_stub;
#[path = "../src/keychain.rs"]
mod keychain;
#[path = "../src/mail_search.rs"]
mod mail_search;
#[path = "../src/mail_search_gmail.rs"]
mod mail_search_gmail;
#[path = "../src/mail_search_graph.rs"]
mod mail_search_graph;
#[path = "../src/mail_search_imap.rs"]
mod mail_search_imap;
#[path = "../src/outlook_login.rs"]
mod outlook_login;
#[path = "../src/outlook_mail.rs"]
mod outlook_mail;
#[path = "../src/pdf_parts.rs"]
mod pdf_parts;
#[path = "../src/policy.rs"]
mod policy;

use imap_stub::*;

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
    assert_eq!(found.lines[2]["complete"], true);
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
    assert_eq!(found.lines.last().unwrap()["complete"], false);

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
    let since_only = ["--provider", "gmail", "--since", "2026-03-01"];
    assert_eq!(parse(&since_only), Ok(10));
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
        &["--provider", "gmail", "--text"],
        &["--provider", "gmail"],
        &["--provider", "icloud", "--max", "3"],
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
