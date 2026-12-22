//! What each account is allowed to ask its provider for: OAuth scopes, the
//! Microsoft tenant, and the token requests built from them.

use crate::config::{Account, Provider};
use anyhow::Result;

pub const DEFAULT_TENANT: &str = "consumers";

const GMAIL_FULL: &str =
    "https://www.googleapis.com/auth/gmail.modify https://www.googleapis.com/auth/userinfo.email";
const GMAIL_READ_ONLY: &str =
    "https://www.googleapis.com/auth/gmail.readonly https://www.googleapis.com/auth/userinfo.email";
const OUTLOOK_FULL: &str = "https://graph.microsoft.com/Mail.ReadWrite https://graph.microsoft.com/Mail.Send https://graph.microsoft.com/User.Read offline_access";
const OUTLOOK_READ_ONLY: &str =
    "https://graph.microsoft.com/Mail.Read https://graph.microsoft.com/User.Read offline_access";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

pub fn scope(provider: &Provider, read_only: bool) -> &'static str {
    match (provider, read_only) {
        (Provider::Gmail, false) => GMAIL_FULL,
        (Provider::Gmail, true) => GMAIL_READ_ONLY,
        (Provider::Outlook, false) => OUTLOOK_FULL,
        (Provider::Outlook, true) => OUTLOOK_READ_ONLY,
        (Provider::ICloud, _) => "",
    }
}

/// The tenant ends up inside a login URL, so only the documented shapes pass:
/// the three aliases, a GUID or a domain name.
pub fn validate_tenant(tenant: &str) -> Result<()> {
    let alias = matches!(tenant, "consumers" | "organizations" | "common");
    if alias || is_guid(tenant) || is_domain(tenant) {
        return Ok(());
    }
    anyhow::bail!(
        "invalid tenant '{}'; use consumers, organizations, common, a tenant GUID or a domain",
        tenant.escape_default()
    )
}

fn is_guid(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(g, len)| g.len() == len && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_domain(value: &str) -> bool {
    let labels: Vec<&str> = value.split('.').collect();
    let label_ok = |l: &&str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    value.len() <= 253
        && labels.len() >= 2
        && labels.iter().all(label_ok)
        && labels
            .last()
            .is_some_and(|tld| tld.bytes().any(|b| b.is_ascii_alphabetic()))
}

fn microsoft_url(tenant: Option<&str>, endpoint: &str) -> String {
    format!(
        "https://login.microsoftonline.com/{}/oauth2/v2.0/{endpoint}",
        tenant.unwrap_or(DEFAULT_TENANT)
    )
}

pub fn token_url(provider: &Provider, tenant: Option<&str>) -> Result<String> {
    match provider {
        Provider::Gmail => Ok(GOOGLE_TOKEN_URL.to_string()),
        Provider::Outlook => Ok(microsoft_url(tenant, "token")),
        Provider::ICloud => anyhow::bail!("iCloud does not use OAuth tokens"),
    }
}

pub type Form = Vec<(&'static str, String)>;

pub fn device_code_request(
    tenant: Option<&str>,
    client_id: &str,
    read_only: bool,
) -> (String, Form) {
    (
        microsoft_url(tenant, "devicecode"),
        vec![
            ("client_id", client_id.to_string()),
            ("scope", scope(&Provider::Outlook, read_only).to_string()),
        ],
    )
}

pub fn refresh_request(account: &Account) -> Result<(String, Form)> {
    let url = token_url(&account.provider, account.tenant.as_deref())?;
    let refresh_token = account
        .refresh_token
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no refresh token for account '{}'", account.id))?;

    let mut form = vec![
        ("grant_type", "refresh_token".to_string()),
        ("client_id", account.client_id.clone()),
        ("refresh_token", refresh_token),
    ];
    if let Some(secret) = &account.client_secret {
        form.push(("client_secret", secret.clone()));
    }
    // Full-access accounts keep the request they have always sent.
    if account.read_only {
        form.push(("scope", scope(&account.provider, true).to_string()));
    }
    Ok((url, form))
}
