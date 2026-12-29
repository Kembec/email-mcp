use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use tokio::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Gmail,
    Outlook,
    ICloud,
}

impl std::fmt::Display for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Provider::Gmail => write!(f, "gmail"),
            Provider::Outlook => write!(f, "outlook"),
            Provider::ICloud => write!(f, "icloud"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub provider: Provider,
    pub email: Option<String>,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub expires_at: Option<i64>,
    pub icloud_password: Option<String>,
    /// Chosen at auth time; accounts saved before it existed have full access.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// Microsoft tenant; absent means consumers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct AccountsFile {
    accounts: Vec<Account>,
}

#[allow(dead_code)] // the tests include this file by path and use only a part of it
pub struct PendingAuth {
    pub account_id: String,
    pub code_verifier: String,
    pub redirect_uri: String,
    pub provider: Provider,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub read_only: bool,
}

/// Whoever configures the server turns sending on; no tool call can.
pub const ALLOW_SEND_VAR: &str = "EMAIL_MCP_ALLOW_SEND";

pub struct AppState {
    pub config_dir: PathBuf,
    /// Off unless the environment says so. While off, no permission to send is asked for either.
    pub sending_allowed: bool,
    // Copy of accounts.json, re-read before each use: another process may have changed an account,
    // and a stale copy must not bring back its old access. The Mutex serializes this process.
    accounts: Mutex<Vec<Account>>,
    pub pending_auths: Mutex<HashMap<String, PendingAuth>>,
    // Background task handles (e.g. device code polling) that must finish before shutdown.
    pub background_tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl AppState {
    #[allow(dead_code)]
    pub fn new() -> Result<Self> {
        let config_dir = if let Ok(dir) = std::env::var("EMAIL_MCP_CONFIG_DIR") {
            PathBuf::from(dir)
        } else {
            dirs::config_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("email-mcp")
        };
        let mut state = Self::with_dir(config_dir)?;
        state.sending_allowed = std::env::var(ALLOW_SEND_VAR).is_ok_and(|value| value == "1");
        Ok(state)
    }

    pub fn with_dir(config_dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&config_dir)?;

        let accounts_path = config_dir.join("accounts.json");
        let accounts = if accounts_path.exists() {
            let data = std::fs::read_to_string(&accounts_path)?;
            serde_json::from_str::<AccountsFile>(&data)
                .map(|f| f.accounts)
                .unwrap_or_default()
        } else {
            vec![]
        };

        Ok(Self {
            config_dir,
            sending_allowed: false,
            accounts: Mutex::new(accounts),
            pending_auths: Mutex::new(HashMap::new()),
            background_tasks: Mutex::new(Vec::new()),
        })
    }

    fn accounts_path(&self) -> PathBuf {
        self.config_dir.join("accounts.json")
    }

    fn persist(accounts: &[Account], path: &PathBuf) -> Result<()> {
        let data = serde_json::to_string_pretty(&AccountsFile {
            accounts: accounts.to_vec(),
        })?;
        // Written aside and renamed, so no reader sees half a file or one open to other users.
        let partial = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&partial);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        std::io::Write::write_all(&mut options.open(&partial)?, data.as_bytes())?;
        std::fs::rename(&partial, path)?;
        Ok(())
    }

    /// An unreadable file keeps the copy in memory.
    fn reload(accounts: &mut Vec<Account>, path: &PathBuf) {
        let stored = std::fs::read_to_string(path)
            .ok()
            .and_then(|data| serde_json::from_str::<AccountsFile>(&data).ok());
        if let Some(file) = stored {
            *accounts = file.accounts;
        }
    }

    pub async fn load_accounts(&self) -> Result<Vec<Account>> {
        let mut accounts = self.accounts.lock().await;
        Self::reload(&mut accounts, &self.accounts_path());
        Ok(accounts.clone())
    }

    pub async fn upsert_account(&self, account: Account) -> Result<()> {
        let mut accounts = self.accounts.lock().await;
        Self::reload(&mut accounts, &self.accounts_path());
        if let Some(pos) = accounts.iter().position(|a| a.id == account.id) {
            accounts[pos] = account;
        } else {
            accounts.push(account);
        }
        Self::persist(&accounts, &self.accounts_path())
    }

    /// Stores renewed tokens only if the account still holds the grant they came from: it may have
    /// been signed in again, with other access, while the request was in flight. When a parallel call
    /// renewed the same access first, its tokens stay and the caller goes on with its own.
    pub async fn save_refreshed(&self, used_grant: Option<&str>, account: &Account) -> Result<()> {
        let mut accounts = self.accounts.lock().await;
        Self::reload(&mut accounts, &self.accounts_path());
        let current = accounts
            .iter_mut()
            .find(|a| {
                a.id == account.id
                    && a.read_only == account.read_only
                    && a.tenant == account.tenant
                    && a.client_id == account.client_id
                    && a.email == account.email
            })
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "account '{}' changed during token refresh; try again",
                    account.id
                )
            })?;
        if current.refresh_token.as_deref() != used_grant {
            return Ok(());
        }
        *current = account.clone();
        Self::persist(&accounts, &self.accounts_path())
    }

    pub async fn get_account(&self, account_id: &str) -> Result<Option<Account>> {
        let accounts = self.load_accounts().await?;
        Ok(accounts.into_iter().find(|a| a.id == account_id))
    }

    pub async fn remove_account(&self, account_id: &str) -> Result<bool> {
        let mut accounts = self.accounts.lock().await;
        Self::reload(&mut accounts, &self.accounts_path());
        let before = accounts.len();
        accounts.retain(|a| a.id != account_id);
        if accounts.len() < before {
            Self::persist(&accounts, &self.accounts_path())?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}
