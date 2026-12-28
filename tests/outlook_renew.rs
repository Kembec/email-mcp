//! Saving the renewed Outlook grant while another renewal writes. All data is made up.
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[path = "../src/config.rs"]
mod config;
#[path = "../src/keychain.rs"]
mod keychain;
#[path = "../src/outlook_login.rs"]
mod outlook_login;
#[path = "../src/policy.rs"]
mod policy;

/// Renews against a stub whose save fails the first `failures` times.
async fn renew(failures: usize) -> (Result<(), &'static str>, usize) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut chunk = [0u8; 4096];
        let _ = stream.read(&mut chunk).await;
        let body = r#"{"access_token":"a","refresh_token":"next","scope":"Mail.Read User.Read"}"#;
        let answer = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(answer.as_bytes()).await;
    });
    let at = outlook_login::Endpoints {
        login: base.clone(),
        graph: base,
    };
    let credential = keychain::Credential {
        account: "someone@example.com".to_string(),
        password: "first".to_string(),
    };
    let saves = AtomicUsize::new(0);
    let save = |_: &str| {
        if saves.fetch_add(1, Ordering::SeqCst) < failures {
            return Err("keychain_write_failed");
        }
        Ok(())
    };
    let http = outlook_login::http().unwrap();
    let result = outlook_login::renew(&http, &at, "client", &credential, &save).await;
    (result.map(|_| ()), saves.load(Ordering::SeqCst))
}

#[tokio::test]
async fn a_refused_save_is_tried_once_more() {
    assert_eq!(renew(0).await, (Ok(()), 1));
    assert_eq!(renew(1).await, (Ok(()), 2));
    assert_eq!(renew(2).await, (Err("keychain_write_failed"), 2));
}
