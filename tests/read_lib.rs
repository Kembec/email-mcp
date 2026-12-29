//! The library as another program uses it: a whole read, and nothing but reads.

use mail_read::imap_readonly::{quote_query, Mailbox};
use mail_read::{attachments, keychain::Credential, pdf_parts};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

const MESSAGE: &str = "From: Bank <alerts@bank.example>\r\nContent-Type: application/pdf\r\n\
    Content-Disposition: attachment; filename=\"march.pdf\"\r\n\r\n%PDF-1.7\nbody\n%%EOF\r\n";

/// Answers one message and returns every command it was sent.
async fn serve(stream: DuplexStream) -> Vec<String> {
    let mut stream = BufReader::new(stream);
    let mut seen = Vec::new();
    let mut line = String::new();
    while stream.read_line(&mut line).await.unwrap() > 0 {
        let (tag, command) = line.trim_end().split_once(' ').unwrap();
        let data = match command.split(' ').next().unwrap() {
            "LIST" => "* LIST (\\HasNoChildren \\All) \"/\" \"All\"\r\n".to_string(),
            "EXAMINE" => "* 1 EXISTS\r\n* OK [UIDVALIDITY 5] ok\r\n".to_string(),
            "UID" if command.starts_with("UID SEARCH ") => "* SEARCH 7\r\n".to_string(),
            "UID" if command.contains("RFC822.SIZE") => format!(
                "* 1 FETCH (UID 7 RFC822.SIZE {} INTERNALDATE \"05-Mar-2026 10:00:00 +0000\")\r\n",
                MESSAGE.len()
            ),
            "UID" => format!(
                "* 1 FETCH (UID 7 BODY[] {{{}}}\r\n{MESSAGE})\r\n",
                MESSAGE.len()
            ),
            _ => String::new(),
        };
        let reply = format!("{data}{tag} OK done\r\n");
        seen.push(command.to_string());
        stream.write_all(reply.as_bytes()).await.unwrap();
        line.clear();
    }
    seen
}

#[tokio::test]
async fn reads_a_pdf_with_commands_that_change_nothing() {
    let (client, server) = tokio::io::duplex(1 << 16);
    let server = tokio::spawn(serve(server));
    let credential = Credential {
        account: "someone@example.com".to_string(),
        password: "made-up".to_string(),
    };
    let mut mailbox = Mailbox::login(client, &credential).await.unwrap();
    let opened = mailbox.open().await.unwrap();
    assert_eq!(
        (opened.name.as_str(), opened.uid_validity),
        ("All", Some(5))
    );
    let query = quote_query("from:bank.example").unwrap();
    assert_eq!(mailbox.search(&query).await.unwrap(), [7]);
    let metadata = mailbox.metadata(7).await.unwrap();
    assert_eq!(metadata.size, MESSAGE.len() as u64);
    let raw = mailbox.message(7).await.unwrap();
    mailbox.logout().await;

    let mail = pdf_parts::parse(&raw).unwrap();
    assert_eq!(mail.candidates.len(), 1);
    assert_eq!(
        attachments::sanitize_file_name("../march.pdf"),
        "__march.pdf"
    );

    for command in server.await.unwrap() {
        let reads = ["LOGIN ", "LIST ", "EXAMINE ", "UID SEARCH ", "LOGOUT"]
            .iter()
            .any(|allowed| command.starts_with(allowed));
        let peeks = command.starts_with("UID FETCH ")
            && (!command.contains("BODY[") || command.contains("BODY.PEEK["));
        assert!(reads || peeks, "{command}");
    }
}
