//! What `search` covers, when it says it is incomplete, and how long it waits.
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

const NO_ALL: Server = Server {
    hide_all: true,
    ..GMAIL
};

#[tokio::test]
async fn gmail_without_all_mail_reads_every_mailbox_and_says_it_is_incomplete() {
    let found = run(NO_ALL, "invoice", false, 10).await;
    assert_eq!(found.result, Ok(()));
    assert_eq!(
        starting(&found.log, "EXAMINE ")[..2],
        ["\"INBOX\"", "\"Sent Messages\""]
    );
    let last = found.lines.last().unwrap();
    assert_eq!(last["messages_matched"], 4);
    assert_eq!(last["mailboxes_failed"], 0);
    assert_eq!(last["complete"], false);
}

#[tokio::test]
async fn since_alone_lists_only_received_mail() {
    let cases = [
        (
            GMAIL,
            "X-GM-RAW \"-in:drafts -in:sent after:2026/03/01\"",
            "All Mail",
            true,
        ),
        (
            NO_ALL,
            "X-GM-RAW \"-in:drafts -in:sent after:2026/03/01\"",
            "INBOX",
            false,
        ),
        (SERVER, "SINCE 1-Mar-2026", "INBOX", true),
    ];
    for (server, command, mailbox, complete) in cases {
        let found = run_with(server, None, true, 10, 5000).await;
        assert_eq!(found.result, Ok(()));
        assert_eq!(starting(&found.log, "UID SEARCH "), [command]);
        assert_eq!(starting(&found.log, "EXAMINE "), [format!("\"{mailbox}\"")]);
        assert_eq!(found.lines.len(), 3);
        assert_eq!(found.lines[2]["complete"], complete);
    }
}

#[tokio::test]
async fn neither_text_nor_since_sends_no_search() {
    for server in [GMAIL, SERVER] {
        let found = run_with(server, None, false, 10, 5000).await;
        assert_eq!(found.result, Err("usage_invalid"));
        assert!(found.log.is_empty());
    }
}

#[tokio::test]
async fn a_silent_server_ends_the_run_at_every_command() {
    for silent in ["LOGIN", "LIST", "EXAMINE", "UID SEARCH", "UID FETCH"] {
        for server in [GMAIL, SERVER] {
            let server = Server { silent, ..server };
            for text in ["x", "ñ"] {
                let found = run_with(server, Some(text), false, 10, 100).await;
                assert_eq!(found.result, Err("connection_failed"), "{silent}");
                assert!(found.output.is_empty());
            }
        }
    }
    // The results are already out when the goodbye goes unanswered.
    let server = Server {
        silent: "LOGOUT",
        ..GMAIL
    };
    let found = run_with(server, Some("x"), false, 10, 100).await;
    assert_eq!(found.result, Ok(()));
    assert_eq!(found.lines.len(), 3);
}

#[tokio::test]
async fn a_connection_that_never_opens_ends_the_run() {
    let mut options = options(mail_search::Provider::ICloud, "x");
    options.timeout = std::time::Duration::from_millis(50);
    let credential = keychain::Credential {
        account: ACCOUNT.to_string(),
        password: SECRET.to_string(),
    };
    let connect = std::future::pending::<Result<tokio::io::DuplexStream, &'static str>>;
    let mut output = Vec::new();
    let result = mail_search::run_icloud(connect, &credential, &options, &mut output).await;
    assert_eq!(result, Err("connection_failed"));
    assert!(output.is_empty());
}
