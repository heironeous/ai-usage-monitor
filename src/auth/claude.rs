use crate::auth::PkcePair;
use crate::config::{self, OAuthTokenRecord};
use crate::models::AuthSource;
use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;
use url::Url;

pub const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub const CLAUDE_AUTHORIZE_URL: &str = "https://claude.ai/oauth/authorize";
pub const CLAUDE_REDIRECT_URI: &str = "https://console.anthropic.com/oauth/code/callback";
pub const CLAUDE_TOKEN_URL: &str = "https://console.anthropic.com/v1/oauth/token";
pub const CLAUDE_SCOPES: &str =
    "org:create_api_key user:profile user:inference user:sessions:claude_code";

#[derive(Debug, Clone)]
pub struct ClaudeCredentials {
    pub record: OAuthTokenRecord,
    pub source: AuthSource,
}

#[derive(Debug, Clone)]
pub struct ClaudePendingAuth {
    pub authorize_url: String,
    pub pkce: PkcePair,
}

#[derive(Debug, Deserialize)]
struct ClaudeCliFile {
    #[serde(rename = "claudeAiOauth")]
    claude_ai_oauth: Option<ClaudeCliOAuth>,
    #[serde(rename = "accessToken")]
    access_token: Option<String>,
    #[serde(rename = "refreshToken")]
    refresh_token: Option<String>,
    #[serde(rename = "expiresAt")]
    expires_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct ClaudeCliOAuth {
    #[serde(rename = "accessToken")]
    access_token: String,
    #[serde(rename = "refreshToken")]
    refresh_token: Option<String>,
    #[serde(rename = "expiresAt")]
    expires_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
}

/// Candidate file paths where Claude Code CLI stores OAuth credentials on Windows and Linux.
fn cli_credential_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(dir) = std::env::var("CLAUDE_CONFIG_DIR") {
        let base = PathBuf::from(dir);
        paths.push(base.join(".credentials.json"));
        paths.push(base.join("credentials.json"));
    }
    if let Some(home) = config::home_dir() {
        let claude_dir = home.join(".claude");
        paths.push(claude_dir.join(".credentials.json"));
        paths.push(claude_dir.join("credentials.json"));
    }
    paths
}

/// Discover all available Claude credentials (app-saved Browser OAuth + local Claude Code CLI),
/// ordered so the freshest non-expired token is always tried first.
pub fn discover_all_credentials() -> Vec<ClaudeCredentials> {
    let mut candidates = Vec::new();

    // 1. App-stored OAuth token (from browser login, manual token, or previous refresh)
    let stored = config::load_stored_credentials();
    if let Some(record) = stored.claude {
        if !record.access_token.trim().is_empty() {
            candidates.push(ClaudeCredentials {
                record,
                source: AuthSource::BrowserOAuth,
            });
        }
    }

    // 2. Local Claude Code CLI credentials
    for path in cli_credential_paths() {
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(parsed) = serde_json::from_str::<ClaudeCliFile>(&raw) {
                let record = if let Some(oauth) = parsed.claude_ai_oauth {
                    if oauth.access_token.trim().is_empty() {
                        None
                    } else {
                        Some(OAuthTokenRecord {
                            access_token: oauth.access_token,
                            refresh_token: oauth.refresh_token,
                            expires_at_ms: oauth.expires_at,
                            account_id: None,
                            account_label: None,
                        })
                    }
                } else if let Some(token) = parsed.access_token {
                    if token.trim().is_empty() {
                        None
                    } else {
                        Some(OAuthTokenRecord {
                            access_token: token,
                            refresh_token: parsed.refresh_token,
                            expires_at_ms: parsed.expires_at,
                            account_id: None,
                            account_label: None,
                        })
                    }
                } else {
                    None
                };

                if let Some(rec) = record {
                    // Avoid duplicate if same access token is already present
                    if !candidates
                        .iter()
                        .any(|c| c.record.access_token == rec.access_token)
                    {
                        candidates.push(ClaudeCredentials {
                            record: rec,
                            source: AuthSource::CliSession(path.display().to_string()),
                        });
                    }
                }
            }
        }
    }

    // Sort: non-expired tokens first, then higher expires_at_ms, then BrowserOAuth over stale CLI.
    candidates.sort_by(|a, b| {
        let a_valid = !a.record.is_expired_soon();
        let b_valid = !b.record.is_expired_soon();
        b_valid
            .cmp(&a_valid)
            .then_with(|| {
                b.record
                    .expires_at_ms
                    .unwrap_or(0)
                    .cmp(&a.record.expires_at_ms.unwrap_or(0))
            })
            .then_with(|| {
                let a_app = matches!(a.source, AuthSource::BrowserOAuth);
                let b_app = matches!(b.source, AuthSource::BrowserOAuth);
                b_app.cmp(&a_app)
            })
    });

    candidates
}

/// Begin browser OAuth 2.0 + PKCE login for Claude.
pub fn begin_browser_oauth() -> Result<ClaudePendingAuth> {
    let pkce = PkcePair::generate();
    let mut url = Url::parse(CLAUDE_AUTHORIZE_URL).context("parse Claude authorize URL")?;
    url.query_pairs_mut()
        .append_pair("code", "true")
        .append_pair("client_id", CLAUDE_CLIENT_ID)
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", CLAUDE_REDIRECT_URI)
        .append_pair("scope", CLAUDE_SCOPES)
        .append_pair("code_challenge", &pkce.challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &pkce.state);

    let authorize_url = url.to_string();
    crate::auth::open_browser(&authorize_url)?;
    Ok(ClaudePendingAuth {
        authorize_url,
        pkce,
    })
}

/// Complete browser OAuth login by exchanging the `code#state` (or raw `code`) copied from
/// Anthropic's callback page for an access & refresh token pair, then saving it locally.
pub async fn complete_browser_oauth(
    client: &Client,
    pending: &ClaudePendingAuth,
    pasted_code: &str,
) -> Result<OAuthTokenRecord> {
    let trimmed = pasted_code.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("Authorization code cannot be empty"));
    }

    // Anthropic's hosted callback displays `code#state`; accept either `code#state` or bare `code`.
    let (code, state) = match trimmed.split_once('#') {
        Some((c, s)) => (c.trim(), s.trim()),
        None => (trimmed, pending.pkce.state.as_str()),
    };
    if state != pending.pkce.state {
        return Err(anyhow!(
            "That code belongs to a different sign-in attempt. Please start sign-in again."
        ));
    }

    let body = serde_json::json!({
        "grant_type": "authorization_code",
        "code": code,
        "state": state,
        "client_id": CLAUDE_CLIENT_ID,
        "redirect_uri": CLAUDE_REDIRECT_URI,
        "code_verifier": pending.pkce.verifier,
    });

    let resp = client
        .post(CLAUDE_TOKEN_URL)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .context("POST Claude OAuth token exchange")?;

    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow!("Claude token exchange failed ({status}): {text}"));
    }

    let token: TokenResponse = resp.json().await.context("decode Claude token JSON")?;
    let expires_at_ms = token
        .expires_in
        .map(|secs| chrono::Utc::now().timestamp_millis() + secs * 1000);

    let record = OAuthTokenRecord {
        access_token: token.access_token,
        refresh_token: token.refresh_token,
        expires_at_ms,
        account_id: None,
        account_label: None,
    };

    let mut stored = config::load_stored_credentials();
    stored.claude = Some(record.clone());
    config::save_stored_credentials(&stored)?;
    Ok(record)
}

/// Refresh an expired Claude OAuth access token using its refresh token.
pub async fn refresh_access_token(
    client: &Client,
    current: &OAuthTokenRecord,
) -> Result<OAuthTokenRecord> {
    let refresh_token = current
        .refresh_token
        .as_deref()
        .ok_or_else(|| anyhow!("No refresh token available for Claude"))?;

    let body = serde_json::json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": CLAUDE_CLIENT_ID,
    });

    let resp = client
        .post(CLAUDE_TOKEN_URL)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .context("POST Claude OAuth token refresh")?;

    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow!("Claude token refresh failed ({status}): {text}"));
    }

    let token: TokenResponse = resp.json().await.context("decode refreshed Claude token")?;
    let expires_at_ms = token
        .expires_in
        .map(|secs| chrono::Utc::now().timestamp_millis() + secs * 1000);

    let updated = OAuthTokenRecord {
        access_token: token.access_token,
        refresh_token: token.refresh_token.or_else(|| current.refresh_token.clone()),
        expires_at_ms,
        account_id: current.account_id.clone(),
        account_label: current.account_label.clone(),
    };

    let mut stored = config::load_stored_credentials();
    stored.claude = Some(updated.clone());
    let _ = config::save_stored_credentials(&stored);

    Ok(updated)
}

/// Save a manually pasted OAuth bearer token for Claude.
pub fn save_manual_token(token: &str) -> Result<()> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("Token cannot be empty"));
    }
    let mut stored = config::load_stored_credentials();
    stored.claude = Some(OAuthTokenRecord {
        access_token: trimmed.to_string(),
        refresh_token: None,
        expires_at_ms: None,
        account_id: None,
        account_label: None,
    });
    config::save_stored_credentials(&stored)
}

/// Clear app-saved Claude credentials.
pub fn clear_stored_credentials() -> Result<()> {
    let mut stored = config::load_stored_credentials();
    stored.claude = None;
    config::save_stored_credentials(&stored)
}
