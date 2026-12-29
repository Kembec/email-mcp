//! Signs a personal Outlook account in once, for reading only, and keeps the renewable
//! grant in the keychain so that later runs need no person.

use crate::config::Provider;
use crate::keychain::{self, Credential};
use crate::policy;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::Write;
use std::time::{Duration, Instant};

const USAGE: &str = "usage_invalid";
const MAX_ANSWER_BYTES: u64 = 64 * 1024;

pub struct Endpoints {
    pub login: String,
    pub graph: String,
}

impl Endpoints {
    pub fn microsoft() -> Self {
        Self {
            login: "https://login.microsoftonline.com/consumers/oauth2/v2.0".to_string(),
            graph: "https://graph.microsoft.com/v1.0".to_string(),
        }
    }
}

/// Access to one mailbox. Deliberately not `Debug`: it holds a token.
pub struct Session {
    pub http: reqwest::Client,
    pub graph: String,
    pub access_token: String,
}

#[derive(Deserialize)]
struct DeviceCode {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    #[serde(default = "default_interval")]
    interval: u64,
}

fn default_interval() -> u64 {
    5
}

#[derive(Deserialize)]
struct Grant {
    access_token: String,
    refresh_token: Option<String>,
    scope: Option<String>,
}

pub type Save<'a> = &'a (dyn Fn(&str) -> Result<(), &'static str> + Sync);

/// A redirect is an error: a token only goes to the address it was issued for.
pub fn http() -> Result<reqwest::Client, &'static str> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| "connection_failed")
}

/// `email-mcp outlook-login --keychain-service <name> --account <address> --client-id <id>`
pub async fn main(args: &[String]) -> Result<(), &'static str> {
    let (mut service, mut account, mut client_id) = (None, None, None);
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or(USAGE)?.as_str();
        match flag.as_str() {
            "--keychain-service" => service = Some(value),
            "--account" => account = Some(value),
            "--client-id" => client_id = Some(value),
            _ => return Err(USAGE),
        }
    }
    let service = service.ok_or(USAGE)?;
    let account = account.ok_or(USAGE)?;
    let client_id = client_id.filter(|id| valid_client_id(id)).ok_or(USAGE)?;
    if !keychain::valid_service(service) || !keychain::valid_account(account) {
        return Err(USAGE);
    }
    let save = |token: &str| keychain::store(service, account, token);
    connect(
        &http()?,
        &Endpoints::microsoft(),
        client_id,
        account,
        &save,
        &mut std::io::stdout(),
    )
    .await
}

pub fn valid_client_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// Prints the code, waits for the person and saves the grant only when it reads and
/// nothing more, and belongs to `account`.
pub async fn connect(
    http: &reqwest::Client,
    at: &Endpoints,
    client_id: &str,
    account: &str,
    save: Save<'_>,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let scope = policy::scope(&Provider::Outlook, true);
    let form = [("client_id", client_id), ("scope", scope)];
    let (status, body) = post(http, &format!("{}/devicecode", at.login), &form).await?;
    if status != 200 {
        return Err("login_refused");
    }
    let device: DeviceCode = serde_json::from_value(body).map_err(|_| "provider_error")?;
    let deadline = Instant::now() + Duration::from_secs(device.expires_in);
    say(
        output,
        &json!({
            "status": "waiting",
            "url": device.verification_uri,
            "code": device.user_code,
            "expires_in": device.expires_in,
        }),
    )?;

    let grant = wait_for_person(http, at, client_id, &device, deadline).await?;
    policy::check_granted(true, grant.scope.as_deref()).map_err(|_| "scope_excessive")?;
    let session = Session {
        http: http.clone(),
        graph: at.graph.clone(),
        access_token: grant.access_token,
    };
    if !belongs_to(&session, account).await? {
        return Err("account_mismatch");
    }
    save(&grant.refresh_token.ok_or("grant_not_renewable")?)?;
    say(output, &json!({ "status": "connected" }))
}

async fn wait_for_person(
    http: &reqwest::Client,
    at: &Endpoints,
    client_id: &str,
    device: &DeviceCode,
    deadline: Instant,
) -> Result<Grant, &'static str> {
    let form = [
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ("client_id", client_id),
        ("device_code", device.device_code.as_str()),
    ];
    let mut interval = device.interval;
    loop {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        if Instant::now() >= deadline {
            return Err("code_expired");
        }
        let (status, body) = match post(http, &format!("{}/token", at.login), &form).await {
            Ok(answer) => answer,
            // The person may already have entered the code: a dropped connection is retried.
            Err("connection_failed") => continue,
            Err(code) => return Err(code),
        };
        if status == 200 {
            return serde_json::from_value(body).map_err(|_| "provider_error");
        }
        match body["error"].as_str() {
            Some("authorization_pending") => {}
            Some("slow_down") => interval += 5,
            Some("expired_token") => return Err("code_expired"),
            Some("authorization_declined" | "access_denied") => return Err("login_declined"),
            _ => return Err("login_failed"),
        }
    }
}

/// A new access token from the saved grant. Microsoft replaces the grant on each use, so
/// the new one is saved before any mail is read.
pub async fn renew(
    http: &reqwest::Client,
    at: &Endpoints,
    client_id: &str,
    credential: &Credential,
    save: Save<'_>,
) -> Result<Session, &'static str> {
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", client_id),
        ("refresh_token", credential.password.as_str()),
        ("scope", policy::scope(&Provider::Outlook, true)),
    ];
    let (status, body) = post(http, &format!("{}/token", at.login), &form).await?;
    if status != 200 {
        return Err(match body["error"].as_str() {
            Some("invalid_grant" | "interaction_required") => "login_expired",
            _ => "login_failed",
        });
    }
    let grant: Grant = serde_json::from_value(body).map_err(|_| "provider_error")?;
    policy::check_granted(true, grant.scope.as_deref()).map_err(|_| "scope_excessive")?;
    if let Some(next) = grant.refresh_token.filter(|t| *t != credential.password) {
        // Another renewal writing at the same moment makes a save fail its own check.
        save(&next).or_else(|_| save(&next))?;
    }
    Ok(Session {
        http: http.clone(),
        graph: at.graph.clone(),
        access_token: grant.access_token,
    })
}

async fn belongs_to(session: &Session, account: &str) -> Result<bool, &'static str> {
    let url = format!("{}/me?$select=mail,userPrincipalName", session.graph);
    let me = session.json(&url).await?;
    Ok(["mail", "userPrincipalName"]
        .iter()
        .filter_map(|key| me[key].as_str())
        .any(|address| address.eq_ignore_ascii_case(account)))
}

impl Session {
    pub async fn json(&self, url: &str) -> Result<Value, &'static str> {
        const MAX_JSON_BYTES: u64 = 4 * 1024 * 1024;
        let body = self.get(url, MAX_JSON_BYTES).await?;
        serde_json::from_slice(&body.ok_or("provider_error")?).map_err(|_| "provider_error")
    }

    /// The only request made with the token is a GET. `None` when the body is over `limit`.
    pub async fn get(&self, url: &str, limit: u64) -> Result<Option<Vec<u8>>, &'static str> {
        let request = self.http.get(url).bearer_auth(&self.access_token);
        let response = request.send().await.map_err(|_| "connection_failed")?;
        match response.status().as_u16() {
            200 => read_up_to(response, limit).await,
            401 => Err("login_expired"),
            404 => Err("not_found"),
            429 | 503 => Err("rate_limited"),
            _ => Err("provider_error"),
        }
    }
}

async fn read_up_to(
    mut response: reqwest::Response,
    limit: u64,
) -> Result<Option<Vec<u8>>, &'static str> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "connection_failed")? {
        if (body.len() + chunk.len()) as u64 > limit {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

pub(crate) async fn post(
    http: &reqwest::Client,
    url: &str,
    form: &[(&str, &str)],
) -> Result<(u16, Value), &'static str> {
    let request = http.post(url).form(form);
    let response = request.send().await.map_err(|_| "connection_failed")?;
    let status = response.status().as_u16();
    let body = read_up_to(response, MAX_ANSWER_BYTES).await?;
    // An answer that is not JSON has no error name; the status still says it failed.
    let body = serde_json::from_slice(&body.ok_or("provider_error")?).unwrap_or(Value::Null);
    Ok((status, body))
}

pub(crate) fn say(output: &mut (dyn Write + Send), line: &Value) -> Result<(), &'static str> {
    writeln!(output, "{line}")
        .and_then(|()| output.flush())
        .map_err(|_| "output_failed")
}
