//! Access modes and tenants, checked without any network traffic.
#![allow(dead_code)]

use serde_json::{json, Value};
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

use config::{Account, AppState, Provider};

const READ_ONLY_GMAIL: &str =
    "https://www.googleapis.com/auth/gmail.readonly https://www.googleapis.com/auth/userinfo.email";
const FULL_GMAIL: &str =
    "https://www.googleapis.com/auth/gmail.modify https://www.googleapis.com/auth/userinfo.email";
const READ_ONLY_OUTLOOK: &str =
    "https://graph.microsoft.com/Mail.Read https://graph.microsoft.com/User.Read offline_access";
const FULL_OUTLOOK: &str = "https://graph.microsoft.com/Mail.ReadWrite https://graph.microsoft.com/Mail.Send https://graph.microsoft.com/User.Read offline_access";

fn state(tag: &str) -> Arc<AppState> {
    let dir = std::env::temp_dir().join(format!("email-mcp-ro-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Arc::new(AppState::with_dir(dir).unwrap())
}

fn sending_state(tag: &str) -> Arc<AppState> {
    let mut state = Arc::into_inner(state(tag)).unwrap();
    state.sending_allowed = true;
    Arc::new(state)
}

fn text(v: &Value) -> &str {
    v["content"][0]["text"].as_str().unwrap_or("")
}

fn account(provider: Provider, read_only: bool, tenant: Option<&str>) -> Account {
    Account {
        id: "a".into(),
        provider,
        email: None,
        client_id: "cid".into(),
        client_secret: None,
        access_token: None,
        refresh_token: Some("rt".into()),
        expires_at: Some(0),
        icloud_password: None,
        read_only,
        tenant: tenant.map(str::to_string),
    }
}

fn field<'a>(form: &'a policy::Form, key: &str) -> Option<&'a str> {
    form.iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.as_str())
}

#[test]
fn scopes_are_exact_per_mode() {
    assert_eq!(policy::scope(&Provider::Gmail, false), FULL_GMAIL);
    assert_eq!(policy::scope(&Provider::Gmail, true), READ_ONLY_GMAIL);
    assert_eq!(policy::scope(&Provider::Outlook, false), FULL_OUTLOOK);
    assert_eq!(policy::scope(&Provider::Outlook, true), READ_ONLY_OUTLOOK);
}

#[tokio::test]
async fn gmail_auth_url_carries_the_chosen_scope() {
    for (args, sending, expected) in [
        (json!({}), false, READ_ONLY_GMAIL),
        (json!({}), true, READ_ONLY_GMAIL),
        (json!({ "read_only": true }), true, READ_ONLY_GMAIL),
        (json!({ "read_only": false }), true, FULL_GMAIL),
    ] {
        let mut args = args;
        let s = if sending {
            sending_state("url")
        } else {
            state("url")
        };
        args["provider"] = json!("gmail");
        args["account_id"] = json!("g");
        args["client_id"] = json!("cid");
        let result = tools::call("auth_start", args, &s).await;
        let wanted = format!("&scope={}&", urlencoding::encode(expected));
        assert!(text(&result).contains(&wanted), "{}", text(&result));
    }
}

#[test]
fn device_code_uses_tenant_and_scope() {
    let (url, form) = policy::device_code_request(None, "cid", false);
    assert_eq!(
        url,
        "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode"
    );
    assert_eq!(field(&form, "scope"), Some(FULL_OUTLOOK));

    let (url, form) = policy::device_code_request(Some("contoso.com"), "cid", true);
    assert_eq!(
        url,
        "https://login.microsoftonline.com/contoso.com/oauth2/v2.0/devicecode"
    );
    assert_eq!(field(&form, "scope"), Some(READ_ONLY_OUTLOOK));
}

#[test]
fn refresh_uses_the_same_tenant_and_scope() {
    let (url, form) =
        policy::refresh_request(&account(Provider::Outlook, true, Some("organizations"))).unwrap();
    assert_eq!(
        url,
        "https://login.microsoftonline.com/organizations/oauth2/v2.0/token"
    );
    assert_eq!(field(&form, "scope"), Some(READ_ONLY_OUTLOOK));

    let (url, form) = policy::refresh_request(&account(Provider::Gmail, true, None)).unwrap();
    assert_eq!(url, "https://oauth2.googleapis.com/token");
    assert_eq!(field(&form, "scope"), Some(READ_ONLY_GMAIL));

    let (url, form) = policy::refresh_request(&account(Provider::Outlook, false, None)).unwrap();
    assert_eq!(
        url,
        "https://login.microsoftonline.com/consumers/oauth2/v2.0/token"
    );
    assert_eq!(field(&form, "scope"), None);
}

#[test]
fn tenant_shapes() {
    for good in [
        "consumers",
        "organizations",
        "common",
        "72f988bf-86f1-41af-91ab-2d7cd011db47",
        "contoso.onmicrosoft.com",
    ] {
        assert!(policy::validate_tenant(good).is_ok(), "{good}");
    }
    for bad in [
        "",
        "contoso",
        "../common",
        "common/oauth2",
        "contoso.com?x=1",
        "a@b.com",
        "-a.com",
        "a..com",
        "10.0.0.1",
    ] {
        assert!(policy::validate_tenant(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn auth_start_rejects_bad_options() {
    for (provider, extra, message) in [
        (
            "outlook",
            json!({ "tenant": "evil.com/x" }),
            "invalid tenant",
        ),
        ("outlook", json!({ "tenant": 7 }), "tenant must be a string"),
        (
            "gmail",
            json!({ "tenant": "common" }),
            "only applies to outlook",
        ),
        ("gmail", json!({ "read_only": "true" }), "must be a boolean"),
    ] {
        let mut args = extra;
        args["provider"] = json!(provider);
        args["account_id"] = json!("x");
        args["client_id"] = json!("cid");
        let s = state("bad");
        let result = tools::call("auth_start", args, &s).await;
        assert!(text(&result).contains(message), "{}", text(&result));
        assert!(s.pending_auths.lock().await.is_empty());
    }
}

#[tokio::test]
async fn send_is_refused_on_read_only_before_the_network() {
    for (provider, tag) in [(Provider::Gmail, "sg"), (Provider::Outlook, "so")] {
        // The token is expired: reaching the client would attempt a refresh
        // and fail with a different message.
        let s = sending_state(tag);
        s.upsert_account(account(provider, true, None))
            .await
            .unwrap();
        let result = tools::call(
            "send_message",
            json!({ "account_id": "a", "to": "x@x.com", "subject": "s", "body": "b" }),
            &s,
        )
        .await;
        assert_eq!(result["isError"], true);
        assert_eq!(
            text(&result),
            "Error: account 'a' is read-only; sending is not allowed"
        );
    }
}

#[tokio::test]
async fn while_sending_is_off_nothing_can_send_nor_ask_for_it() {
    let names = |sending| -> Vec<String> {
        let tools = tool_schemas::list(sending);
        let tools = tools.as_array().unwrap().iter();
        tools
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .collect()
    };
    let mut with_sending = names(true);
    assert!(with_sending.contains(&"send_message".to_string()));
    with_sending.retain(|name| name != "send_message");
    assert_eq!(names(false), with_sending);

    // An account saved with full access, whose token is still valid, does not send either.
    let s = state("off");
    let mut full = account(Provider::Gmail, false, None);
    full.access_token = Some("at".into());
    full.expires_at = Some(i64::MAX);
    s.upsert_account(full).await.unwrap();
    let send = json!({ "account_id": "a", "to": "x@x.com", "subject": "s", "body": "b" });
    let refused = tools::call("send_message", send, &s).await;
    assert_eq!(refused["isError"], true);
    assert!(text(&refused).contains("sending is turned off"));

    for (tool, args) in [
        (
            "auth_start",
            json!({ "provider": "gmail", "account_id": "g", "client_id": "c", "read_only": false }),
        ),
        (
            "auth_start",
            json!({ "provider": "outlook", "account_id": "o", "client_id": "c", "read_only": false }),
        ),
        (
            "auth_add_icloud",
            json!({ "account_id": "i", "email": "a@icloud.com", "app_password": "p", "read_only": false }),
        ),
    ] {
        let refused = tools::call(tool, args, &s).await;
        assert!(text(&refused).contains("full access is turned off"));
    }
    assert!(s.pending_auths.lock().await.is_empty());
    assert_eq!(s.load_accounts().await.unwrap().len(), 1);
}

#[tokio::test]
async fn previous_account_format_still_loads() {
    let dir = state("old").config_dir.clone();
    let old = r#"{"accounts":[{"id":"old","provider":"outlook","email":"a@b.com","client_id":"c",
        "client_secret":null,"access_token":"at","refresh_token":"rt","expires_at":1,"icloud_password":null}]}"#;
    std::fs::write(dir.join("accounts.json"), old).unwrap();

    let s = AppState::with_dir(dir.clone()).unwrap();
    let loaded = s.get_account("old").await.unwrap().unwrap();
    assert!(!loaded.read_only);
    assert_eq!(loaded.tenant, None);

    // Saving it again does not add the new fields.
    s.upsert_account(loaded).await.unwrap();
    let saved = std::fs::read_to_string(dir.join("accounts.json")).unwrap();
    assert!(!saved.contains("read_only") && !saved.contains("tenant"));
}

#[tokio::test]
async fn mode_and_tenant_survive_a_restart() {
    let s = state("persist");
    s.upsert_account(account(Provider::Outlook, true, Some("common")))
        .await
        .unwrap();
    let reloaded = AppState::with_dir(s.config_dir.clone()).unwrap();
    let loaded = reloaded.get_account("a").await.unwrap().unwrap();
    assert!(loaded.read_only);
    assert_eq!(loaded.tenant.as_deref(), Some("common"));
}

#[tokio::test]
async fn a_stale_process_cannot_restore_full_access() {
    let first = state("stale");
    first
        .upsert_account(account(Provider::Gmail, false, None))
        .await
        .unwrap();
    let mut stale = first.get_account("a").await.unwrap().unwrap();

    let second = AppState::with_dir(first.config_dir.clone()).unwrap();
    let mut narrowed = account(Provider::Gmail, true, None);
    narrowed.refresh_token = Some("read-only-grant".into());
    second.upsert_account(narrowed).await.unwrap();

    stale.access_token = Some("full-access".into());
    assert!(first.save_refreshed(Some("rt"), &stale).await.is_err());
    let kept = first.get_account("a").await.unwrap().unwrap();
    assert!(kept.read_only);
    assert_eq!(kept.access_token, None);

    // The ordinary refresh still stores its tokens.
    let mut fresh = kept;
    fresh.access_token = Some("renewed".into());
    first
        .save_refreshed(Some("read-only-grant"), &fresh)
        .await
        .unwrap();
    let stored = second.get_account("a").await.unwrap().unwrap();
    assert_eq!(stored.access_token.as_deref(), Some("renewed"));

    // A parallel refresh of the same access that arrives second neither fails nor overwrites.
    let mut winner = stored.clone();
    winner.refresh_token = Some("rotated".into());
    second.upsert_account(winner).await.unwrap();
    let mut late = stored;
    late.access_token = Some("late".into());
    first
        .save_refreshed(Some("read-only-grant"), &late)
        .await
        .unwrap();
    let kept = second.get_account("a").await.unwrap().unwrap();
    assert_eq!(kept.refresh_token.as_deref(), Some("rotated"));
    assert_eq!(kept.access_token.as_deref(), Some("renewed"));
}

#[tokio::test]
async fn mistyped_limits_and_icloud_mode_are_not_ignored() {
    let s = sending_state("strict");
    let icloud = |read_only: Value| json!({ "account_id": "i", "email": "a@icloud.com", "app_password": "p", "read_only": read_only });
    let refused = tools::call("auth_add_icloud", icloud(json!("true")), &s).await;
    assert!(text(&refused).contains("read_only must be a boolean"));
    tools::call("auth_add_icloud", icloud(Value::Null), &s).await;
    let send = json!({ "account_id": "i", "to": "x@y.z", "subject": "s", "body": "b" });
    assert!(text(&tools::call("send_message", send, &s).await).contains("read-only"));

    let args = json!({ "account_id": "i", "message_id": "m", "attachment_id": "1",
        "directory": "/", "max_bytes": "1000" });
    let limited = tools::call("download_attachment", args, &s).await;
    assert!(text(&limited).contains("max_bytes must be"));
}
