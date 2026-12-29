//! The part of `email-mcp` that only reads, for programs that need it without the rest:
//! IMAP over `EXAMINE` and `BODY.PEEK`, the PDFs of a message and how they are stored.
//!
//! What sends, moves, marks or deletes mail stays in the binary and must not be added here.

pub mod attachments;
pub mod imap_readonly;
pub mod keychain;
pub mod pdf_parts;
