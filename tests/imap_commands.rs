//! No text given to the reader can carry a second command to the server.
#![allow(dead_code)]

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

#[path = "../src/imap_readonly.rs"]
mod imap_readonly;
#[path = "../src/keychain.rs"]
mod keychain;

use imap_readonly::Mailbox;

/// Accepts anything, as a real server would, and returns every line it was sent.
async fn serve(stream: DuplexStream) -> Vec<String> {
    let mut stream = BufReader::new(stream);
    let mut seen = Vec::new();
    let mut line = String::new();
    // The tag of the command under way: what follows a literal carries none.
    let mut open: Option<String> = None;
    while stream.read_line(&mut line).await.unwrap() > 0 {
        let text = line.trim_end().to_string();
        let tag = open
            .take()
            .unwrap_or_else(|| text.split(' ').next().unwrap().to_string());
        let reply = if text.ends_with('}') {
            open = Some(tag);
            "+ go on\r\n".to_string()
        } else {
            format!("* SEARCH 7\r\n{tag} OK done\r\n")
        };
        seen.push(text);
        if stream.write_all(reply.as_bytes()).await.is_err() {
            break;
        }
        line.clear();
    }
    seen
}

/// Where the text of an attempt goes in.
#[derive(Clone, Copy, Debug)]
enum Way {
    Search,
    Criteria,
    Head,
    Key,
    Value,
    Literal,
    Name,
}

const WAYS: [Way; 7] = [
    Way::Search,
    Way::Criteria,
    Way::Head,
    Way::Key,
    Way::Value,
    Way::Literal,
    Way::Name,
];

async fn attempt(way: Way, text: &str) -> (bool, Vec<String>) {
    let (client, server) = tokio::io::duplex(1 << 16);
    let server = tokio::spawn(serve(server));
    let mut mailbox = Mailbox::login_as(client, "someone", "made-up")
        .await
        .unwrap();
    // Not ASCII, so it travels as a literal.
    let literal = format!("ñ{text}");
    let done = match way {
        Way::Search => mailbox.search(text).await.is_ok(),
        Way::Criteria => mailbox.search_by(text).await.is_ok(),
        Way::Head => mailbox.search_utf8(text, &[("TEXT", "x")]).await.is_ok(),
        Way::Key => mailbox.search_utf8("ALL", &[(text, "x")]).await.is_ok(),
        Way::Value => mailbox.search_utf8("ALL", &[("TEXT", text)]).await.is_ok(),
        Way::Literal => {
            let terms = [("TEXT", literal.as_str())];
            mailbox.search_utf8("ALL", &terms).await.is_ok()
        }
        Way::Name => mailbox.examine(text).await.is_ok(),
    };
    drop(mailbox);
    (done, server.await.unwrap())
}

#[tokio::test]
async fn a_line_break_never_reaches_the_server() {
    for way in WAYS {
        for end in ["\r\n", "\n", "\r", "\0"] {
            for command in ["SELECT INBOX", "UID STORE 7 +FLAGS (\\Deleted)"] {
                let (done, seen) = attempt(way, &format!("ALL{end}X {command}")).await;
                assert!(!done, "{way:?} {end:?}");
                assert_eq!(seen.len(), 1, "only the login: {way:?} {end:?} {seen:?}");
            }
        }
    }
}

#[tokio::test]
async fn the_same_text_on_one_line_is_only_searched() {
    for way in WAYS {
        let (done, seen) = attempt(way, "ALL").await;
        assert!(done, "{way:?} {seen:?}");
        assert!(seen.len() > 1);
    }
}

/// The server asks for the text of a literal that is never sent.
#[tokio::test]
async fn an_open_literal_fails_instead_of_waiting_forever() {
    let attempt = attempt(Way::Criteria, "TEXT {3}");
    let limit = std::time::Duration::from_secs(5);
    let (done, seen) = tokio::time::timeout(limit, attempt).await.unwrap();
    assert!(!done);
    assert_eq!(seen.len(), 2, "the login and the search: {seen:?}");
}

#[tokio::test]
async fn the_login_carries_one_command_too() {
    for (user, password) in [("a\r\nX SELECT INBOX", "b"), ("a", "b\nX SELECT INBOX")] {
        let (client, server) = tokio::io::duplex(1 << 16);
        let server = tokio::spawn(serve(server));
        assert!(Mailbox::login_as(client, user, password).await.is_err());
        assert!(server.await.unwrap().is_empty());
    }
}
