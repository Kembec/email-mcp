//! `gmail-login` against a local stub of Google.
#![allow(dead_code)]

use base64::Engine;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::mpsc;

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

use google_stub::person::*;
use google_stub::*;

struct Login {
    result: Result<(), &'static str>,
    saved: Vec<String>,
    url: String,
    printed: String,
    seen: Vec<(String, String, String)>,
}

/// The person returns with `answer` after a probe and requests with another `state`.
async fn login(google: Google, answer: &str) -> Login {
    let (at, seen) = start(google).await;
    let saved = Mutex::new(Vec::new());
    let save = |token: &str| {
        saved.lock().unwrap().push(token.to_string());
        Ok(())
    };
    let (sender, mut printed) = mpsc::unbounded_channel();
    let mut output = Printed(sender);
    let (http, client) = (outlook_login::http().unwrap(), client());
    let person = async {
        let mut all = String::new();
        while !all.ends_with('\n') {
            all.push_str(&printed.recv().await.unwrap());
        }
        let line: Value = serde_json::from_str(&all).unwrap();
        assert_eq!(line["status"], "waiting");
        assert_eq!(line["expires_in"], 900);
        let url = line["url"].as_str().unwrap().to_string();
        let redirect = value_of(&url, "redirect_uri");
        let address = redirect.strip_prefix("http://").unwrap();
        assert!(address.starts_with("127.0.0.1:"));
        let state = value_of(&url, "state");
        for stray in ["/favicon.ico", "/?code=forged&state=other", "/?code=forged"] {
            let answered = visit(address, stray).await;
            assert!(answered.starts_with("HTTP/1.1 400"), "{stray}");
        }
        visit(address, &format!("/?state={state}&{answer}")).await;
        (url, all)
    };
    let connect = gmail_login::connect(
        &http,
        &at,
        &client,
        ACCOUNT,
        &save,
        Duration::from_secs(900),
        &mut output,
    );
    let (result, (url, mut all)) = tokio::join!(connect, person);
    while let Ok(more) = printed.try_recv() {
        all.push_str(&more);
    }
    let seen = seen.lock().unwrap().clone();
    let saved = saved.lock().unwrap().clone();
    Login {
        result,
        saved,
        url,
        printed: all,
        seen,
    }
}

#[tokio::test]
async fn signs_in_with_pkce_and_ignores_requests_without_the_state() {
    let done = login(google(), "code=good").await;
    assert_eq!(done.result, Ok(()));
    assert_eq!(done.saved, [REFRESH]);
    assert!(done.printed.ends_with("{\"status\":\"connected\"}\n"));
    for secret in [ACCESS, REFRESH, SECRET] {
        assert!(!done.printed.contains(secret));
    }
    let url = &done.url;
    assert_eq!(value_of(url, "scope"), format!("{READ} {EMAIL}"));
    assert_eq!(value_of(url, "access_type"), "offline");
    assert_eq!(value_of(url, "prompt"), "consent");
    assert_eq!(value_of(url, "login_hint"), ACCOUNT);
    assert_eq!(value_of(url, "code_challenge_method"), "S256");
    let exchanges: Vec<_> = done.seen.iter().filter(|r| r.1 == "/token").collect();
    assert_eq!(exchanges.len(), 1, "only the accepted code is exchanged");
    let form = format!("x?{}", exchanges[0].2);
    assert_eq!(value_of(&form, "code"), "good");
    let verifier = value_of(&form, "code_verifier");
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    assert_eq!(value_of(url, "code_challenge"), challenge);
}

#[tokio::test]
async fn refuses_a_grant_that_is_not_exactly_reading_of_that_account() {
    let cases = [
        (EMAIL.to_string(), ACCOUNT, "scope_missing"),
        (
            format!("{READ} https://mail.google.com/"),
            ACCOUNT,
            "scope_excessive",
        ),
        (READ.to_string(), "other@example.com", "account_mismatch"),
    ];
    for (scope, owner, code) in cases {
        let answer = Google {
            scope,
            owner,
            ..google()
        };
        let done = login(answer, "code=good").await;
        assert_eq!(done.result, Err(code));
        assert!(done.saved.is_empty(), "{code}");
        assert!(!done.printed.contains("connected"));
    }
}

#[tokio::test]
async fn a_refusal_in_the_browser_is_a_code() {
    for (error, code) in [
        ("access_denied", "login_declined"),
        ("admin_policy_enforced", "login_blocked"),
        ("org_internal", "login_blocked"),
    ] {
        let done = login(google(), &format!("error={error}")).await;
        assert_eq!(done.result, Err(code));
        assert!(done.saved.is_empty() && done.seen.is_empty());
    }
}

#[test]
fn the_client_is_the_desktop_json() {
    for bad in [
        "",
        "app-password",
        "{\"web\":{\"client_id\":\"a\",\"client_secret\":\"b\"}}",
        "{\"installed\":{\"client_id\":\"a\"}}",
    ] {
        let loaded = gmail_login::load_client("svc", &Entry(bad.to_string()));
        assert_eq!(loaded.err(), Some("client_invalid"), "{bad:?}");
    }
}
