//! `gmail-send-login` against a local stub of Google, with a script as the keeper.
#![cfg(unix)]
#![allow(dead_code)]

use base64::Engine;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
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
#[path = "../src/gmail_send_login.rs"]
mod gmail_send_login;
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

const SEND: &str = "https://www.googleapis.com/auth/gmail.send";

fn claims() -> Value {
    json!({ "iss": "https://accounts.google.com", "aud": "id-1", "email": ACCOUNT, "email_verified": true })
}

fn id_token(claims: &Value) -> String {
    let encode = |text: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text);
    format!("{}.{}.signature", encode("{}"), encode(&claims.to_string()))
}

fn sender() -> Google {
    Google {
        scope: format!("{SEND} {EMAIL} openid"),
        token_extra: json!({ "id_token": id_token(&claims()) }),
        ..google()
    }
}

struct Keep {
    folder: PathBuf,
}

/// A keeper that stores its standard input in the file named by its argument and ends with
/// `status`. It leaves beside it what others could see of it, and fails if what it prints
/// goes anywhere.
fn keep(tag: &str, status: u8) -> Keep {
    let name = format!("email-mcp-send-{}-{tag}", std::process::id());
    let folder = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let script = folder.join("keeper");
    let body = format!(
        "#!/bin/sh\n[ /dev/fd/1 -ef /dev/null ] && [ /dev/fd/2 -ef /dev/null ] || exit 9\n\
         (printf '%s\\n' \"$0\" \"$@\"; env) > \"$0.visible\"\ncat > \"$1\"\nexit {status}\n"
    );
    std::fs::write(&script, body).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    Keep { folder }
}

impl Keep {
    fn program(&self) -> String {
        self.folder.join("keeper").display().to_string()
    }

    /// With characters a shell would act on: the program is not run through one.
    fn kept(&self) -> PathBuf {
        self.folder.join("kept; $(x) here")
    }

    fn delivered(&self) -> Option<Value> {
        let raw = std::fs::read(self.kept()).ok()?;
        Some(serde_json::from_slice(&raw).unwrap())
    }
}

struct Login {
    result: Result<(), &'static str>,
    url: String,
    printed: String,
    seen: Vec<(String, String, String)>,
}

async fn login(google: Google, keep: &Keep) -> Login {
    let (at, seen) = start(google).await;
    let (sender, mut printed) = mpsc::unbounded_channel();
    let mut output = Printed(sender);
    let (http, client) = (outlook_login::http().unwrap(), client());
    let (program, args) = (keep.program(), [keep.kept().display().to_string()]);
    let keeper = gmail_send_login::Keeper {
        program: &program,
        args: &args,
    };
    let person = async {
        let mut all = String::new();
        while !all.ends_with('\n') {
            all.push_str(&printed.recv().await.unwrap());
        }
        let line: Value = serde_json::from_str(&all).unwrap();
        let url = line["url"].as_str().unwrap().to_string();
        let redirect = value_of(&url, "redirect_uri");
        let state = value_of(&url, "state");
        let address = redirect.strip_prefix("http://").unwrap();
        visit(address, &format!("/?state={state}&code=good")).await;
        (url, all)
    };
    let wait = Duration::from_secs(900);
    let connect =
        gmail_send_login::connect(&http, &at, &client, ACCOUNT, &keeper, wait, &mut output);
    let (result, (url, mut all)) = tokio::join!(connect, person);
    while let Ok(more) = printed.try_recv() {
        all.push_str(&more);
    }
    let seen = seen.lock().unwrap().clone();
    for secret in [ACCESS, REFRESH, SECRET] {
        assert!(!all.contains(secret), "{all}");
    }
    Login {
        result,
        url,
        printed: all,
        seen,
    }
}

#[tokio::test]
async fn asks_only_to_send_and_hands_the_grant_to_the_keeper() {
    let keep = keep("good", 0);
    let done = login(sender(), &keep).await;
    assert_eq!(done.result, Ok(()));
    assert_eq!(value_of(&done.url, "scope"), format!("{SEND} openid email"));
    assert!(done.printed.ends_with("{\"status\":\"delivered\"}\n"));
    let expected = json!({
        "provider": "gmail", "account": ACCOUNT, "scope": SEND,
        "client_id": "id-1", "client_secret": SECRET, "refresh_token": REFRESH,
    });
    assert_eq!(keep.delivered(), Some(expected));
    let visible = std::fs::read_to_string(keep.folder.join("keeper.visible")).unwrap();
    assert!(visible.contains("kept; $(x) here"));
    for secret in [ACCESS, REFRESH, SECRET] {
        assert!(!visible.contains(secret), "in its arguments or environment");
    }
    let paths: Vec<&str> = done.seen.iter().map(|r| r.1.as_str()).collect();
    assert_eq!(paths, ["/token"], "the grant is not used");
}

#[tokio::test]
async fn refuses_a_grant_that_is_not_exactly_sending() {
    for (scope, code) in [
        (format!("{EMAIL} openid"), "scope_missing"),
        (String::new(), "scope_missing"),
        (format!("{SEND} {READ}"), "scope_excessive"),
        (
            format!("{SEND} https://mail.google.com/"),
            "scope_excessive",
        ),
        (
            format!("{SEND} https://other.example/openid"),
            "scope_excessive",
        ),
    ] {
        let keep = keep("scope", 0);
        let done = login(Google { scope, ..sender() }, &keep).await;
        assert_eq!(done.result, Err(code));
        assert_eq!(keep.delivered(), None);
    }
}

#[tokio::test]
async fn refuses_a_grant_whose_owner_is_another_or_is_not_vouched_for() {
    for (claim, value, code) in [
        ("email", json!("other@example.com"), "account_mismatch"),
        ("email_verified", json!(false), "provider_error"),
        ("aud", json!("id-2"), "provider_error"),
        ("iss", json!("https://other.example"), "provider_error"),
    ] {
        let mut claims = claims();
        claims[claim] = value;
        let token_extra = json!({ "id_token": id_token(&claims) });
        let keep = keep("owner", 0);
        let done = login(
            Google {
                token_extra,
                ..sender()
            },
            &keep,
        )
        .await;
        assert_eq!(done.result, Err(code), "{claim}");
        assert_eq!(keep.delivered(), None);
    }
    for (extra, code) in [
        (json!({}), "provider_error"),
        (json!({ "id_token": "x.%.y" }), "provider_error"),
        (
            json!({ "id_token": id_token(&claims()), "refresh_token": null }),
            "grant_not_renewable",
        ),
    ] {
        let keep = keep("answer", 0);
        let token_extra = extra;
        let done = login(
            Google {
                token_extra,
                ..sender()
            },
            &keep,
        )
        .await;
        assert_eq!(done.result, Err(code));
        assert_eq!(keep.delivered(), None);
    }
}

#[tokio::test]
async fn a_keeper_that_fails_is_never_said_to_have_the_grant() {
    let done = login(sender(), &keep("fails", 3)).await;
    assert_eq!(done.result, Err("delivery_failed"));
    assert!(!done.printed.contains("delivered"));
}

#[tokio::test]
async fn without_a_keeper_the_person_is_not_asked() {
    let (at, seen) = start(sender()).await;
    let (http, client) = (outlook_login::http().unwrap(), client());
    let keep = keep("not-executable", 0);
    let plain = keep.program();
    std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o600)).unwrap();
    for program in ["/nowhere/keeper", "keeper", "/", plain.as_str()] {
        let keeper = gmail_send_login::Keeper { program, args: &[] };
        let mut output = Vec::new();
        let wait = Duration::from_secs(5);
        let asked =
            gmail_send_login::connect(&http, &at, &client, ACCOUNT, &keeper, wait, &mut output);
        assert_eq!(asked.await, Err("keeper_missing"));
        assert!(output.is_empty());
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn what_follows_the_program_is_its_own() {
    let split = |line: &str| -> Vec<String> { line.split(' ').map(str::to_string).collect() };
    let line =
        "--account a@example.com --client-keychain-service c --deliver-to /bin/k put --account x";
    let args = split(line);
    let options = gmail_send_login::parse_args(&args).ok().unwrap();
    assert_eq!((options.account, options.client_service), (ACCOUNT, "c"));
    assert_eq!(options.keeper.program, "/bin/k");
    assert_eq!(options.keeper.args, ["put", "--account", "x"]);
    for bad in [
        "--account a@example.com --client-keychain-service c",
        "--account a@example.com --deliver-to /bin/k",
        "--client-keychain-service c --deliver-to /bin/k",
        "--account a@example.com --client-keychain-service c --deliver-to",
        "--account a@example.com --keychain-service c --deliver-to /bin/k",
    ] {
        let args = split(bad);
        assert!(gmail_send_login::parse_args(&args).is_err(), "{bad}");
    }
}
