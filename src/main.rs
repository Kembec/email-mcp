use anyhow::Result;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::task::JoinSet;

mod attachments;
mod config;
mod fetch_arrivals;
mod fetch_cursor;
mod fetch_pdfs;
mod gmail;
mod gmail_attachments;
mod gmail_login;
mod gmail_mail;
mod gmail_send_login;
mod icloud;
mod icloud_mail;
mod imap_readonly;
mod keychain;
mod mail_search;
mod mail_search_gmail;
mod mail_search_graph;
mod mail_search_imap;
mod mcp;
mod oauth;
mod outlook;
mod outlook_attachments;
mod outlook_login;
mod outlook_mail;
mod pdf_parts;
mod policy;
mod tool_schemas;
mod tools;

pub use config::AppState;

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let finished = match args.first().map(String::as_str) {
        Some("fetch-pdfs") => Some(fetch_pdfs::main(&args[1..]).await),
        Some("gmail-login") => Some(gmail_login::main(&args[1..]).await),
        Some("gmail-send-login") => Some(gmail_send_login::main(&args[1..]).await),
        Some("outlook-login") => Some(outlook_login::main(&args[1..]).await),
        Some("search") => Some(mail_search::main(&args[1..]).await),
        _ => None,
    };
    if let Some(result) = finished {
        if let Err(code) = result {
            eprintln!("error: {code}");
            std::process::exit(1);
        }
        return Ok(());
    }

    eprintln!("email-mcp starting");

    let state = Arc::new(AppState::new()?);
    let stdin = tokio::io::stdin();
    let mut reader = BufReader::new(stdin).lines();
    let stdout = Arc::new(tokio::sync::Mutex::new(tokio::io::stdout()));
    let mut tasks: JoinSet<()> = JoinSet::new();

    while let Some(line) = reader.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let state = state.clone();
        let stdout = stdout.clone();
        tasks.spawn(async move {
            if let Some(response) = mcp::handle_line(&line, &state).await {
                let mut out = stdout.lock().await;
                let _ = out.write_all(response.as_bytes()).await;
                let _ = out.write_all(b"\n").await;
                let _ = out.flush().await;
            }
        });
    }

    // Wait for all in-flight MCP requests to complete
    while tasks.join_next().await.is_some() {}

    // Wait for background tasks (e.g. device code polling) to complete
    let bg: Vec<_> = state.background_tasks.lock().await.drain(..).collect();
    for handle in bg {
        let _ = handle.await;
    }

    Ok(())
}
