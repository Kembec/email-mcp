use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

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

fn state() -> Arc<config::AppState> {
    let tmp: PathBuf = std::env::temp_dir().join(format!(
        "email-mcp-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    ));
    Arc::new(config::AppState::with_dir(tmp).unwrap())
}

fn is_error(v: &Value) -> bool {
    v["isError"].as_bool() == Some(true)
}

fn text(v: &Value) -> &str {
    v["content"][0]["text"].as_str().unwrap_or("")
}

#[tokio::test]
async fn test_list_accounts_empty() {
    let v = tools::call("list_accounts", json!({}), &state()).await;
    assert!(!is_error(&v));
    let parsed: Value = serde_json::from_str(text(&v)).unwrap();
    assert!(parsed["accounts"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_auth_start_rejects_unknown_provider() {
    let v = tools::call(
        "auth_start",
        json!({ "provider": "yahoo", "account_id": "x", "client_id": "id" }),
        &state(),
    )
    .await;
    assert!(is_error(&v));
    assert!(text(&v).contains("unknown provider"));
}

#[tokio::test]
async fn test_auth_start_requires_account_id() {
    let v = tools::call(
        "auth_start",
        json!({ "provider": "gmail", "client_id": "id" }),
        &state(),
    )
    .await;
    assert!(is_error(&v));
    assert!(text(&v).contains("account_id is required"));
}

#[tokio::test]
async fn test_auth_start_requires_client_id() {
    let v = tools::call(
        "auth_start",
        json!({ "provider": "gmail", "account_id": "work" }),
        &state(),
    )
    .await;
    assert!(is_error(&v));
    assert!(text(&v).contains("client_id is required"));
}

#[tokio::test]
async fn test_auth_add_icloud_requires_account_id() {
    let v = tools::call(
        "auth_add_icloud",
        json!({ "email": "a@icloud.com", "app_password": "xxxx-xxxx-xxxx-xxxx" }),
        &state(),
    )
    .await;
    assert!(is_error(&v));
    assert!(text(&v).contains("account_id is required"));
}

#[tokio::test]
async fn test_auth_add_icloud_requires_email() {
    let v = tools::call(
        "auth_add_icloud",
        json!({ "account_id": "personal", "app_password": "xxxx-xxxx-xxxx-xxxx" }),
        &state(),
    )
    .await;
    assert!(is_error(&v));
    assert!(text(&v).contains("email is required"));
}

#[tokio::test]
async fn test_auth_add_icloud_requires_app_password() {
    let v = tools::call(
        "auth_add_icloud",
        json!({ "account_id": "personal", "email": "a@icloud.com" }),
        &state(),
    )
    .await;
    assert!(is_error(&v));
    assert!(text(&v).contains("app_password is required"));
}

#[tokio::test]
async fn test_auth_add_icloud_and_list() {
    let s = state();
    let v = tools::call(
        "auth_add_icloud",
        json!({ "account_id": "personal", "email": "a@icloud.com", "app_password": "xxxx-xxxx-xxxx-xxxx" }),
        &s,
    )
    .await;
    assert!(!is_error(&v));

    let list = tools::call("list_accounts", json!({}), &s).await;
    let parsed: Value = serde_json::from_str(text(&list)).unwrap();
    let accounts = parsed["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0]["id"], "personal");
    assert_eq!(accounts[0]["provider"], "icloud");
    assert_eq!(accounts[0]["authenticated"], true);
}

#[tokio::test]
async fn test_auth_remove_unknown_account_is_not_error() {
    let v = tools::call("auth_remove", json!({ "account_id": "ghost" }), &state()).await;
    assert!(!is_error(&v));
    assert!(text(&v).contains("not found"));
}

#[tokio::test]
async fn test_auth_remove_existing_account() {
    let s = state();
    tools::call(
        "auth_add_icloud",
        json!({ "account_id": "tmp", "email": "t@icloud.com", "app_password": "aaaa-bbbb-cccc-dddd" }),
        &s,
    )
    .await;

    let v = tools::call("auth_remove", json!({ "account_id": "tmp" }), &s).await;
    assert!(!is_error(&v));
    assert!(text(&v).contains("removed"));

    let list = tools::call("list_accounts", json!({}), &s).await;
    let parsed: Value = serde_json::from_str(text(&list)).unwrap();
    assert!(parsed["accounts"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_list_messages_unknown_account() {
    let v = tools::call("list_messages", json!({ "account_id": "ghost" }), &state()).await;
    assert!(is_error(&v));
}

#[tokio::test]
async fn test_get_message_unknown_account() {
    let v = tools::call(
        "get_message",
        json!({ "account_id": "ghost", "message_id": "123" }),
        &state(),
    )
    .await;
    assert!(is_error(&v));
}

#[tokio::test]
async fn test_send_message_unknown_account() {
    let v = tools::call(
        "send_message",
        json!({ "account_id": "ghost", "to": "x@x.com", "subject": "hi", "body": "hello" }),
        &state(),
    )
    .await;
    assert!(is_error(&v));
}

#[tokio::test]
async fn test_search_messages_unknown_account() {
    let v = tools::call(
        "search_messages",
        json!({ "account_id": "ghost", "query": "hello" }),
        &state(),
    )
    .await;
    assert!(is_error(&v));
}

#[tokio::test]
async fn test_unknown_tool_returns_error() {
    let v = tools::call("not_a_tool", json!({}), &state()).await;
    assert!(is_error(&v));
}
