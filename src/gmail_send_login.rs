//! Signs a Google account in with a grant that only sends, and hands it to the program that
//! will keep it. Nothing here sends: the grant is neither used, printed nor written to disk.

use crate::gmail_login::{self, Client, Endpoints};
use crate::keychain::{self, SystemSecurity};
use crate::outlook_login::{http, say};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

const USAGE: &str = "usage_invalid";
const DELIVERY_WAIT: Duration = Duration::from_secs(120);
const SEND_PERMISSION: &str = "https://www.googleapis.com/auth/gmail.send";
/// `openid email` opens no mail: a grant that only sends cannot ask the mailbox whose it is.
const SCOPE: &str = "https://www.googleapis.com/auth/gmail.send openid email";
/// Google may answer `email` by its long name.
const IDENTITY: [&str; 3] = [
    "openid",
    "email",
    "https://www.googleapis.com/auth/userinfo.email",
];
const ISSUERS: [&str; 2] = ["https://accounts.google.com", "accounts.google.com"];

/// Who receives the grant, on its standard input. Run as given, never through a shell.
pub struct Keeper<'a> {
    pub program: &'a str,
    pub args: &'a [String],
}

pub struct Options<'a> {
    pub account: &'a str,
    pub client_service: &'a str,
    pub keeper: Keeper<'a>,
}

/// Everything after the program of `--deliver-to` belongs to that program.
pub fn parse_args(args: &[String]) -> Result<Options<'_>, &'static str> {
    let (mut account, mut client_service, mut keeper) = (None, None, None);
    let mut at = 0;
    while keeper.is_none() {
        let flag = args.get(at).ok_or(USAGE)?;
        let value = args.get(at + 1).ok_or(USAGE)?.as_str();
        at += 2;
        match flag.as_str() {
            "--account" => account = Some(value),
            "--client-keychain-service" => client_service = Some(value),
            "--deliver-to" => {
                keeper = Some(Keeper {
                    program: value,
                    args: &args[at..],
                })
            }
            _ => return Err(USAGE),
        }
    }
    let options = Options {
        account: account.ok_or(USAGE)?,
        client_service: client_service.ok_or(USAGE)?,
        keeper: keeper.ok_or(USAGE)?,
    };
    if !keychain::valid_service(options.client_service) || !keychain::valid_account(options.account)
    {
        return Err(USAGE);
    }
    Ok(options)
}

/// `email-mcp gmail-send-login --account <address> --client-keychain-service <name>
/// --deliver-to <absolute program> [its arguments…]`
pub async fn main(args: &[String]) -> Result<(), &'static str> {
    let options = parse_args(args)?;
    let client = gmail_login::load_client(options.client_service, &SystemSecurity)?;
    connect(
        &http()?,
        &Endpoints::google()?,
        &client,
        options.account,
        &options.keeper,
        gmail_login::WAIT,
        &mut std::io::stdout(),
    )
    .await
}

/// Delivers the grant only when it sends mail and nothing more, and belongs to `account`.
pub async fn connect(
    http: &reqwest::Client,
    at: &Endpoints,
    client: &Client,
    account: &str,
    keeper: &Keeper<'_>,
    wait: Duration,
    output: &mut (dyn Write + Send),
) -> Result<(), &'static str> {
    // Before the person is asked: a grant with nowhere to go would be lost.
    if !can_run(Path::new(keeper.program)) {
        return Err("keeper_missing");
    }
    let body = gmail_login::authorize(http, at, client, account, SCOPE, wait, output).await?;
    check_scope(body["scope"].as_str().unwrap_or_default())?;
    let owner = owner(&body, &client.client_id)?;
    if !owner.eq_ignore_ascii_case(account) {
        return Err("account_mismatch");
    }
    let refresh_token = body["refresh_token"]
        .as_str()
        .ok_or("grant_not_renewable")?;
    // The keeper renews access by itself, for which Google asks for the client too.
    let grant = json!({
        "provider": "gmail",
        "account": owner,
        "scope": SEND_PERMISSION,
        "client_id": client.client_id,
        "client_secret": client.client_secret,
        "refresh_token": refresh_token,
    });
    deliver(keeper, grant.to_string().as_bytes()).await?;
    say(output, &json!({ "status": "delivered" }))
}

fn can_run(program: &Path) -> bool {
    #[cfg(unix)]
    let executable = |found: &std::fs::Metadata| {
        std::os::unix::fs::PermissionsExt::mode(&found.permissions()) & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = |_: &std::fs::Metadata| true;
    program.is_absolute()
        && std::fs::metadata(program).is_ok_and(|found| found.is_file() && executable(&found))
}

fn check_scope(granted: &str) -> Result<(), &'static str> {
    let is_known = |scope: &str| scope == SEND_PERMISSION || IDENTITY.contains(&scope);
    if !granted.split_whitespace().all(is_known) {
        return Err("scope_excessive");
    }
    // The person can untick the mail permission.
    if !granted.split_whitespace().any(|s| s == SEND_PERMISSION) {
        return Err("scope_missing");
    }
    Ok(())
}

/// The verified address in the ID token. It comes straight from Google's token address over
/// TLS, which is what vouches for it: its signature adds nothing here.
fn owner(body: &Value, client_id: &str) -> Result<String, &'static str> {
    const INVALID: &str = "provider_error";
    let token = body["id_token"].as_str().ok_or(INVALID)?;
    let claims = token.split('.').nth(1).ok_or(INVALID)?;
    let claims = URL_SAFE_NO_PAD.decode(claims).map_err(|_| INVALID)?;
    let claims: Value = serde_json::from_slice(&claims).map_err(|_| INVALID)?;
    let issued_by_google = claims["iss"].as_str().is_some_and(|i| ISSUERS.contains(&i));
    if !issued_by_google || claims["aud"] != client_id || claims["email_verified"] != true {
        return Err(INVALID);
    }
    Ok(claims["email"].as_str().ok_or(INVALID)?.to_string())
}

/// What the program prints is dropped: it could repeat what it was given.
async fn deliver(keeper: &Keeper<'_>, grant: &[u8]) -> Result<(), &'static str> {
    const FAILED: &str = "delivery_failed";
    let mut child = tokio::process::Command::new(keeper.program)
        .args(keeper.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| FAILED)?;
    let mut stdin = child.stdin.take().ok_or(FAILED)?;
    let handed = async {
        stdin.write_all(grant).await?;
        stdin.shutdown().await?;
        drop(stdin);
        child.wait().await
    };
    match tokio::time::timeout(DELIVERY_WAIT, handed).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        _ => Err(FAILED),
    }
}
