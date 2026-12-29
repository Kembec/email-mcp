//! `search` over the Gmail API against a local stub of Google.
#![allow(dead_code)]

use serde_json::{json, Value};
use std::time::Duration;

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
mod google_stub;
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

use google_stub::*;

fn args(flags: &str) -> Result<mail_search::Options, &'static str> {
    let args: Vec<String> = flags.split(' ').map(str::to_string).collect();
    mail_search::parse_args(&args)
}

#[test]
fn the_client_flag_selects_the_api_for_gmail_only() {
    let base = "--keychain-service s --text x --provider";
    let imap = args(&format!("{base} gmail")).unwrap();
    assert!(matches!(imap.provider, mail_search::Provider::Gmail));
    let api = args(&format!("{base} gmail --client-keychain-service c")).unwrap();
    assert!(matches!(
        api.provider,
        mail_search::Provider::GmailApi { client_service } if client_service == "c"
    ));
    let id = "00000000-0000-0000-0000-000000000000";
    for other in [
        "icloud".to_string(),
        format!("outlook --client-id {id}"),
        "gmail --login b".to_string(),
    ] {
        let found = args(&format!("{base} {other} --client-keychain-service c"));
        assert_eq!(found.err(), Some("usage_invalid"), "{other}");
    }
}

fn saved_grant() -> keychain::Credential {
    keychain::Credential {
        account: ACCOUNT.to_string(),
        password: REFRESH.to_string(),
    }
}

#[tokio::test]
async fn renewal_fails_closed() {
    let cases = [
        (
            Google {
                token_error: Some("invalid_grant"),
                ..google()
            },
            "login_expired",
        ),
        (
            Google {
                scope: EMAIL.to_string(),
                ..google()
            },
            "scope_missing",
        ),
        (
            Google {
                scope: format!("{READ} https://www.googleapis.com/auth/gmail.send"),
                ..google()
            },
            "scope_excessive",
        ),
    ];
    for (answer, code) in cases {
        let (at, _) = start(answer).await;
        let http = outlook_login::http().unwrap();
        let renewed = gmail_login::renew(&http, &at, &client(), &saved_grant()).await;
        assert_eq!(renewed.err(), Some(code));
    }
}

async fn search(
    google: Google,
    text: Option<&str>,
    max: usize,
) -> (Result<(), &'static str>, Vec<Value>, Vec<String>) {
    let (at, seen) = start(google).await;
    let http = outlook_login::http().unwrap();
    let session = gmail_login::renew(&http, &at, &client(), &saved_grant())
        .await
        .unwrap();
    let options = mail_search::Options {
        provider: mail_search::Provider::GmailApi {
            client_service: "c".to_string(),
        },
        service: "s".to_string(),
        login: None,
        text: text.map(str::to_string),
        since: chrono::NaiveDate::from_ymd_opt(2026, 3, 1),
        max,
        timeout: Duration::from_secs(5),
    };
    let mut output = Vec::new();
    let result = mail_search::run_gmail_api(&session, &options, &mut output).await;
    let output = String::from_utf8(output).unwrap();
    assert!(!output.contains(ACCESS));
    let lines = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let paths = seen.lock().unwrap().iter().map(|r| r.1.clone()).collect();
    (result, lines, paths)
}

fn queries(paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .filter_map(|path| path.split_once("messages?q="))
        .map(|(_, rest)| {
            let query = rest.split('&').next().unwrap();
            urlencoding::decode(query).unwrap().into_owned()
        })
        .collect()
}

#[tokio::test]
async fn pages_the_matches_and_prints_them_like_imap() {
    let (result, lines, paths) = search(google(), Some("reunión from:x"), 10).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        queries(&paths),
        ["\"reunión\" \"from:x\" -in:drafts after:1772323200"; 2]
    );
    assert_eq!(
        lines[0],
        json!({
            "id": "m1@example.com",
            "date": "2026-03-04T04:53:20Z",
            "from": { "name": "María", "address": "maria@example.com" },
            "to": ["a@example.com", "b@example.com"],
            "subject": "Reunión",
            "snippet": "Tom & Ana's <note> & more",
        })
    );
    assert_eq!(lines[2]["id"], "m3@example.com");
    assert_eq!(
        lines[3],
        json!({ "messages_matched": 3, "returned": 3, "mailboxes_failed": 0, "complete": true })
    );

    let (_, lines, paths) = search(google(), None, 1).await;
    assert_eq!(queries(&paths)[0], "-in:drafts -in:sent after:1772323200");
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1]["messages_matched"], 3);
    let fetched = paths.iter().filter(|p| p.contains("format=")).count();
    assert_eq!(fetched, 1, "nothing past --max is read");
}

#[tokio::test]
async fn what_was_not_covered_is_said() {
    let broken = Google {
        broken: vec!["m2"],
        ..google()
    };
    let (result, lines, _) = search(broken, Some("x"), 10).await;
    assert_eq!(result, Ok(()));
    assert_eq!(
        lines[2],
        json!({ "messages_matched": 3, "returned": 2, "mailboxes_failed": 1, "complete": false })
    );

    let endless = Google {
        ids: vec!["m1"],
        page_size: 1,
        endless: true,
        ..google()
    };
    let (result, lines, paths) = search(endless, Some("x"), 10).await;
    assert_eq!(result, Ok(()));
    assert_eq!(queries(&paths).len(), 20);
    assert_eq!(lines[1]["complete"], false);
}
