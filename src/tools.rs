use crate::config::{Account, AppState, Provider, ALLOW_SEND_VAR};
use crate::{attachments, gmail, icloud, oauth, outlook, policy};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

#[allow(unused_imports)] // the tests include this file without using it
pub use crate::tool_schemas::list;

pub async fn call(name: &str, args: Value, state: &Arc<AppState>) -> Value {
    match do_call(name, args, state).await {
        Ok(v) => v,
        Err(e) => json!({
            "isError": true,
            "content": [{ "type": "text", "text": format!("Error: {e}") }]
        }),
    }
}

async fn do_call(name: &str, args: Value, state: &Arc<AppState>) -> anyhow::Result<Value> {
    match name {
        "list_accounts" => {
            let accounts = state.load_accounts().await?;
            let list: Vec<Value> = accounts
                .iter()
                .map(|a| {
                    let mut entry = json!({
                        "id": a.id,
                        "provider": a.provider.to_string(),
                        "email": a.email,
                        "authenticated": a.access_token.is_some() || a.icloud_password.is_some(),
                    });
                    if a.read_only {
                        entry["read_only"] = json!(true);
                    }
                    if let Some(tenant) = &a.tenant {
                        entry["tenant"] = json!(tenant);
                    }
                    entry
                })
                .collect();

            let pending: Vec<String> = state.pending_auths.lock().await.keys().cloned().collect();

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&json!({
                        "accounts": list,
                        "pending_auth": pending,
                    }))?
                }]
            }))
        }

        "auth_start" => {
            let provider = match args["provider"].as_str().unwrap_or("") {
                "gmail" => Provider::Gmail,
                "outlook" => Provider::Outlook,
                p => anyhow::bail!("unknown provider '{}'; use 'gmail' or 'outlook'", p),
            };
            let account_id = args["account_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("account_id is required"))?
                .to_string();
            let client_id = args["client_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("client_id is required"))?
                .to_string();
            let client_secret = args["client_secret"].as_str().map(|s| s.to_string());
            let access = access_options(&args, &provider, state.sending_allowed)?;

            let result = oauth::start_oauth(
                state.clone(),
                provider,
                account_id,
                client_id,
                client_secret,
                access,
            )
            .await?;

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": result.message
                }]
            }))
        }

        "auth_add_icloud" => {
            let account_id = args["account_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("account_id is required"))?
                .to_string();
            let email = args["email"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("email is required"))?
                .to_string();
            let app_password = args["app_password"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("app_password is required"))?
                .to_string();

            let account = Account {
                id: account_id.clone(),
                provider: Provider::ICloud,
                email: Some(email),
                client_id: String::new(),
                client_secret: None,
                access_token: None,
                refresh_token: None,
                expires_at: None,
                icloud_password: Some(app_password),
                read_only: read_only_option(&args, state.sending_allowed)?,
                tenant: None,
            };

            state.upsert_account(account).await?;
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("iCloud account '{}' added successfully.", account_id)
                }]
            }))
        }

        "auth_remove" => {
            let account_id = args["account_id"].as_str().unwrap_or("");
            let removed = state.remove_account(account_id).await?;
            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": if removed {
                        format!("Account '{}' removed.", account_id)
                    } else {
                        format!("Account '{}' not found.", account_id)
                    }
                }]
            }))
        }

        "list_messages" => {
            let account_id = args["account_id"].as_str().unwrap_or("");
            let folder = args["folder"].as_str().unwrap_or("inbox");
            let max = args["max_results"].as_u64().unwrap_or(20).min(50) as usize;

            let account = state
                .get_account(account_id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("account '{}' not found", account_id))?;

            let result = match account.provider {
                Provider::Gmail => {
                    gmail::GmailClient::new(state, account_id)
                        .await?
                        .list_messages(folder, max)
                        .await?
                }
                Provider::Outlook => {
                    outlook::OutlookClient::new(state, account_id)
                        .await?
                        .list_messages(folder, max)
                        .await?
                }
                Provider::ICloud => {
                    let email = account
                        .email
                        .ok_or_else(|| anyhow::anyhow!("iCloud account has no email"))?;
                    let password = account
                        .icloud_password
                        .ok_or_else(|| anyhow::anyhow!("iCloud account has no app password"))?;
                    icloud::ICloudClient::new(&email, &password)
                        .list_messages(folder, max)
                        .await?
                }
            };

            Ok(json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&result)? }]
            }))
        }

        "get_message" => {
            let account_id = args["account_id"].as_str().unwrap_or("");
            let message_id = args["message_id"].as_str().unwrap_or("");

            let account = state
                .get_account(account_id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("account '{}' not found", account_id))?;

            let result = match account.provider {
                Provider::Gmail => {
                    gmail::GmailClient::new(state, account_id)
                        .await?
                        .get_message(message_id)
                        .await?
                }
                Provider::Outlook => {
                    outlook::OutlookClient::new(state, account_id)
                        .await?
                        .get_message(message_id)
                        .await?
                }
                Provider::ICloud => {
                    let email = account
                        .email
                        .ok_or_else(|| anyhow::anyhow!("iCloud account has no email"))?;
                    let password = account
                        .icloud_password
                        .ok_or_else(|| anyhow::anyhow!("iCloud account has no app password"))?;
                    let uid: u32 = message_id
                        .parse()
                        .map_err(|_| anyhow::anyhow!("iCloud message_id must be a numeric UID"))?;
                    icloud::ICloudClient::new(&email, &password)
                        .get_message(uid)
                        .await?
                }
            };

            Ok(json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&result)? }]
            }))
        }

        "list_attachments" => list_attachments(&args, state).await,

        "download_attachment" => download_attachment(&args, state).await,

        "send_message" => {
            if !state.sending_allowed {
                anyhow::bail!("sending is turned off; it needs {ALLOW_SEND_VAR}=1 in the server's environment");
            }
            let account_id = args["account_id"].as_str().unwrap_or("");
            let to = args["to"].as_str().unwrap_or("");
            let subject = args["subject"].as_str().unwrap_or("");
            let body = args["body"].as_str().unwrap_or("");
            let cc = args["cc"].as_str();

            let account = state
                .get_account(account_id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("account '{}' not found", account_id))?;
            if account.read_only {
                anyhow::bail!(
                    "account '{}' is read-only; sending is not allowed",
                    account_id
                );
            }

            let msg_id = match account.provider {
                Provider::Gmail => {
                    gmail::GmailClient::new(state, account_id)
                        .await?
                        .send_message(to, subject, body, cc)
                        .await?
                }
                Provider::Outlook => {
                    outlook::OutlookClient::new(state, account_id)
                        .await?
                        .send_message(to, subject, body, cc)
                        .await?
                }
                Provider::ICloud => {
                    let email = account
                        .email
                        .ok_or_else(|| anyhow::anyhow!("iCloud account has no email"))?;
                    let password = account
                        .icloud_password
                        .ok_or_else(|| anyhow::anyhow!("iCloud account has no app password"))?;
                    icloud::ICloudClient::new(&email, &password)
                        .send_message(to, subject, body, cc)
                        .await?;
                    "sent".to_string()
                }
            };

            Ok(json!({
                "content": [{
                    "type": "text",
                    "text": format!("Message sent successfully. ID: {}", msg_id)
                }]
            }))
        }

        "search_messages" => {
            let account_id = args["account_id"].as_str().unwrap_or("");
            let query = args["query"].as_str().unwrap_or("");
            let max = args["max_results"].as_u64().unwrap_or(20).min(50) as usize;

            let account = state
                .get_account(account_id)
                .await?
                .ok_or_else(|| anyhow::anyhow!("account '{}' not found", account_id))?;

            let result = match account.provider {
                Provider::Gmail => {
                    gmail::GmailClient::new(state, account_id)
                        .await?
                        .search(query, max)
                        .await?
                }
                Provider::Outlook => {
                    outlook::OutlookClient::new(state, account_id)
                        .await?
                        .search(query, max)
                        .await?
                }
                Provider::ICloud => {
                    let email = account
                        .email
                        .ok_or_else(|| anyhow::anyhow!("iCloud account has no email"))?;
                    let password = account
                        .icloud_password
                        .ok_or_else(|| anyhow::anyhow!("iCloud account has no app password"))?;
                    icloud::ICloudClient::new(&email, &password)
                        .search(query, max)
                        .await?
                }
            };

            Ok(json!({
                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&result)? }]
            }))
        }

        _ => anyhow::bail!("unknown tool: {name}"),
    }
}

/// An account only reads unless asked otherwise, and that is refused while sending is off.
/// A mistyped option must fail instead of silently granting write access.
fn read_only_option(args: &Value, sending_allowed: bool) -> anyhow::Result<bool> {
    match &args["read_only"] {
        Value::Null | Value::Bool(true) => Ok(true),
        Value::Bool(false) if sending_allowed => Ok(false),
        Value::Bool(false) => anyhow::bail!(
            "full access is turned off; it needs {ALLOW_SEND_VAR}=1 in the server's environment"
        ),
        _ => anyhow::bail!("read_only must be a boolean"),
    }
}

fn access_options(
    args: &Value,
    provider: &Provider,
    sending_allowed: bool,
) -> anyhow::Result<oauth::AccessOptions> {
    let read_only = read_only_option(args, sending_allowed)?;
    let tenant = match &args["tenant"] {
        Value::Null => None,
        Value::String(value) => Some(value.clone()),
        _ => anyhow::bail!("tenant must be a string"),
    };
    if let Some(tenant) = &tenant {
        if *provider != Provider::Outlook {
            anyhow::bail!("tenant only applies to outlook");
        }
        policy::validate_tenant(tenant)?;
    }
    Ok(oauth::AccessOptions { read_only, tenant })
}

fn required<'a>(args: &'a Value, key: &str) -> anyhow::Result<&'a str> {
    args[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("{key} is required"))
}

async fn attachment_account(account_id: &str, state: &Arc<AppState>) -> anyhow::Result<Account> {
    let account = state
        .get_account(account_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("account '{}' not found", account_id))?;
    if account.provider == Provider::ICloud {
        anyhow::bail!("attachments are not supported for iCloud accounts");
    }
    Ok(account)
}

async fn list_attachments(args: &Value, state: &Arc<AppState>) -> anyhow::Result<Value> {
    let account_id = required(args, "account_id")?;
    let message_id = required(args, "message_id")?;

    let found = match attachment_account(account_id, state).await?.provider {
        Provider::Gmail => {
            gmail::GmailClient::new(state, account_id)
                .await?
                .list_attachments(message_id)
                .await?
        }
        Provider::Outlook => {
            outlook::OutlookClient::new(state, account_id)
                .await?
                .list_attachments(message_id)
                .await?
        }
        Provider::ICloud => unreachable!("rejected by attachment_account"),
    };

    text_result(&json!({ "attachments": found }))
}

async fn download_attachment(args: &Value, state: &Arc<AppState>) -> anyhow::Result<Value> {
    let account_id = required(args, "account_id")?;
    let message_id = required(args, "message_id")?;
    let attachment_id = required(args, "attachment_id")?;
    let directory = Path::new(required(args, "directory")?);
    let requested = match &args["max_bytes"] {
        Value::Null => None,
        value => Some(
            value
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("max_bytes must be a non-negative integer"))?,
        ),
    };
    let limit = attachments::size_limit(requested);
    let provider = attachment_account(account_id, state).await?.provider;
    attachments::check_directory(directory)?;

    let saved = match provider {
        Provider::Gmail => {
            gmail::GmailClient::new(state, account_id)
                .await?
                .download_attachment(message_id, attachment_id, directory, limit)
                .await?
        }
        Provider::Outlook => {
            outlook::OutlookClient::new(state, account_id)
                .await?
                .download_attachment(message_id, attachment_id, directory, limit)
                .await?
        }
        Provider::ICloud => unreachable!("rejected by attachment_account"),
    };

    text_result(&serde_json::to_value(saved)?)
}

fn text_result(value: &Value) -> anyhow::Result<Value> {
    Ok(json!({
        "content": [{ "type": "text", "text": serde_json::to_string_pretty(value)? }]
    }))
}
