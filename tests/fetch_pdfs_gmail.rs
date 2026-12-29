//! `fetch-pdfs` over the Gmail API, with a grant that only reads, against a local stub.
#![allow(dead_code)]

use serde_json::Value;
use std::path::PathBuf;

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
mod google_stub;
#[path = "../src/icloud.rs"]
mod icloud;
#[path = "../src/icloud_mail.rs"]
mod icloud_mail;
#[path = "../src/imap_readonly.rs"]
mod imap_readonly;
#[path = "../src/keychain.rs"]
mod keychain;
#[path = "../src/outlook_login.rs"]
mod outlook_login;
#[path = "../src/outlook_mail.rs"]
mod outlook_mail;
#[path = "../src/pdf_parts.rs"]
mod pdf_parts;
#[path = "../src/policy.rs"]
mod policy;

use google_stub::*;

const QUERY: &str = "from:bank.example OR from:other.example";

struct Job {
    base: PathBuf,
    max: usize,
}

fn job(tag: &str) -> Job {
    let name = format!("email-mcp-gmail-{}-{tag}", std::process::id());
    let base = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("out")).unwrap();
    Job { base, max: 50 }
}

struct Run {
    outcome: Result<(), &'static str>,
    /// Ids read whole, in order.
    read: Vec<String>,
    searches: Vec<String>,
    lines: Vec<Value>,
}

impl Job {
    fn files(&self) -> Vec<String> {
        let entries = std::fs::read_dir(self.base.join("out")).unwrap();
        let mut names: Vec<String> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    async fn fetch(&self, google: Google) -> Run {
        self.fetch_query(google, QUERY).await
    }

    async fn fetch_query(&self, google: Google, query: &str) -> Run {
        let (at, seen) = start(google).await;
        let options = fetch_pdfs::Options {
            service: "test".to_string(),
            login: None,
            source: fetch_pdfs::Source::GmailApi {
                query: query.to_string(),
                client_service: "client".to_string(),
            },
            out: self.base.join("out"),
            max: self.max,
            list_only: false,
            cursor: Some(self.base.join("cursor.json")),
        };
        let credential = keychain::Credential {
            account: ACCOUNT.to_string(),
            password: REFRESH.to_string(),
        };
        let http = outlook_login::http().unwrap();
        let session = gmail_login::renew(&http, &at, &client(), &credential)
            .await
            .unwrap();
        let mut output = Vec::new();
        let outcome = gmail_mail::run(&session, &credential, query, &options, &mut output).await;
        let output = String::from_utf8(output).unwrap();
        for private in [ACCESS, REFRESH, SECRET, ACCOUNT] {
            assert!(!output.contains(private), "{output}");
        }
        let paths: Vec<String> = seen.lock().unwrap().iter().map(|r| r.1.clone()).collect();
        let whole = |path: &String| {
            let id = path.strip_prefix("/api/users/me/messages/")?;
            Some(id.strip_suffix("?format=raw")?.to_string())
        };
        let search = |path: &String| {
            let query = path.strip_prefix("/api/users/me/messages?q=")?;
            let query = query.split('&').next().unwrap();
            Some(urlencoding::decode(query).unwrap().into_owned())
        };
        Run {
            outcome,
            read: paths.iter().filter_map(whole).collect(),
            searches: paths.iter().filter_map(search).collect(),
            lines: output
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
        }
    }
}

#[tokio::test]
async fn every_page_is_read_and_each_pdf_is_saved_whole() {
    let job = job("pages");
    let run = job.fetch(google()).await;
    assert_eq!(run.outcome, Ok(()));
    assert_eq!(run.read, ["m3", "m2", "m1"], "oldest first with a cursor");
    assert_eq!(run.searches, [QUERY, QUERY]);
    assert_eq!(run.lines[0]["sender_domain"], "bank.example");
    assert_eq!(run.lines.last().unwrap()["saved"], 3);
    let files = job.files();
    assert_eq!(files.len(), 3);
    assert!(files[2].starts_with("2026-03-04-") && files[2].ends_with("-m1.pdf"));
    let pdf = std::fs::read(job.base.join("out").join(&files[2])).unwrap();
    let body = "%PDF-1.7\nm1 \u{fb}\u{ff}\n%%EOF";
    assert!(pdf.starts_with(body.as_bytes()));
}

#[tokio::test]
async fn a_second_run_asks_only_for_what_is_near_the_mark_or_later() {
    let job = job("again");
    let mut first = google();
    first.ids = vec!["m2", "m3"];
    job.fetch(first).await;
    let run = job.fetch(google()).await;
    let after = NEWEST_MILLIS / 1000 - 86_400;
    let query = format!("({QUERY}) after:{after}");
    assert_eq!(run.searches, [query.clone(), query]);
    // The stub ignores the query: what it repeats from before the mark is not read again.
    assert!(run.read.is_empty());
}

#[tokio::test]
async fn a_short_run_leaves_the_rest_for_the_next_one() {
    let mut job = job("short");
    job.max = 2;
    let run = job.fetch(google()).await;
    assert_eq!(run.read, ["m3", "m2"]);
    assert_eq!(run.lines.last().unwrap()["unread_left"], 1);
    assert_eq!(job.fetch(google()).await.read, ["m1"]);
}

#[tokio::test]
async fn a_message_that_is_gone_is_said_and_does_not_stop_the_rest() {
    let mut state = google();
    state.gone = vec!["m2"];
    let run = job("gone").fetch(state).await;
    assert_eq!(run.outcome, Ok(()));
    assert!(run
        .lines
        .iter()
        .any(|line| line["status"] == "message_gone"));
    assert_eq!(run.lines.last().unwrap()["saved"], 2);
}

#[tokio::test]
async fn a_failed_or_endless_search_saves_nothing_and_leaves_no_mark() {
    let mut broken = google();
    broken.broken = vec!["m1"];
    let mut endless = google();
    endless.endless = true;
    for (state, code) in [(broken, "provider_error"), (endless, "too_many_messages")] {
        let job = job(code);
        let run = job.fetch(state).await;
        assert_eq!(run.outcome, Err(code));
        assert!(run.read.is_empty() && job.files().is_empty());
        assert!(!job.base.join("cursor.json").exists());
    }
}

#[tokio::test]
async fn a_query_left_open_is_refused_before_searching() {
    for query in ["subject:\"estado", "(from:a", "from:a) OR (from:b", " "] {
        let run = job("open").fetch_query(google(), query).await;
        assert_eq!(run.outcome, Err("query_invalid"), "{query}");
        assert!(run.searches.is_empty());
    }
    let closed = "subject:\"estado :)\" (from:a OR from:b)";
    let run = job("closed").fetch_query(google(), closed).await;
    assert_eq!(run.outcome, Ok(()));
}

#[test]
fn the_client_flag_selects_the_api_for_gmail_only() {
    let out = job("args").base.join("out");
    let parse = |flags: &str| {
        let base = format!("--keychain-service s --out {} {flags}", out.display());
        let args: Vec<String> = base.split(' ').map(str::to_string).collect();
        fetch_pdfs::parse_args(&args).map(|options| options.source)
    };
    let imap = parse("--query x");
    assert!(matches!(imap, Ok(fetch_pdfs::Source::Gmail { .. })));
    assert!(matches!(
        parse("--query x --client-keychain-service c"),
        Ok(fetch_pdfs::Source::GmailApi { client_service, .. }) if client_service == "c"
    ));
    for other in [
        "",
        "--query x --login b",
        "--provider icloud --since 2026-03-01",
        "--provider outlook --since 2026-03-01 --client-id 00000000-0000-4000-8000-000000000000",
    ] {
        let found = parse(format!("{other} --client-keychain-service c").trim_start());
        assert_eq!(found.err(), Some("usage_invalid"), "{other}");
    }
}
