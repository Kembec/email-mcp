//! `search --provider outlook` against a local HTTP stub of Graph. All data is made up.
#![allow(dead_code)]

use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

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

const TOKEN: &str = "access-token-value";

fn mail(id: &str, received: &str, folder: &str) -> Value {
    json!({
        "id": id,
        "receivedDateTime": received,
        "from": { "emailAddress": { "name": "María Peña", "address": "maria@example.com" } },
        "toRecipients": [ { "emailAddress": { "address": "a@example.com" } } ],
        "subject": "Reunión",
        "bodyPreview": "Hola\r\n\r\n   señor",
        "parentFolderId": folder,
    })
}

#[derive(Clone)]
struct Graph {
    mails: Vec<Value>,
    status: u16,
    foreign_next_link: bool,
}

type Seen = Arc<Mutex<Vec<String>>>;

/// Two messages a page, in the order given.
fn reply(graph: &Graph, path: &str, base: &str) -> (u16, String) {
    if graph.status != 200 {
        return (graph.status, format!("{{\"error\":\"{TOKEN}\"}}"));
    }
    if let Some(folder) = path.strip_prefix("/me/mailFolders/") {
        let name = folder.split('?').next().unwrap();
        return (200, json!({ "id": format!("{name}-id") }).to_string());
    }
    assert!(path.starts_with("/me/messages?"), "{path}");
    let skip: usize = path
        .split_once("&page=")
        .map_or(0, |(_, n)| n.parse().unwrap());
    let page: Vec<&Value> = graph.mails.iter().skip(skip).take(2).collect();
    let mut body = json!({ "value": page });
    if skip + 2 < graph.mails.len() {
        let base = if graph.foreign_next_link {
            "http://elsewhere.invalid"
        } else {
            base
        };
        body["@odata.nextLink"] = json!(format!("{base}/me/messages?x=1&page={}", skip + 2));
    }
    (200, body.to_string())
}

async fn start(graph: Graph) -> (outlook_login::Session, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Seen::default();
    let (log, address) = (seen.clone(), base.clone());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut chunk).await.unwrap_or(0);
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..read]);
            }
            let head = String::from_utf8_lossy(&raw).to_string();
            let request = head.lines().next().unwrap_or_default();
            let mut parts = request.split(' ');
            let (method, path) = (parts.next().unwrap(), parts.next().unwrap());
            assert_eq!(method, "GET", "the mailbox is only read");
            assert!(head.contains(&format!("Bearer {TOKEN}")));
            log.lock().unwrap().push(path.to_string());
            let (status, body) = reply(&graph, path, &address);
            let answer = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(answer.as_bytes()).await;
        }
    });
    let session = outlook_login::Session {
        http: outlook_login::http().unwrap(),
        graph: base,
        access_token: TOKEN.to_string(),
    };
    (session, seen)
}

fn graph(mails: Vec<Value>) -> Graph {
    Graph {
        mails,
        status: 200,
        foreign_next_link: false,
    }
}

async fn run(
    state: Graph,
    text: &str,
    since: Option<(i32, u32, u32)>,
    max: usize,
) -> (Result<(), &'static str>, Vec<Value>, Vec<String>) {
    let (session, seen) = start(state).await;
    let options = mail_search::Options {
        provider: mail_search::Provider::Outlook {
            client_id: String::new(),
        },
        service: "svc".to_string(),
        login: None,
        text: text.to_string(),
        since: since.and_then(|(y, m, d)| chrono::NaiveDate::from_ymd_opt(y, m, d)),
        max,
    };
    let mut output = Vec::new();
    let result = mail_search::run_outlook(&session, &options, &mut output).await;
    let output = String::from_utf8(output).unwrap();
    assert!(!output.contains(TOKEN));
    let lines = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let seen = seen.lock().unwrap().clone();
    (result, lines, seen)
}

fn search_value(seen: &[String]) -> String {
    let path = seen.iter().find(|p| p.contains("$search=")).unwrap();
    let value = path.split_once("$search=").unwrap().1;
    let value = value.split('&').next().unwrap();
    urlencoding::decode(value).unwrap().into_owned()
}

#[tokio::test]
async fn filters_by_date_and_folder_and_prints_the_newest_first() {
    let mails = vec![
        mail("old", "2026-02-28T23:59:59Z", "inbox-id"),
        mail("junk", "2026-03-09T00:00:00Z", "junkemail-id"),
        mail("first", "2026-03-01T00:00:00Z", "inbox-id"),
        mail("deleted", "2026-03-09T00:00:00Z", "deleteditems-id"),
        mail("draft", "2026-03-09T00:00:00Z", "drafts-id"),
        mail("sent", "2026-03-05T12:00:00Z", "sentitems-id"),
        mail("middle", "2026-03-02T00:00:00Z", "inbox-id"),
    ];
    let (result, lines, seen) = run(graph(mails), "reunión", Some((2026, 3, 1)), 2).await;
    assert_eq!(result, Ok(()));
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["id"], "sent");
    assert_eq!(lines[1]["id"], "middle");
    assert_eq!(lines[0]["date"], "2026-03-05T12:00:00Z");
    assert_eq!(lines[0]["from"]["name"], "María Peña");
    assert_eq!(lines[0]["to"][0], "a@example.com");
    assert_eq!(lines[0]["snippet"], "Hola señor");
    assert_eq!(lines[2]["messages_matched"], 3);
    assert_eq!(lines[2]["returned"], 2);
    assert_eq!(lines[2]["mailboxes_failed"], 0);
    assert_eq!(search_value(&seen), "\"\\\"reunión\\\"\"");
    assert!(seen
        .iter()
        .all(|p| !p.contains("$filter") && !p.contains("$value")));
}

#[tokio::test]
async fn every_word_is_required() {
    let (result, _, seen) = run(graph(Vec::new()), "ana reunión", None, 10).await;
    assert_eq!(result, Ok(()));
    assert_eq!(search_value(&seen), r#""\"ana\" AND \"reunión\"""#);
}

#[tokio::test]
async fn operators_and_injection_stay_quoted() {
    let (_, _, seen) = run(graph(Vec::new()), "ana OR from:x", None, 10).await;
    assert_eq!(
        search_value(&seen),
        r#""\"ana\" AND \"OR\" AND \"from:x\"""#
    );

    let attack = "x\" a&$filter=#\\";
    let (result, _, seen) = run(graph(Vec::new()), attack, None, 10).await;
    assert_eq!(result, Ok(()));
    assert_eq!(search_value(&seen), r#""\"x\" AND \"a&$filter=#\"""#);
    assert!(seen.iter().all(|p| !p.contains("&$filter")));

    for bad in ["a\r\nb", "\0", "", "\"\\", "1 2 3 4 5 6 7 8 9"] {
        let (result, lines, seen) = run(graph(Vec::new()), bad, None, 10).await;
        assert_eq!(result, Err("query_invalid"), "{bad:?}");
        assert!(lines.is_empty() && seen.is_empty());
    }
}

#[tokio::test]
async fn no_match_is_success() {
    let (result, lines, _) = run(graph(Vec::new()), "nothing", None, 10).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        lines,
        [json!({ "messages_matched": 0, "returned": 0, "mailboxes_failed": 0 })]
    );
}

#[tokio::test]
async fn failures_are_codes_and_print_nothing() {
    let refused = Graph {
        status: 401,
        ..graph(Vec::new())
    };
    let (result, lines, _) = run(refused, "x", None, 10).await;
    assert_eq!(result, Err("login_expired"));
    assert!(lines.is_empty());

    let mails = (0..3)
        .map(|n| mail(&n.to_string(), "2026-03-01T00:00:00Z", "inbox-id"))
        .collect();
    let foreign = Graph {
        foreign_next_link: true,
        ..graph(mails)
    };
    let (result, lines, _) = run(foreign, "x", None, 10).await;
    assert_eq!(result, Err("provider_error"));
    assert!(lines.is_empty());
}
