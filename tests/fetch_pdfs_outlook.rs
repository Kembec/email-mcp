//! `outlook-login` and `fetch-pdfs --provider outlook` against a local HTTP server that
//! plays both Microsoft addresses.
#![allow(dead_code)]

use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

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

use outlook_login::Endpoints;

const ACCOUNT: &str = "someone@example.com";
const CLIENT: &str = "00000000-0000-4000-8000-000000000000";
const ACCESS: &str = "access-token-value";
const GRANT: &str = "first-grant-value";
const NEXT_GRANT: &str = "second-grant-value";
const READING: &str = "https://graph.microsoft.com/Mail.Read User.Read";

#[derive(Clone)]
struct Mail {
    id: &'static str,
    received: &'static str,
    from: &'static str,
    folder: &'static str,
    file: &'static str,
    body: &'static str,
}

fn mail(id: &'static str, received: &'static str) -> Mail {
    Mail {
        id,
        received,
        from: "alerts@bank.example",
        folder: "inbox-id",
        file: id,
        body: id,
    }
}

struct Microsoft {
    /// Answers of the token address, in order; the last one repeats.
    tokens: Vec<(u16, Value)>,
    owner: &'static str,
    mails: Vec<Mail>,
    page_size: usize,
    foreign_next_link: bool,
    gone: Vec<&'static str>,
    seen: Vec<String>,
}

type Shared = Arc<Mutex<Microsoft>>;

fn microsoft(mails: Vec<Mail>) -> Microsoft {
    Microsoft {
        tokens: vec![granted(READING)],
        owner: ACCOUNT,
        mails,
        page_size: 100,
        foreign_next_link: false,
        gone: Vec::new(),
        seen: Vec::new(),
    }
}

fn granted(scope: &str) -> (u16, Value) {
    let grant = json!({ "access_token": ACCESS, "refresh_token": NEXT_GRANT, "scope": scope });
    (200, grant)
}

fn refused(error: &str) -> (u16, Value) {
    (400, json!({ "error": error }))
}

async fn start(state: Microsoft) -> (Endpoints, Shared) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let shared = Arc::new(Mutex::new(state));
    let (state, graph) = (shared.clone(), format!("{base}/graph"));
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(stream, state.clone(), graph.clone()));
        }
    });
    let at = Endpoints {
        login: format!("{base}/login"),
        graph: format!("{base}/graph"),
    };
    (at, shared)
}

async fn answer(mut stream: TcpStream, state: Shared, graph: String) {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head, body) = loop {
        let read = stream.read(&mut chunk).await.unwrap_or(0);
        if read == 0 {
            return;
        }
        raw.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&raw).to_string();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let expected = head
            .lines()
            .find_map(|l| {
                l.to_ascii_lowercase()
                    .strip_prefix("content-length: ")?
                    .parse()
                    .ok()
            })
            .unwrap_or(0);
        if body.len() >= expected {
            break (head.to_string(), body.to_string());
        }
    };
    let request = head.lines().next().unwrap().to_string();
    let mut parts = request.split(' ');
    let (method, path) = (parts.next().unwrap(), parts.next().unwrap());
    let (status, answer) = {
        let mut state = state.lock().unwrap();
        state.seen.push(format!("{method} {path} {body}"));
        if path.starts_with("/graph/") {
            assert_eq!(method, "GET", "the mailbox is only read");
            assert!(
                head.contains(&format!("Bearer {ACCESS}")),
                "no token: {path}"
            );
            mailbox(&state, &path["/graph".len()..], &graph)
        } else {
            assert_eq!(method, "POST");
            assert!(!head.contains("Bearer"));
            login(&mut state, path)
        }
    };
    let reply = format!(
        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    );
    let _ = stream.write_all(reply.as_bytes()).await;
}

fn login(state: &mut Microsoft, path: &str) -> (u16, String) {
    if path == "/login/devicecode" {
        let code = json!({
            "device_code": "device-secret", "user_code": "ABCD1234",
            "verification_uri": "https://login.example/device", "expires_in": 60, "interval": 0,
        });
        return (200, code.to_string());
    }
    assert_eq!(path, "/login/token");
    let (status, body) = if state.tokens.len() > 1 {
        state.tokens.remove(0)
    } else {
        state.tokens[0].clone()
    };
    (status, body.to_string())
}

fn mailbox(state: &Microsoft, path: &str, graph: &str) -> (u16, String) {
    if path.starts_with("/me?") {
        let me = json!({ "mail": null, "userPrincipalName": state.owner });
        return (200, me.to_string());
    }
    if let Some(folder) = path.strip_prefix("/me/mailFolders/") {
        let name = folder.split('?').next().unwrap();
        if name == "drafts" {
            return (404, "{}".to_string());
        }
        return (200, json!({ "id": format!("{name}-id") }).to_string());
    }
    if let Some(id) = path.strip_prefix("/me/messages/") {
        let id = id.strip_suffix("/$value").expect("only whole messages");
        if state.gone.contains(&id) {
            return (404, "{}".to_string());
        }
        let mail = state.mails.iter().find(|m| m.id == id).unwrap();
        let raw = format!(
            "From: Bank <{}>\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; \
             filename=\"{}.pdf\"\r\n\r\n%PDF-1.7\n{}\n%%EOF\r\n",
            mail.from, mail.file, mail.body
        );
        return (200, raw);
    }
    assert!(path.starts_with("/me/messages?"), "unexpected: {path}");
    let skip: usize = path
        .split("&skip=")
        .nth(1)
        .map_or(0, |n| n.parse().unwrap());
    let page: Vec<Value> = state.mails[skip..]
        .iter()
        .take(state.page_size)
        .map(|m| {
            json!({
                "id": m.id, "receivedDateTime": m.received, "parentFolderId": m.folder,
                "from": { "emailAddress": { "address": m.from } },
            })
        })
        .collect();
    let mut body = json!({ "value": page });
    let next = skip + state.page_size;
    if state.foreign_next_link {
        body["@odata.nextLink"] = json!("http://127.0.0.1:9/graph/me/messages");
    } else if next < state.mails.len() {
        body["@odata.nextLink"] = json!(format!("{graph}/me/messages?page&skip={next}"));
    }
    (200, body.to_string())
}

type Saved = Arc<Mutex<Vec<String>>>;

async fn sign_in(state: Microsoft) -> (Result<(), &'static str>, Vec<String>, String) {
    let (at, _) = start(state).await;
    let saved = Saved::default();
    let save = |token: &str| {
        saved.lock().unwrap().push(token.to_string());
        Ok(())
    };
    let mut output = Vec::new();
    let http = outlook_login::http().unwrap();
    let outcome = outlook_login::connect(&http, &at, CLIENT, ACCOUNT, &save, &mut output).await;
    let kept = saved.lock().unwrap().clone();
    (outcome, kept, String::from_utf8(output).unwrap())
}

#[tokio::test]
async fn sign_in_waits_for_the_person_and_keeps_the_grant_without_showing_it() {
    let mut state = microsoft(Vec::new());
    let pending = refused("authorization_pending");
    state.tokens = vec![pending.clone(), pending, granted(READING)];
    let (outcome, kept, output) = sign_in(state).await;
    assert_eq!(outcome, Ok(()));
    assert_eq!(kept, [NEXT_GRANT]);
    assert!(output.contains("ABCD1234") && output.contains("https://login.example/device"));
    assert!(output.contains("\"connected\""));
    for secret in [NEXT_GRANT, ACCESS, "device-secret", ACCOUNT] {
        assert!(!output.contains(secret), "{output}");
    }
}

#[tokio::test]
async fn sign_in_keeps_nothing_when_it_is_not_exactly_what_was_asked() {
    let mut other_account = microsoft(Vec::new());
    other_account.owner = "another@example.com";
    let mut can_send = microsoft(Vec::new());
    can_send.tokens = vec![granted("Mail.Read Mail.Send User.Read")];
    let mut expired = microsoft(Vec::new());
    expired.tokens = vec![refused("expired_token")];
    let mut declined = microsoft(Vec::new());
    declined.tokens = vec![refused("authorization_declined")];
    let mut once = microsoft(Vec::new());
    once.tokens = vec![(200, json!({ "access_token": ACCESS, "scope": READING }))];
    for (state, code) in [
        (other_account, "account_mismatch"),
        (can_send, "scope_excessive"),
        (expired, "code_expired"),
        (declined, "login_declined"),
        (once, "grant_not_renewable"),
    ] {
        let (outcome, kept, output) = sign_in(state).await;
        assert_eq!(outcome, Err(code));
        assert!(kept.is_empty(), "{code}");
        assert!(!output.contains("connected"), "{code}");
    }
}

fn credential() -> keychain::Credential {
    keychain::Credential {
        account: ACCOUNT.to_string(),
        password: GRANT.to_string(),
    }
}

#[tokio::test]
async fn renewing_keeps_the_new_grant_before_any_mail_is_read() {
    let (at, shared) = start(microsoft(Vec::new())).await;
    let http = outlook_login::http().unwrap();
    let saved = Saved::default();
    let save = |token: &str| {
        saved.lock().unwrap().push(token.to_string());
        Ok(())
    };
    let session = outlook_login::renew(&http, &at, CLIENT, &credential(), &save).await;
    assert!(session.is_ok_and(|s| s.access_token == ACCESS));
    assert_eq!(*saved.lock().unwrap(), [NEXT_GRANT]);
    let refuses = |_: &str| Err("keychain_write_failed");
    let session = outlook_login::renew(&http, &at, CLIENT, &credential(), &refuses).await;
    assert_eq!(session.err(), Some("keychain_write_failed"));

    let shared = shared.lock().unwrap();
    assert!(shared.seen[0].contains(&format!("refresh_token={GRANT}")));
    assert!(!shared.seen.iter().any(|request| request.contains("/graph")));
}

#[tokio::test]
async fn a_withdrawn_or_wider_grant_is_refused() {
    for (token, code) in [
        (refused("invalid_grant"), "login_expired"),
        (granted("Mail.ReadWrite"), "scope_excessive"),
    ] {
        let mut state = microsoft(Vec::new());
        state.tokens = vec![token];
        let (at, _) = start(state).await;
        let http = outlook_login::http().unwrap();
        let save = |_: &str| -> Result<(), &'static str> { panic!("nothing to save") };
        let session = outlook_login::renew(&http, &at, CLIENT, &credential(), &save).await;
        assert_eq!(session.err(), Some(code));
    }
}

struct Job {
    base: PathBuf,
    max: usize,
    list_only: bool,
    from: Vec<String>,
}

fn job(tag: &str) -> Job {
    let name = format!("email-mcp-outlook-{}-{tag}", std::process::id());
    let base = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("out")).unwrap();
    Job {
        base,
        max: 50,
        list_only: false,
        from: vec!["BANK.example".to_string()],
    }
}

impl Job {
    fn files(&self) -> Vec<String> {
        let entries = std::fs::read_dir(self.base.join("out")).unwrap();
        let mut names: Vec<String> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// The outcome, the ids downloaded, and the summary with every line printed.
    async fn fetch(&self, state: Microsoft) -> (Result<(), &'static str>, Vec<String>, Vec<Value>) {
        let (at, shared) = start(state).await;
        let since = chrono::NaiveDate::from_ymd_opt(2026, 3, 1).unwrap();
        let options = fetch_pdfs::Options {
            service: "test".to_string(),
            login: None,
            source: fetch_pdfs::Source::Outlook {
                since,
                from: self.from.clone(),
                client_id: CLIENT.to_string(),
            },
            out: self.base.join("out"),
            max: self.max,
            list_only: self.list_only,
            cursor: Some(self.base.join("cursor.json")),
        };
        let session = outlook_login::Session {
            http: outlook_login::http().unwrap(),
            graph: at.graph.clone(),
            access_token: ACCESS.to_string(),
        };
        let mut output = Vec::new();
        let outcome = outlook_mail::run(
            &session,
            &credential(),
            since,
            &self.from,
            &options,
            &mut output,
        )
        .await;
        let seen = shared.lock().unwrap().seen.clone();
        let read = seen.iter().filter_map(|request| {
            let (id, _) = request
                .strip_prefix("GET /graph/me/messages/")?
                .split_once('/')?;
            Some(id.to_string())
        });
        let read = read.collect();
        let lines = String::from_utf8(output).unwrap();
        assert!(!lines.contains(ACCESS) && !lines.contains(ACCOUNT));
        let lines = lines.lines().map(|l| serde_json::from_str(l).unwrap());
        (outcome, read, lines.collect())
    }
}

fn three_mails() -> Vec<Mail> {
    vec![
        mail("one", "2026-03-05T10:00:00Z"),
        mail("two", "2026-03-06T10:00:00Z"),
        mail("three", "2026-03-07T10:00:00Z"),
    ]
}

#[tokio::test]
async fn only_what_the_bank_sent_to_a_trusted_folder_is_read() {
    let mut mails = three_mails();
    mails[1].folder = "junkemail-id";
    mails[2].from = "someone@shop.example";
    let job = job("folders");
    let (outcome, read, lines) = job.fetch(microsoft(mails)).await;
    assert_eq!(outcome, Ok(()));
    assert_eq!(read, ["one"]);
    assert_eq!(lines[0]["date"], "2026-03-05");
    assert_eq!(lines[0]["sender_domain"], "bank.example");
    assert_eq!(lines.last().unwrap()["saved"], 1);
    assert_eq!(job.files().len(), 1);
    assert!(job.files()[0].starts_with("2026-03-05-") && job.files()[0].ends_with("-one.pdf"));
}

#[tokio::test]
async fn a_second_run_reads_only_what_arrived_after_the_first() {
    let job = job("again");
    let (_, read, _) = job.fetch(microsoft(three_mails())).await;
    assert_eq!(read.len(), 3);
    let (_, read, lines) = job.fetch(microsoft(three_mails())).await;
    assert!(read.is_empty());
    assert_eq!(lines[0]["messages_matched"], 3);
    let mut mails = three_mails();
    mails.push(mail("four", "2026-03-08T10:00:00Z"));
    let (_, read, _) = job.fetch(microsoft(mails)).await;
    assert_eq!(read, ["four"]);
    assert_eq!(job.files().len(), 4);
}

#[tokio::test]
async fn a_short_run_leaves_the_rest_for_the_next_one_without_gaps() {
    let mut job = job("short");
    job.max = 2;
    let mut mails = three_mails();
    // Two of the same second share a mark: neither is read without the other.
    mails[1].received = "2026-03-07T10:00:00Z";
    let (_, read, lines) = job.fetch(microsoft(mails.clone())).await;
    assert_eq!(read, ["one"]);
    assert_eq!(lines.last().unwrap()["unread_left"], 2);
    let (_, read, lines) = job.fetch(microsoft(mails)).await;
    assert_eq!(read, ["two", "three"]);
    assert_eq!(lines.last().unwrap()["unread_left"], 0);
}

#[tokio::test]
async fn every_page_of_the_search_is_followed() {
    let mut state = microsoft(three_mails());
    state.page_size = 1;
    let (outcome, read, _) = job("pages").fetch(state).await;
    assert_eq!(outcome, Ok(()));
    assert_eq!(read.len(), 3);
}

#[tokio::test]
async fn the_token_never_follows_a_link_to_another_address() {
    let mut state = microsoft(three_mails());
    state.foreign_next_link = true;
    let job = job("foreign");
    let (outcome, read, _) = job.fetch(state).await;
    assert_eq!(outcome, Err("provider_error"));
    assert!(read.is_empty() && job.files().is_empty());
}

#[tokio::test]
async fn a_message_that_is_gone_is_said_and_does_not_stop_the_rest() {
    let mut state = microsoft(three_mails());
    state.gone = vec!["two"];
    let (outcome, _, lines) = job("gone").fetch(state).await;
    assert_eq!(outcome, Ok(()));
    assert!(lines.iter().any(|line| line["status"] == "message_gone"));
    assert_eq!(lines.last().unwrap()["saved"], 2);
}

#[tokio::test]
async fn listing_neither_writes_nor_marks_anything_as_read() {
    let mut job = job("list");
    job.list_only = true;
    let (_, read, _) = job.fetch(microsoft(three_mails())).await;
    assert_eq!(read.len(), 3);
    assert!(job.files().is_empty());
    job.list_only = false;
    let (_, read, _) = job.fetch(microsoft(three_mails())).await;
    assert_eq!(read.len(), 3);
}

#[tokio::test]
async fn a_name_conflict_holds_the_mark() {
    let job = job("conflict");
    let (_, _, lines) = job
        .fetch(microsoft(vec![mail("one", "2026-03-05T10:00:00Z")]))
        .await;
    let name = lines[0]["file_name"].as_str().unwrap().to_string();
    std::fs::write(job.base.join("out").join(name), b"other").unwrap();
    std::fs::remove_file(job.base.join("cursor.json")).unwrap();
    for _ in 0..2 {
        let (outcome, read, _) = job.fetch(microsoft(three_mails())).await;
        assert_eq!(outcome, Err("name_conflict"));
        assert!(read.contains(&"one".to_string()));
    }
}

#[test]
fn outlook_needs_its_app_id_and_a_start_date() {
    let out = job("args").base.join("out");
    let parse = |extra: &[&str]| {
        let base = ["--provider", "outlook", "--keychain-service", "x", "--out"];
        let args = base.iter().map(ToString::to_string);
        let args = args.chain([out.to_str().unwrap().to_string()]);
        let args: Vec<String> = args.chain(extra.iter().map(ToString::to_string)).collect();
        fetch_pdfs::parse_args(&args).is_ok()
    };
    assert!(parse(&["--since", "2026-03-01", "--client-id", CLIENT]));
    assert!(!parse(&["--since", "2026-03-01"]));
    assert!(!parse(&["--client-id", CLIENT]));
    assert!(!parse(&[
        "--since",
        "2026-03-01",
        "--client-id",
        "not-an-id"
    ]));
    let query = [
        "--since",
        "2026-03-01",
        "--client-id",
        CLIENT,
        "--query",
        "x",
    ];
    assert!(!parse(&query));
}
