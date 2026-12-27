//! An in-memory IMAP server for the tests of `search`. All data is made up.

use crate::{keychain, mail_search};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};

pub const ACCOUNT: &str = "someone@icloud.com";
pub const SECRET: &str = "abcdefghijklmnop";

#[derive(Clone, Copy)]
pub struct Server {
    pub user: &'static str,
    pub broken: &'static str,
    /// UIDs every mailbox matches.
    pub uids: &'static str,
    pub refuse_search: bool,
    /// Gmail with All Mail hidden from IMAP.
    pub hide_all: bool,
    /// A command starting with this is never answered.
    pub silent: &'static str,
}

pub const SERVER: Server = Server {
    user: "someone",
    broken: "never",
    uids: "1 2",
    refuse_search: false,
    hide_all: false,
    silent: "never",
};

pub type Log = Arc<Mutex<Vec<String>>>;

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

pub async fn serve(stream: DuplexStream, server: Server, log: Log) {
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
        if command.starts_with(server.silent) {
            continue;
        }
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
                .filter(|(flag, _)| {
                    let shown = server.user == ACCOUNT_GMAIL && !server.hide_all;
                    shown || *flag != "\\All"
                })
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

pub const ACCOUNT_GMAIL: &str = "someone@gmail.com";
pub const GMAIL: Server = Server {
    user: ACCOUNT_GMAIL,
    ..SERVER
};

pub struct Outcome {
    pub result: Result<(), &'static str>,
    pub lines: Vec<Value>,
    pub output: String,
    pub log: Vec<String>,
}

pub fn options(provider: mail_search::Provider, text: &str) -> mail_search::Options {
    mail_search::Options {
        provider,
        service: "svc".to_string(),
        login: None,
        text: Some(text.to_string()),
        since: None,
        max: 10,
        timeout: std::time::Duration::from_secs(5),
    }
}

pub async fn run(server: Server, text: &str, since: bool, max: usize) -> Outcome {
    run_with(server, Some(text), since, max, 5000).await
}

pub async fn run_with(
    server: Server,
    text: Option<&str>,
    since: bool,
    max: usize,
    millis: u64,
) -> Outcome {
    let gmail = server.user == ACCOUNT_GMAIL;
    let provider = if gmail {
        mail_search::Provider::Gmail
    } else {
        mail_search::Provider::ICloud
    };
    let mut options = options(provider, "");
    options.text = text.map(str::to_string);
    options.timeout = std::time::Duration::from_millis(millis);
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

pub fn starting<'a>(log: &'a [String], prefix: &str) -> Vec<&'a str> {
    log.iter()
        .filter_map(|command| command.strip_prefix(prefix))
        .collect()
}
