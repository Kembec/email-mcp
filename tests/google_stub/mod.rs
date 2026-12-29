//! A local HTTP stub of Google's token endpoint and Gmail API. All data is made up.

pub mod person;

use crate::{gmail_login, keychain};
use base64::engine::general_purpose::URL_SAFE;
use base64::Engine;
use serde_json::{json, Value};
use std::io;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const ACCESS: &str = "access-token-value";
pub const REFRESH: &str = "refresh-token-value";
pub const SECRET: &str = "client-secret-value";
pub const ACCOUNT: &str = "a@example.com";
pub const READ: &str = "https://www.googleapis.com/auth/gmail.readonly";
/// 2026-03-04, 04:53:20 UTC.
pub const NEWEST_MILLIS: u64 = 1_772_600_000_000;
pub const EMAIL: &str = "https://www.googleapis.com/auth/userinfo.email";

#[derive(Clone)]
pub struct Google {
    pub scope: String,
    pub owner: &'static str,
    pub token_error: Option<&'static str>,
    /// Joined to the answer of the token address, over what it says by default.
    pub token_extra: Value,
    /// Ids newest first; each is a message a day older than the one before it.
    pub ids: Vec<&'static str>,
    pub page_size: usize,
    pub endless: bool,
    pub broken: Vec<&'static str>,
    /// Listed, but no longer there when read whole.
    pub gone: Vec<&'static str>,
}

pub fn google() -> Google {
    Google {
        scope: format!("{READ} {EMAIL} openid"),
        owner: ACCOUNT,
        token_error: None,
        token_extra: json!({}),
        ids: vec!["m1", "m2", "m3"],
        page_size: 2,
        endless: false,
        broken: Vec::new(),
        gone: Vec::new(),
    }
}

/// Method, path and body of each request.
pub type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

pub fn reply(google: &Google, path: &str) -> (u16, Value) {
    if path == "/token" {
        return match google.token_error {
            Some(error) => (400, json!({ "error": error })),
            None => {
                let mut body = json!({ "access_token": ACCESS, "refresh_token": REFRESH, "scope": google.scope });
                let extra = google.token_extra.as_object().unwrap().clone();
                body.as_object_mut().unwrap().extend(extra);
                (200, body)
            }
        };
    }
    if path == "/api/users/me/profile" {
        return (200, json!({ "emailAddress": google.owner }));
    }
    let rest = path.strip_prefix("/api/users/me/messages").expect(path);
    if let Some(query) = rest.strip_prefix('?') {
        let skip: usize = query
            .split_once("&pageToken=")
            .map_or(0, |(_, n)| n.parse().unwrap());
        let next = skip + google.page_size;
        let page: Vec<Value> = google
            .ids
            .iter()
            .skip(skip)
            .take(google.page_size)
            .map(|id| json!({ "id": id }))
            .collect();
        let mut body = json!({ "messages": page });
        if google.endless || next < google.ids.len() {
            body["nextPageToken"] = json!(next.to_string());
        }
        return (200, body);
    }
    let (id, query) = rest[1..].split_once('?').unwrap();
    if google.broken.contains(&id) {
        return (500, json!({}));
    }
    let place = google.ids.iter().position(|known| *known == id).unwrap();
    let millis = NEWEST_MILLIS - place as u64 * 86_400_000;
    if query == "format=raw" {
        if google.gone.contains(&id) {
            return (404, json!({}));
        }
        let raw = format!(
            "From: Bank <alerts@bank.example>\r\nContent-Type: application/pdf\r\n\
             Content-Disposition: attachment; filename=\"{id}.pdf\"\r\n\r\n\
             %PDF-1.7\n{id} \u{fb}\u{ff}\n%%EOF\r\n"
        );
        return (200, json!({ "id": id, "raw": URL_SAFE.encode(raw) }));
    }
    if query == "format=minimal" {
        return (200, json!({ "internalDate": millis.to_string() }));
    }
    assert!(query.starts_with("format=metadata&"), "{query}");
    let message = json!({
        "internalDate": millis.to_string(),
        "snippet": "Tom &amp; Ana&#39;s   &lt;note&gt; & more",
        "payload": { "headers": [
            { "name": "Message-Id", "value": format!("<{id}@example.com>") },
            { "name": "From", "value": "=?utf-8?q?Mar=C3=ADa?= <maria@example.com>" },
            { "name": "To", "value": "a@example.com, B <b@example.com>" },
            { "name": "Subject", "value": "Reunión" },
        ] },
    });
    (200, message)
}

pub async fn read_request(stream: &mut TcpStream) -> (String, String) {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let text = String::from_utf8_lossy(&raw).to_string();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .map_or(0, |(_, value)| value.trim().parse().unwrap());
            if body.len() >= length {
                return (head.to_string(), body.to_string());
            }
        }
        let read = stream.read(&mut chunk).await.unwrap_or(0);
        assert!(read > 0, "request cut short");
        raw.extend_from_slice(&chunk[..read]);
    }
}

pub async fn start(google: Google) -> (gmail_login::Endpoints, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Seen::default();
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (head, body) = read_request(&mut stream).await;
            let mut parts = head.lines().next().unwrap().split(' ');
            let (method, path) = (parts.next().unwrap(), parts.next().unwrap());
            if path != "/token" {
                assert_eq!(method, "GET", "the mailbox is only read");
                assert!(head.contains(&format!("Bearer {ACCESS}")));
            }
            log.lock()
                .unwrap()
                .push((method.to_string(), path.to_string(), body));
            let (status, body) = reply(&google, path);
            let body = body.to_string();
            let answer = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(answer.as_bytes()).await;
        }
    });
    let at = gmail_login::Endpoints {
        auth: format!("{base}/auth"),
        token: format!("{base}/token"),
        api: format!("{base}/api"),
    };
    (at, seen)
}

pub struct Entry(pub String);

impl keychain::SecurityRunner for Entry {
    fn run(&self, args: &[&str]) -> io::Result<Option<Vec<u8>>> {
        Ok(Some(match args.last() {
            Some(&"-w") => self.0.clone().into_bytes(),
            _ => b"    \"acct\"<blob>=\"client\"\n".to_vec(),
        }))
    }
}

pub fn client() -> gmail_login::Client {
    let json = json!({ "installed": { "client_id": "id-1", "client_secret": SECRET } });
    gmail_login::load_client("svc", &Entry(json.to_string())).unwrap()
}
