//! Tool names and input schemas advertised by `tools/list`.

use serde_json::{json, Value};

#[allow(dead_code)] // the tests include this file by path and do not list tools
pub fn list(sending_allowed: bool) -> Value {
    let mut tools = all();
    if let (false, Some(tools)) = (sending_allowed, tools.as_array_mut()) {
        tools.retain(|tool| tool["name"] != "send_message");
    }
    tools
}

#[allow(dead_code)]
fn all() -> Value {
    json!([
        {
            "name": "list_accounts",
            "description": "List all configured email accounts and their authentication status",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "auth_start",
            "description": "Start OAuth2 authentication for a Gmail or Outlook account. Gmail: opens a browser redirect flow. Outlook: uses device code flow (visit a URL and enter a short code). Auth completes automatically.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "provider": { "type": "string", "enum": ["gmail", "outlook"] },
                    "account_id": { "type": "string", "description": "Unique label for this account (e.g. 'work', 'personal')" },
                    "client_id": { "type": "string", "description": "OAuth2 client ID from Google Cloud Console or Azure AD" },
                    "client_secret": { "type": "string", "description": "OAuth2 client secret (required for Gmail; optional for Outlook public clients)" },
                    "read_only": { "type": "boolean", "description": "Ask only for read access (default true). false asks for full access, and is refused unless the server allows sending" },
                    "tenant": { "type": "string", "description": "Outlook only: consumers (default), organizations, common, a tenant GUID or a domain" }
                },
                "required": ["provider", "account_id", "client_id"]
            }
        },
        {
            "name": "auth_add_icloud",
            "description": "Add an iCloud account using an App-Specific Password. Generate one at appleid.apple.com → Sign-In & Security → App-Specific Passwords.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "account_id": { "type": "string" },
                    "email": { "type": "string", "description": "iCloud email (e.g. user@icloud.com)" },
                    "app_password": { "type": "string", "description": "App-Specific Password from appleid.apple.com" },
                    "read_only": { "type": "boolean", "description": "Refuse send_message for this account (default true). The password itself still has full access" }
                },
                "required": ["account_id", "email", "app_password"]
            }
        },
        {
            "name": "auth_remove",
            "description": "Remove a configured account",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "account_id": { "type": "string" }
                },
                "required": ["account_id"]
            }
        },
        {
            "name": "list_messages",
            "description": "List recent emails from an account",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "account_id": { "type": "string" },
                    "folder": { "type": "string", "description": "inbox (default), sent, drafts, trash, spam" },
                    "max_results": { "type": "integer", "description": "Max messages to return (default 20, max 50)" }
                },
                "required": ["account_id"]
            }
        },
        {
            "name": "get_message",
            "description": "Get full content of a specific email",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "account_id": { "type": "string" },
                    "message_id": { "type": "string" }
                },
                "required": ["account_id", "message_id"]
            }
        },
        {
            "name": "list_attachments",
            "description": "List the attachments of an email: name, content type, size and id (Gmail and Outlook)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "account_id": { "type": "string" },
                    "message_id": { "type": "string" }
                },
                "required": ["account_id", "message_id"]
            }
        },
        {
            "name": "download_attachment",
            "description": "Save one attachment to a local directory (owner-only file, never overwrites). Returns path, bytes and sha256, not the content.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "account_id": { "type": "string" },
                    "message_id": { "type": "string" },
                    "attachment_id": { "type": "string", "description": "id returned by list_attachments" },
                    "directory": { "type": "string", "description": "Absolute path of an existing directory" },
                    "max_bytes": { "type": "integer", "description": "Lower size limit (default and maximum 26214400)" }
                },
                "required": ["account_id", "message_id", "attachment_id", "directory"]
            }
        },
        {
            "name": "send_message",
            "description": "Send an email from a configured account",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "account_id": { "type": "string" },
                    "to": { "type": "string", "description": "Recipient email address" },
                    "subject": { "type": "string" },
                    "body": { "type": "string", "description": "Plain text body" },
                    "cc": { "type": "string", "description": "CC address (optional)" }
                },
                "required": ["account_id", "to", "subject", "body"]
            }
        },
        {
            "name": "search_messages",
            "description": "Search emails. Gmail supports operators (from:, subject:, has:attachment, etc). Outlook uses KQL syntax.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "account_id": { "type": "string" },
                    "query": { "type": "string" },
                    "max_results": { "type": "integer", "description": "Max results (default 20, max 50)" }
                },
                "required": ["account_id", "query"]
            }
        }
    ])
}
