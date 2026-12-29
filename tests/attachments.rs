//! Attachment naming, writing and the download paths against a local server.
#![allow(dead_code)]

use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "../src/attachments.rs"]
mod attachments;
#[path = "../src/config.rs"]
mod config;
#[path = "../src/gmail.rs"]
mod gmail;
#[path = "../src/gmail_attachments.rs"]
mod gmail_attachments;
#[path = "../src/icloud.rs"]
mod icloud;
#[path = "../src/oauth.rs"]
mod oauth;
#[path = "../src/outlook.rs"]
mod outlook;
#[path = "../src/outlook_attachments.rs"]
mod outlook_attachments;
#[path = "../src/policy.rs"]
mod policy;
#[path = "../src/tool_schemas.rs"]
mod tool_schemas;
#[path = "../src/tools.rs"]
mod tools;

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("email-mcp-att-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Answers each request with the first route whose fragment is in the path.
async fn serve(routes: Vec<(&'static str, String)>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = request.split_whitespace().nth(1).unwrap_or("");
            let (status, body) = match routes.iter().find(|(f, _)| path.contains(f)) {
                Some((_, body)) => ("200 OK", body.clone()),
                None => ("404 Not Found", "{}".to_string()),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });
    base
}

fn gmail_client(api_base: String) -> gmail::GmailClient {
    gmail::GmailClient {
        access_token: "t".into(),
        http: reqwest::Client::new(),
        api_base,
    }
}

fn outlook_client(api_base: String) -> outlook::OutlookClient {
    outlook::OutlookClient {
        access_token: "t".into(),
        http: reqwest::Client::new(),
        api_base,
    }
}

#[test]
fn names_cannot_escape_or_hide() {
    for (raw, expected) in [
        ("statement.pdf", "statement.pdf"),
        ("../../etc/passwd", "____etc_passwd"),
        ("..\\..\\boot.ini", "____boot.ini"),
        ("/abs/path.pdf", "_abs_path.pdf"),
        (".bashrc", "bashrc"),
        ("..", "_"),
        ("", "attachment"),
        (" . ", "attachment"),
        ("a\nb\0.pdf", "a_b_.pdf"),
        ("con.txt", "_con.txt"),
        (
            "Estado de cuenta – julio.pdf",
            "Estado de cuenta – julio.pdf",
        ),
    ] {
        let name = attachments::sanitize_file_name(raw);
        // The security property, independent of the exact replacement.
        assert!(!name.contains(['/', '\\', '\0']), "{raw:?}");
        assert!(!name.contains("..") && !name.starts_with('.'), "{raw:?}");
        assert_eq!(name, expected, "{raw:?}");
    }
    let long = attachments::sanitize_file_name(&format!("{}.pdf", "ñ".repeat(300)));
    assert!(long.len() <= 200 && long.ends_with(".pdf"));
}

#[test]
fn save_is_private_and_never_overwrites() {
    let dir = temp("save");
    let saved = attachments::save(&dir, "a.pdf", b"abc", 10).unwrap();
    assert_eq!(saved.path, dir.join("a.pdf"));
    assert_eq!(saved.bytes, 3);
    assert_eq!(
        saved.sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&saved.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    assert!(attachments::save(&dir, "a.pdf", b"other", 10).is_err());
    assert_eq!(std::fs::read(&saved.path).unwrap(), b"abc");
}

#[cfg(unix)]
#[test]
fn save_does_not_follow_a_symlink() {
    let dir = temp("link");
    let target = dir.join("target");
    std::os::unix::fs::symlink(&target, dir.join("a.pdf")).unwrap();
    assert!(attachments::save(&dir, "a.pdf", b"abc", 10).is_err());
    assert!(!target.exists());
}

/// Raw, any of these would add to the address and turn a read into another request.
#[tokio::test]
async fn an_id_or_folder_stays_one_piece_of_the_address() {
    const ID: &str = "send?$httpMethod=POST&x=/../y";
    const ENCODED: &str = "send%3F%24httpMethod%3DPOST%26x%3D%2F..%2Fy";
    let found = || json!({ "id": "found" }).to_string();

    let base = serve(vec![(ENCODED, found())]).await;
    let message = gmail_client(base.clone()).get_message(ID).await.unwrap();
    assert_eq!(message["id"], "found");
    let message = outlook_client(base).get_message(ID).await.unwrap();
    assert_eq!(message["id"], "found");

    let listed = json!({ "resultSizeEstimate": 7 }).to_string();
    let base = serve(vec![(ENCODED, listed)]).await;
    let list = gmail_client(base).list_messages(ID, 1).await.unwrap();
    assert_eq!(list["total_estimate"], 7);
}

#[test]
fn limits_and_directory() {
    let dir = temp("limit");
    assert!(attachments::save(&dir, "big", b"abcd", 3).is_err());
    assert!(!dir.join("big").exists());
    assert!(attachments::save(&dir.join("missing"), "a", b"a", 3).is_err());
    assert!(attachments::check_directory(std::path::Path::new("relative")).is_err());
    let max = attachments::MAX_ATTACHMENT_BYTES;
    assert_eq!(attachments::size_limit(None), max);
    assert_eq!(attachments::size_limit(Some(u64::MAX)), max);
    assert_eq!(attachments::size_limit(Some(5)), 5);
}

fn gmail_message() -> String {
    json!({ "payload": { "partId": "", "filename": "", "parts": [
        { "partId": "0", "filename": "", "mimeType": "text/plain", "body": { "size": 2 } },
        { "partId": "1", "filename": "../st.pdf", "mimeType": "application/pdf",
          "body": { "size": 5, "attachmentId": "volatile" } },
    ]}})
    .to_string()
}

#[tokio::test]
async fn gmail_lists_and_downloads() {
    let base = serve(vec![
        (
            "/attachments/volatile",
            json!({ "data": "aGVsbG8=" }).to_string(),
        ),
        ("/messages/m1?format=full", gmail_message()),
    ])
    .await;
    let client = gmail_client(base);

    let listed = client.list_attachments("m1").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (
            listed[0].id.as_str(),
            listed[0].name.as_str(),
            listed[0].size
        ),
        ("1", "../st.pdf", 5)
    );

    let dir = temp("gmail");
    assert!(client
        .download_attachment("m1", "1", &dir, 4)
        .await
        .is_err());
    let saved = client
        .download_attachment("m1", "1", &dir, 100)
        .await
        .unwrap();
    assert_eq!(saved.path, dir.join("__st.pdf"));
    assert_eq!(std::fs::read(saved.path).unwrap(), b"hello");

    assert!(client.list_attachments("missing").await.is_err());
}

#[tokio::test]
async fn gmail_message_that_is_only_the_file() {
    let message = json!({ "payload": { "partId": "", "filename": "st.pdf",
        "mimeType": "application/pdf", "body": { "size": 5, "attachmentId": "volatile" } } });
    let base = serve(vec![
        (
            "/attachments/volatile",
            json!({ "data": "aGVsbG8=" }).to_string(),
        ),
        ("/messages/m1?format=full", message.to_string()),
    ])
    .await;
    let client = gmail_client(base);
    let listed = client.list_attachments("m1").await.unwrap();
    assert_eq!(listed[0].id, "root");
    let saved = client
        .download_attachment("m1", &listed[0].id, &temp("gmail-root"), 100)
        .await
        .unwrap();
    assert_eq!(std::fs::read(saved.path).unwrap(), b"hello");
}

#[tokio::test]
async fn outlook_lists_and_downloads() {
    let file = json!({ "@odata.type": "#microsoft.graph.fileAttachment", "id": "f1",
        "name": "st.pdf", "contentType": "application/pdf", "size": 5 });
    let item = json!({ "@odata.type": "#microsoft.graph.itemAttachment", "id": "i1",
        "name": "fwd", "size": 5 });
    let base = serve(vec![
        ("/attachments/f1/$value", "hello".to_string()),
        ("/attachments/f1?", file.to_string()),
        ("/attachments/i1?", item.to_string()),
        (
            "/attachments?",
            json!({ "value": [file, item] }).to_string(),
        ),
    ])
    .await;
    let client = outlook_client(base);

    let listed = client.list_attachments("m1").await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].content_type, "application/pdf");

    let dir = temp("outlook");
    assert!(client
        .download_attachment("m1", "i1", &dir, 100)
        .await
        .is_err());
    let saved = client
        .download_attachment("m1", "f1", &dir, 100)
        .await
        .unwrap();
    assert_eq!(std::fs::read(saved.path).unwrap(), b"hello");
}

#[tokio::test]
async fn body_over_the_limit_is_not_buffered() {
    let base = serve(vec![("/x", "0123456789".to_string())]).await;
    let response = reqwest::get(format!("{base}/x")).await.unwrap();
    assert!(attachments::read_body(response, 9).await.is_err());
}

#[tokio::test]
async fn icloud_attachments_are_reported_as_unsupported() {
    let state = Arc::new(config::AppState::with_dir(temp("icloud")).unwrap());
    tools::call(
        "auth_add_icloud",
        json!({ "account_id": "i", "email": "a@icloud.com", "app_password": "p" }),
        &state,
    )
    .await;
    let result: Value = tools::call(
        "list_attachments",
        json!({ "account_id": "i", "message_id": "1" }),
        &state,
    )
    .await;
    assert_eq!(result["isError"], true);
    assert!(result["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("not supported for iCloud"));
}
