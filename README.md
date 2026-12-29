# email-mcp

Multi-account email MCP server for Gmail, Outlook, and iCloud. Single native binary (Rust), no runtime required, handles OAuth token refresh automatically.

[![npm](https://img.shields.io/npm/v/@kembec/email-mcp)](https://www.npmjs.com/package/@kembec/email-mcp)
[![license](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey)](#)

## Install

```bash
npm install -g @kembec/email-mcp
```

Supports: macOS (arm64, x64), Linux (x64, arm64), Windows (x64).

## Add to your MCP client

### Cursor / Claude Desktop

Add to your MCP config (`~/.cursor/mcp.json` or `claude_desktop_config.json`):

```json
{
  "mcpServers": {
    "email": {
      "command": "npx",
      "args": ["-y", "@kembec/email-mcp"]
    }
  }
}
```

Or if installed globally:

```json
{
  "mcpServers": {
    "email": {
      "command": "email-mcp"
    }
  }
}
```

### Codex CLI

Add to `~/.codex/config.toml`:

```toml
[mcp_servers.email]
command = "npx"
args = ["-y", "@kembec/email-mcp"]
enabled = true
```

### Custom config directory

By default credentials are stored in `~/.config/email-mcp/accounts.json` (macOS/Linux) or `%APPDATA%\email-mcp\accounts.json` (Windows). Override with:

```json
{
  "mcpServers": {
    "email": {
      "command": "email-mcp",
      "env": {
        "EMAIL_MCP_CONFIG_DIR": "/path/to/your/config"
      }
    }
  }
}
```

### Codex CLI

Add to `~/.codex/config.toml`:

```toml
[mcp_servers.email]
command = "npx"
args = ["-y", "@kembec/email-mcp"]
enabled = true
```

## Setup

### Gmail

1. Create a project in [Google Cloud Console](https://console.cloud.google.com)
2. Enable the **Gmail API**
3. Create OAuth2 credentials → Desktop app → copy Client ID and Client Secret
4. Add `http://127.0.0.1` to Authorized redirect URIs (any port)

Add the `gmail.readonly` scope to the consent screen (see [Read-only accounts](#read-only-accounts)).

Then call `auth_start`:

```json
{
  "name": "auth_start",
  "arguments": {
    "provider": "gmail",
    "account_id": "work",
    "client_id": "YOUR_CLIENT_ID",
    "client_secret": "YOUR_CLIENT_SECRET"
  }
}
```

The tool returns a URL. Open it in your browser, authorize, and the flow completes automatically.

### Outlook

1. Register an app in [Azure AD](https://portal.azure.com/#blade/Microsoft_AAD_RegisteredApps/ApplicationsListBlade)
2. Add redirect URI: `http://localhost` → type: Mobile and desktop applications
3. Copy the Application (client) ID

Then call `auth_start`:

```json
{
  "name": "auth_start",
  "arguments": {
    "provider": "outlook",
    "account_id": "work",
    "client_id": "YOUR_APP_ID"
  }
}
```

For a work or school (Microsoft 365) account, register the app for organizational accounts and pass `tenant`: `organizations`, `common`, the tenant GUID or a verified domain. The default is `consumers` (personal accounts only). Some organizations require an administrator to approve the app.

Outlook uses **device code flow**: the tool returns a short URL and a code (e.g. `https://microsoft.com/devicelogin` + code `ABCD1234`). Open the URL, enter the code, and sign in. Auth completes in the background automatically.

### iCloud

1. Go to [appleid.apple.com](https://appleid.apple.com) → Sign-In & Security → App-Specific Passwords
2. Generate a password named `email-mcp`

```json
{
  "name": "auth_add_icloud",
  "arguments": {
    "account_id": "personal",
    "email": "you@icloud.com",
    "app_password": "xxxx-xxxx-xxxx-xxxx"
  }
}
```

## Read-only accounts

An account only reads unless you ask otherwise, and the server does not send: `send_message` is not listed and is refused. The choice is stored with the account and used on every token refresh.

| Provider | Scopes requested |
|----------|------------------|
| Gmail | `gmail.readonly`, `userinfo.email` |
| Outlook | `Mail.Read`, `User.Read`, `offline_access` |

To send, both steps are needed:

1. Start the server with `EMAIL_MCP_ALLOW_SEND=1` in its environment. No tool call can turn it on.
2. Pass `"read_only": false` to `auth_start` or `auth_add_icloud`. `auth_start` then asks for full access (`gmail.modify`; `Mail.ReadWrite` + `Mail.Send`). Both are refused without the first step.

`send_message` is refused on a read-only account before any network call. For iCloud, `read_only` only blocks `send_message`: an app-specific password always has full access.

Accounts saved with full access by an earlier version still read and, without the first step, do not send. Their stored grant could still send outside this server. To narrow one, revoke the app's access in your Google or Microsoft account and run `auth_start` again with the same `account_id`. Revoke first: a provider that still holds the old consent may grant it again, and a read-only sign-in that receives more than reading is refused and leaves the account as it was.

## Attachments

`list_attachments` returns `id`, `name`, `content_type` and `size` for each attachment. `download_attachment` saves one of them:

```json
{
  "name": "download_attachment",
  "arguments": {
    "account_id": "work",
    "message_id": "MESSAGE_ID",
    "attachment_id": "ID_FROM_LIST_ATTACHMENTS",
    "directory": "/absolute/path/to/an/existing/directory"
  }
}
```

It returns the `path`, `bytes` and `sha256` of the file, never its content.

- The file name comes from the sender and is sanitized (no path separators, no `..`, no leading dot).
- Existing files are never overwritten; the call fails instead.
- On macOS and Linux the file is created with mode `0600`.
- The limit is 25 MiB; `max_bytes` can only lower it.
- Outlook can download file attachments only (not attached messages or cloud links).
- iCloud attachments are not supported.

## Fetching PDF attachments from the command line (Gmail)

For unattended runs on macOS, without OAuth (an app password also sends; for a grant that only reads, see [below](#searching-gmail-without-a-password-that-can-send)). Store a Google [app password](https://myaccount.google.com/apppasswords) in the login keychain (`security` prompts for it):

```bash
security add-generic-password -s my-mail -a you@example.com -w
email-mcp fetch-pdfs --keychain-service my-mail --query 'has:attachment filename:pdf newer_than:40d' --out /absolute/dir
```

For iCloud Mail (`--provider icloud`; the default is `gmail`), store the full address as the account with an app-specific password:

```bash
email-mcp fetch-pdfs --provider icloud --keychain-service my-icloud --since 2026-11-01 --from bank.example --out /absolute/dir
```

- iCloud takes `--since YYYY-MM-DD` (required) and `--from <text>` (optional, repeatable up to 20, ASCII only; any of them matches) instead of `--query`. Mixing them across providers is `usage_invalid`.
- For `icloud.com`, `me.com` and `mac.com` addresses, login tries the part before the `@` first, then the full address once on a new connection. An address on your own domain is only tried in full.
- `--login <name>` signs in with that name instead of the account of the keychain entry: with a mailbox on your own domain, Apple may expect the address of the Apple Account.
- Every mailbox is read except junk, trash, drafts, sent and unselectable ones. `--max` counts across all of them, newest first inside each. A mailbox that cannot be read is counted in `mailboxes_failed` in the summary; if none opens the error is `mailbox_missing`.
- Messages whose structure shows no PDF, `.pdf` name or attached message are not downloaded.

For a personal Outlook account (`--provider outlook`), sign in once. The command prints an address and a code, waits for the person to enter it, and keeps the renewable grant in the login keychain, never in the output:

```bash
email-mcp outlook-login --keychain-service my-outlook --account you@outlook.com --client-id <application id>
email-mcp fetch-pdfs --provider outlook --client-id <application id> --keychain-service my-outlook --since 2026-11-01 --from bank.example --out /absolute/dir
```

- The application must be a public client open to personal accounts. It is asked for `Mail.Read`, `User.Read` and `offline_access`; a grant that could do anything else is refused (`scope_excessive`), and so is one from another account (`account_mismatch`). The only requests made to the mailbox are reads.
- Microsoft replaces the grant on each run; the new one is saved before any mail is read. If it lapses or is withdrawn, the run ends with `login_expired`: sign in again.
- To withdraw it, remove the application in the account's Microsoft privacy page (apps and services with access) and delete the keychain entry with `security delete-generic-password -s my-outlook`.
- `--since` and `--from` work as for iCloud, but `--from` looks only at the sender's address. Junk, deleted, drafts and sent are left out. Mail of the last five minutes waits for the next run.
- The cursor marks the time of arrival. A message moved into a read folder after the cursor passed its time is not seen.

- `--query` uses Gmail search syntax, ASCII only. `--max` limits the newest messages read (default 50, at most 200). `--list` writes nothing.
- The mailbox is opened with `EXAMINE` and bodies are read with `BODY.PEEK[]`: nothing is marked, moved, deleted or sent.
- Only attachments whose content is a PDF are saved (mode `0600`, never overwritten, 25 MiB at most); messages over 35 MiB are skipped with a line that says so (`message_too_large`, or `message_unreadable`). A repeated run reports `already_saved`.
- `--cursor /absolute/file.json` remembers how far each search got in each mailbox (UIDVALIDITY and last UID), so the next run reads only what arrived since. Each mark is written after the message's PDFs are on disk.
  - With a cursor, messages are read oldest first: what `--max` leaves out comes in the next run, and `unread_left` in the summary counts it.
  - Changing the search, the account or `--out` starts over, and so does a mailbox the server renumbered. A PDF deleted from `--out` is not fetched again; remove the cursor file for that.
  - A message that gets a Gmail label after the cursor passed it is not seen. Do not search by a label you apply later.
  - If another file already has a PDF's name, the mark stays before that message and the run ends with `name_conflict`: move that file and run again.
  - Errors: `cursor_invalid` (damaged file or bad path), `cursor_unsupported` (the server sends no UIDVALIDITY), `cursor_write_failed`, `mailbox_changed` (renumbered during the run; run it again).
- Output is one JSON line per attachment (`date`, `sender_domain`, `file_name`, `bytes`, `sha256`, `encrypted`, `status`) and a summary line (`messages_matched`, `saved`, `already_saved`, `skipped`).
- Errors exit non-zero with `error: <code>`: `keychain_entry_missing`, `login_failed`, `mailbox_missing`, `query_invalid`, among others.

## Searching mail from the command line

`search` finds mail by text, or lists what arrived since a day, in one account, read-only, with the same keychain entries as `fetch-pdfs`; run it once per account.

```bash
email-mcp search --provider gmail|icloud|outlook --keychain-service my-mail --text "factura de energía" \
  [--login <name>] [--client-id <application id>] [--since 2026-01-01] [--max 10]
email-mcp search --provider gmail --keychain-service my-mail --since 2026-12-26
```

- `--text` or `--since` is required. With `--since` alone only received mail is listed, sent left out: Gmail `after:`, iCloud `SINCE`, Outlook a `$filter` by date.

- `--client-id` is required for `outlook` and refused otherwise; `outlook` takes no `--login` and needs `outlook-login` first. `--max` is 1 to 50 (default 10). `--text` is up to 200 characters and 8 words, accents included, without line breaks.
- A message matches when it has every word, in any order and field; quotes and backslashes are dropped, and words such as `OR` or `from:x` are searched as written.
- One JSON line per message, newest first: `id`, `date` (UTC), `from` (`name`, `address`), `to`, `subject`, `snippet` (at most 500 characters). Then `{"messages_matched":…,"returned":…,"mailboxes_failed":…,"complete":true|false}`. No match is success.
- Gmail searches All Mail; iCloud searches every mailbox, sent included; Outlook uses Graph search, each word also among the recipients. Junk, trash and drafts are left out.
- `complete` is `false` when part of the account was not searched: a mailbox failed; Gmail does not show All Mail over IMAP (every listed mailbox is read, but archived mail without a label is out of reach); Outlook reached Graph's limit of about 1000 search results, or 100 pages.
- The connection and each IMAP command have 60 seconds; past them the error is `connection_failed`. An Outlook request has 120.
- Nothing is marked, moved or sent. Over 2 MB, a Gmail or iCloud message has an empty `snippet`; Outlook's is Graph's preview (about 255 characters) and no message is downloaded.
- In Gmail and iCloud, `id` is the `Message-ID`, and copies with the same one are returned once.

## Searching Gmail without a password that can send

An app password opens IMAP and also sends. With `--client-keychain-service`, `search` and `fetch-pdfs` use the Gmail API with a grant that only reads (`gmail.readonly`).

1. In Google Cloud Console, enable the **Gmail API**, create a "Desktop app" OAuth client and download its JSON.
2. Keep that JSON, on one line as downloaded, as the password of an entry made in Keychain Access. The prompt of `security … -w` cuts it at 128 characters, which ends in `client_invalid`.
3. Sign in once, then search or fetch:

```bash
email-mcp gmail-login --keychain-service my-gmail-read --account you@example.com \
  --client-keychain-service my-google-client
email-mcp search --provider gmail --keychain-service my-gmail-read \
  --client-keychain-service my-google-client --text "factura de energía"
email-mcp fetch-pdfs --keychain-service my-gmail-read --client-keychain-service my-google-client \
  --query 'has:attachment filename:pdf newer_than:40d' --out /absolute/dir
```

- `gmail-login` prints an address and waits up to 15 minutes for the browser to return to this machine. The grant is kept only if it reads mail and nothing more (`scope_missing`, `scope_excessive`) and belongs to `--account` (`account_mismatch`). Other codes: `client_invalid`, `login_declined`, `login_blocked` (the organization does not allow the app), `code_expired`, `login_failed`.
- Use a `--keychain-service` of its own: the grant replaces the password of an entry with the same name and account.
- `search` sends only reads to the mailbox. Spam and trash are left out. `snippet` is Gmail's own preview. `--login` is not accepted.
- `complete` is `false` with more than 10,000 matches, or when a message could not be read; those are counted in `mailboxes_failed`. `login_expired` means the grant lapsed or was withdrawn: sign in again.

With `fetch-pdfs`:

- PDFs are picked and named as over IMAP. Mail of the last five minutes waits for the next run.
- The cursor marks the time of arrival, apart from the IMAP one: after switching, the first run goes through the whole search again. A message taken out of spam after the cursor passed its time is not seen.
- A date in `--query` starts at midnight in California, as the Gmail API reads it; use seconds (`after:1772582400`) for an exact start.
- A quote or parenthesis left open is `query_invalid`. More than 10,000 matches are `too_many_messages`. If Google fails during the search, nothing is saved: run it again.

## A grant that only sends, kept by another program

For a service of yours that sends mail once a person approves it. `gmail-send-login` signs in, hands the grant to that service's secret store and forgets it. It sends nothing, and it does not change `EMAIL_MCP_ALLOW_SEND` or any account of this server.

```bash
email-mcp gmail-send-login --account you@example.com --client-keychain-service my-google-send-client \
  --deliver-to /absolute/path/to/program its arguments
```

- It asks Google for `gmail.send`, plus `openid email` to know whose grant it is; those two open no mail. A grant with any other permission is `scope_excessive`, one without `gmail.send` is `scope_missing`, and another account is `account_mismatch`.
- The program gets one JSON object on its standard input: `provider`, `account`, `scope`, `client_id`, `client_secret`, `refresh_token`. It runs without a shell and what it prints is dropped. Everything after its path is passed to it.
- Nothing secret is printed, written to disk or kept in the keychain here. Where it ends up depends on that program: use one that stores secrets, such as `wrangler secret put`.
- `delivered` means the program ended with 0, not that it read or stored the grant: check it there.
- If the program does not end with 0 within two minutes the error is `delivery_failed`. The grant may or may not be stored: check there, remove the app from the Google Account if in doubt, and sign in again. `keeper_missing` comes before the person is asked.
- Use a Google Cloud project other than the one that reads: withdrawing the app then leaves reading as it is.

## Tools

| Tool | Description |
|------|-------------|
| `list_accounts` | List configured accounts and auth status |
| `auth_start` | Start OAuth2 for Gmail or Outlook |
| `auth_add_icloud` | Add an iCloud account |
| `auth_remove` | Remove an account |
| `list_messages` | List recent emails (folders: inbox, sent, drafts, trash, spam) |
| `get_message` | Get full content of a specific email |
| `list_attachments` | List the attachments of an email (Gmail, Outlook) |
| `download_attachment` | Save an attachment to a local directory (Gmail, Outlook) |
| `send_message` | Send an email (supports `to`, `cc`); only with `EMAIL_MCP_ALLOW_SEND=1`, and refused on read-only accounts |
| `search_messages` | Search emails (Gmail: `from:`, `subject:`, `has:attachment` etc; Outlook: KQL) |

All tools require `account_id` to select the account.

## Multi-account

Configure as many accounts as needed, each with a unique `account_id`:

```json
{ "name": "list_accounts", "arguments": {} }
```

## Credentials storage

Tokens and app passwords are stored in `accounts.json` in the config directory. The file is only readable by the current user. Never commit this file.

## License

MIT
