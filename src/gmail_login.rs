//! Signs a Google account in once, for reading only, through the desktop app flow (loopback
//! and PKCE), keeps the renewable grant in the keychain and renews access from it.

use crate::config::Provider;
use crate::keychain::{self, Credential, SecurityRunner, SystemSecurity};
use crate::outlook_login::{http, post, say, Save, Session};
use crate::policy;
use base64::Engine;
use rand::Rng;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const USAGE: &str = "usage_invalid";
pub const WAIT: Duration = Duration::from_secs(900);
/// A connection that sends nothing, as browsers open ahead of time, is dropped.
const REQUEST_WAIT: Duration = Duration::from_secs(5);
const MAX_REQUEST_BYTES: usize = 32 * 1024;
const READ_PERMISSION: &str = "https://www.googleapis.com/auth/gmail.readonly";
/// Errors by which an organization, not the person, refuses the app.
const POLICY_ERRORS: [&str; 2] = ["admin_policy_enforced", "org_internal"];

pub struct Endpoints {
    pub auth: String,
    pub token: String,
    pub api: String,
}

impl Endpoints {
    pub fn google() -> Result<Self, &'static str> {
        Ok(Self {
            auth: "https://accounts.google.com/o/oauth2/v2/auth".to_string(),
            token: policy::token_url(&Provider::Gmail, None).map_err(|_| "provider_error")?,
            api: "https://gmail.googleapis.com/gmail/v1".to_string(),
        })
    }
}

/// The "Desktop app" client Google issues. Deliberately not `Debug`: it holds a secret.
#[derive(Deserialize)]
pub struct Client {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Deserialize)]
struct ClientFile {
    installed: Client,
}

#[derive(Deserialize)]
struct Grant {
    access_token: String,
    refresh_token: Option<String>,
    scope: Option<String>,
}

/// The client JSON as downloaded from Google, kept as the password of a keychain entry.
pub fn load_client(service: &str, runner: &dyn SecurityRunner) -> Result<Client, &'static str> {
    const INVALID: &str = "client_invalid";
    let entry = keychain::load(service, runner).map_err(|_| INVALID)?;
    let file: ClientFile = serde_json::from_str(&entry.password).map_err(|_| INVALID)?;
    let client = file.installed;
    if client.client_id.is_empty() || client.client_secret.is_empty() {
        return Err(INVALID);
    }
    Ok(client)
}

/// `email-mcp gmail-login --keychain-service <name> --account <address>
/// --client-keychain-service <name>`
pub async fn main(args: &[String]) -> Result<(), &'static str> {
    let (mut service, mut account, mut client_service) = (None, None, None);
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or(USAGE)?.as_str();
        match flag.as_str() {
            "--keychain-service" => service = Some(value),
            "--account" => account = Some(value),
            "--client-keychain-service" => client_service = Some(value),
            _ => return Err(USAGE),
        }
    }
    let service = service.ok_or(USAGE)?;
    let account = account.ok_or(USAGE)?;
    let client_service = client_service.ok_or(USAGE)?;
    // The same name for both would replace the client with the grant.
    if !keychain::valid_service(service)
        || !keychain::valid_service(client_service)
        || !keychain::valid_account(account)
        || service == client_service
    {
        return Err(USAGE);
    }
    let client = load_client(client_service, &SystemSecurity)?;
    let save = |token: &str| keychain::store(service, account, token);
    connect(
        &http()?,
        &Endpoints::google()?,
        &client,
        account,
        &save,
        WAIT,
        &mut std::io::stdout(),
    )
    .await
}

fn random_token() -> String {
    let bytes: [u8; 32] = rand::thread_rng().gen();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Prints the address, waits for the person and saves the grant only when it reads mail and
/// nothing more, and belongs to `account`.
pub async fn connect(
    http: &reqwest::Client,
    at: &Endpoints,
    client: &Client,
    account: &str,
    save: Save<'_>,
    wait: Duration,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    let scope = policy::scope(&Provider::Gmail, true);
    let body = authorize(http, at, client, account, scope, wait, output).await?;
    let grant = read_only_grant(body)?;
    let session = session(http, at, grant.access_token);
    let profile = session
        .json(&format!("{}/users/me/profile", session.graph))
        .await?;
    let owner = profile["emailAddress"].as_str().ok_or("provider_error")?;
    if !owner.eq_ignore_ascii_case(account) {
        return Err("account_mismatch");
    }
    save(&grant.refresh_token.ok_or("grant_not_renewable")?)?;
    say(output, &json!({ "status": "connected" }))
}

/// Asks the person for `scope` in the browser and returns Google's answer as it came: what
/// was granted, and by whom, is for the caller to check.
pub async fn authorize(
    http: &reqwest::Client,
    at: &Endpoints,
    client: &Client,
    account: &str,
    scope: &str,
    wait: Duration,
    output: &mut (dyn Write + Send),
) -> Result<Value, &'static str> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| "connection_failed")?;
    let port = listener
        .local_addr()
        .map_err(|_| "connection_failed")?
        .port();
    let redirect = format!("http://127.0.0.1:{port}");
    let (state, verifier) = (random_token(), random_token());
    let challenge = challenge(&verifier);
    let query: Vec<String> = [
        ("client_id", client.client_id.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("response_type", "code"),
        ("scope", scope),
        ("access_type", "offline"),
        ("prompt", "consent"),
        ("login_hint", account),
        ("state", state.as_str()),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
    ]
    .iter()
    .map(|(key, value)| format!("{key}={}", urlencoding::encode(value)))
    .collect();
    say(
        output,
        &json!({
            "status": "waiting",
            "url": format!("{}?{}", at.auth, query.join("&")),
            "expires_in": wait.as_secs(),
        }),
    )?;

    let code = tokio::time::timeout(wait, wait_for_return(&listener, &state))
        .await
        .map_err(|_| "code_expired")??;
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", client.client_id.as_str()),
        ("client_secret", client.client_secret.as_str()),
        ("code", code.as_str()),
        ("code_verifier", verifier.as_str()),
        ("redirect_uri", redirect.as_str()),
    ];
    let (status, body) = post(http, &at.token, &form).await?;
    if status != 200 {
        return Err("login_failed");
    }
    Ok(body)
}

/// The session's `graph` is the address of the API its token was issued for.
fn session(http: &reqwest::Client, at: &Endpoints, access_token: String) -> Session {
    Session {
        http: http.clone(),
        graph: at.api.clone(),
        access_token,
    }
}

/// The person can untick the mail permission, so its presence is required, not assumed.
fn read_only_grant(body: Value) -> Result<Grant, &'static str> {
    let grant: Grant = serde_json::from_value(body).map_err(|_| "provider_error")?;
    let granted = grant.scope.as_deref();
    policy::check_granted(true, granted).map_err(|_| "scope_excessive")?;
    let mut scopes = granted.unwrap_or_default().split_whitespace();
    if !scopes.any(|scope| scope == READ_PERMISSION) {
        return Err("scope_missing");
    }
    Ok(grant)
}

/// The code of the first request that carries this run's `state`. Anything else that reaches
/// the port is refused and the wait goes on.
async fn wait_for_return(listener: &TcpListener, state: &str) -> Result<String, &'static str> {
    loop {
        let (mut stream, _) = listener.accept().await.map_err(|_| "connection_failed")?;
        let Ok(Some(target)) = tokio::time::timeout(REQUEST_WAIT, target(&mut stream)).await else {
            continue;
        };
        let query = target.split_once('?').map_or("", |(_, query)| query);
        if parameter(query, "state").as_deref() != Some(state) {
            answer(&mut stream, false).await;
            continue;
        }
        if let Some(error) = parameter(query, "error") {
            answer(&mut stream, true).await;
            return Err(if POLICY_ERRORS.contains(&error.as_str()) {
                "login_blocked"
            } else {
                "login_declined"
            });
        }
        let code = parameter(query, "code").filter(|code| !code.is_empty());
        answer(&mut stream, code.is_some()).await;
        if let Some(code) = code {
            return Ok(code);
        }
    }
}

/// The path and query of a `GET`.
async fn target(stream: &mut TcpStream) -> Option<String> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 || raw.len() + read > MAX_REQUEST_BYTES {
            return None;
        }
        raw.extend_from_slice(&chunk[..read]);
    }
    let head = String::from_utf8_lossy(&raw);
    let mut parts = head.lines().next()?.split(' ');
    (parts.next()? == "GET")
        .then(|| parts.next().map(str::to_string))
        .flatten()
}

fn parameter(query: &str, name: &str) -> Option<String> {
    let value = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == name)?
        .1;
    Some(urlencoding::decode(value).ok()?.into_owned())
}

/// The browser only needs to be told whether it can be closed: a failed write changes nothing.
async fn answer(stream: &mut TcpStream, accepted: bool) {
    let (status, text) = if accepted {
        (
            "200 OK",
            "Done. Close this window and return to the terminal.",
        )
    } else {
        ("400 Bad Request", "Not the expected request.")
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// A new access token from the saved grant, refused unless it still only reads.
pub async fn renew(
    http: &reqwest::Client,
    at: &Endpoints,
    client: &Client,
    credential: &Credential,
) -> Result<Session, &'static str> {
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", client.client_id.as_str()),
        ("client_secret", client.client_secret.as_str()),
        ("refresh_token", credential.password.as_str()),
    ];
    let (status, body) = post(http, &at.token, &form).await?;
    if status != 200 {
        return Err(match body["error"].as_str() {
            Some("invalid_grant") => "login_expired",
            _ => "login_failed",
        });
    }
    let grant = read_only_grant(body)?;
    Ok(session(http, at, grant.access_token))
}
