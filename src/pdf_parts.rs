//! Picks the PDF candidates out of a MIME message.

use mail_parser::{Message, MessageParser, MimeHeaders, PartType};

/// Forwarded messages inside messages are followed this deep at most.
const MAX_NESTING: usize = 5;

pub struct Candidate {
    pub name: String,
    pub data: Vec<u8>,
}

pub struct ParsedMail {
    /// Only the domain of the first `From` address, never the address.
    pub sender_domain: String,
    pub candidates: Vec<Candidate>,
}

pub fn parse(raw: &[u8]) -> Option<ParsedMail> {
    let message = MessageParser::default().parse(raw)?;
    let sender_domain = message
        .from()
        .and_then(|from| from.first())
        .and_then(|address| address.address.as_deref())
        .and_then(|address| address.rsplit_once('@'))
        .map(|(_, domain)| {
            domain
                .chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-'))
                .collect::<String>()
                .to_lowercase()
        })
        .unwrap_or_default();
    let mut candidates = Vec::new();
    collect(&message, 0, &mut candidates);
    Some(ParsedMail {
        sender_domain,
        candidates,
    })
}

fn collect(message: &Message<'_>, depth: usize, found: &mut Vec<Candidate>) {
    for part in &message.parts {
        if let PartType::Message(nested) = &part.body {
            if depth < MAX_NESTING {
                collect(nested, depth + 1, found);
            }
            continue;
        }
        let name = part.attachment_name().unwrap_or("");
        let declared_pdf = part.content_type().is_some_and(|kind| {
            kind.ctype().eq_ignore_ascii_case("application")
                && kind
                    .subtype()
                    .is_some_and(|sub| sub.eq_ignore_ascii_case("pdf"))
        });
        if declared_pdf || has_pdf_extension(name) {
            found.push(Candidate {
                name: name.to_string(),
                data: part.contents().to_vec(),
            });
        }
    }
}

pub fn has_pdf_extension(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".pdf")
}
