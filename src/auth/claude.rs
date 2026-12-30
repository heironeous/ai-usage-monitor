use crate::auth::PkcePair;
use crate::config::{self, OAuthTokenRecord};
use crate::models::AuthSource;
use crate::net::{self, MAX_API_BODY_BYTES};
use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;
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
    #[serde(rename = "subscriptionType")]
    subscription_type: Option<String>,
    #[serde(rename = "rateLimitTier")]
    rate_limit_tier: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ClaudeCliOAuth {
    #[serde(rename = "accessToken")]
    access_token: String,
    #[serde(rename = "refreshToken")]
    refresh_token: Option<String>,
    #[serde(rename = "expiresAt")]
    expires_at: Option<i64>,
    #[serde(rename = "subscriptionType")]
    subscription_type: Option<String>,
    #[serde(rename = "rateLimitTier")]
    rate_limit_tier: Option<String>,
}

/// Format Claude's `subscriptionType` and `rateLimitTier` into a concise HUD plan label.
pub fn format_claude_tier(
    subscription_type: Option<&str>,
    rate_limit_tier: Option<&str>,
) -> Option<String> {
    if let Some(tier) = rate_limit_tier.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = tier.to_lowercase();
        if lower.contains("20x") {
            return Some("Max 20x".to_string());
        }
        if lower.contains("5x") {
            return Some("Max 5x".to_string());
        }
        if lower.contains("ultra") {
            return Some("Ultra".to_string());
        }
        if lower.contains("max") {
            return Some("Max".to_string());
        }
        if lower.contains("enterprise") {
            return Some("Enterprise".to_string());
        }
        if lower.contains("team") {
            return Some("Team".to_string());
        }
        if lower.contains("pro") {
            return Some("Pro".to_string());
        }
    }

    if let Some(sub) = subscription_type.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = sub.to_lowercase();
        return Some(match lower.as_str() {
            "pro" | "claude_pro" => "Pro".to_string(),
            "max" | "claude_max" => "Max".to_string(),
            "ultra" => "Ultra".to_string(),
            "team" | "claude_team" => "Team".to_string(),
            "enterprise" | "claude_enterprise" => "Enterprise".to_string(),
            "free" => "Free".to_string(),
            _ => {
                let mut chars = sub.chars();
                let c = chars.next()?;
                c.to_uppercase().collect::<String>() + chars.as_str()
            }
        });
    }

    None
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

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    exists: bool,
    mtime_ns: u128,
    len: u64,
}

fn file_stamp(path: &std::path::Path) -> FileStamp {
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => {
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            FileStamp {
                exists: true,
                mtime_ns,
                len: meta.len(),
            }
        }
        _ => FileStamp {
            exists: false,
            mtime_ns: 0,
            len: 0,
        },
    }
}

struct CachedClaudeCreds {
    stamps: Vec<FileStamp>,
    creds: Vec<ClaudeCredentials>,
}

/// Discover all available Claude credentials (app-saved Browser OAuth + local Claude Code CLI),
/// ordered so the freshest non-expired token is always tried first.
/// Uses file `(mtime, len)` stamps so unchanged credential files aren't re-read/re-parsed every poll.
pub fn discover_all_credentials() -> Vec<ClaudeCredentials> {
    static CACHE: OnceLock<Mutex<Option<CachedClaudeCreds>>> = OnceLock::new();
    let stored_path = config::credentials_file_path();
    let cli_paths = cli_credential_paths();

    let mut stamps = Vec::with_capacity(1 + cli_paths.len());
    stamps.push(file_stamp(&stored_path));
    for p in &cli_paths {
        stamps.push(file_stamp(p));
    }

    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.as_ref()
        && hit.stamps == stamps
    {
        return hit.creds.clone();
    }

    let mut candidates = Vec::new();

    // 1. App-stored OAuth token (from browser login, manual token, or previous refresh)
    if stamps[0].exists {
        let stored = config::load_stored_credentials();
        if let Some(record) = stored.claude
            && !record.access_token.trim().is_empty()
        {
            candidates.push(ClaudeCredentials {
                record,
                source: AuthSource::BrowserOAuth,
            });
        }
    }

    // 2. Local Claude Code CLI credentials
    for (idx, path) in cli_paths.into_iter().enumerate() {
        if !stamps[idx + 1].exists {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(parsed) = serde_json::from_str::<ClaudeCliFile>(&raw) {
                let record = if let Some(oauth) = parsed.claude_ai_oauth {
                    if oauth.access_token.trim().is_empty() {
                        None
                    } else {
                        let plan_label = format_claude_tier(
                            oauth
                                .subscription_type
                                .as_deref()
                                .or(parsed.subscription_type.as_deref()),
                            oauth
                                .rate_limit_tier
                                .as_deref()
                                .or(parsed.rate_limit_tier.as_deref()),
                        );
                        Some(OAuthTokenRecord {
                            access_token: oauth.access_token,
                            refresh_token: oauth.refresh_token,
                            expires_at_ms: oauth.expires_at,
                            account_id: None,
                            account_label: None,
                            plan_label,
                        })
                    }
                } else if let Some(token) = parsed.access_token {
                    if token.trim().is_empty() {
                        None
                    } else {
                        let plan_label = format_claude_tier(
                            parsed.subscription_type.as_deref(),
                            parsed.rate_limit_tier.as_deref(),
                        );
                        Some(OAuthTokenRecord {
                            access_token: token,
                            refresh_token: parsed.refresh_token,
                            expires_at_ms: parsed.expires_at,
                            account_id: None,
                            account_label: None,
                            plan_label,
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

    if let Ok(mut guard) = cache.lock() {
        *guard = Some(CachedClaudeCreds {
            stamps,
            creds: candidates.clone(),
        });
    }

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

    let body_bytes = serde_json::to_vec(&body).context("encode Claude token exchange payload")?;
    let resp = client
        .post(CLAUDE_TOKEN_URL)
        .header("Content-Type", "application/json")
        .body(body_bytes)
        .send()
        .await
        .context("POST Claude OAuth token exchange")?;

    let status = resp.status();
    if !status.is_success() {
        let text = net::read_response_text(resp, MAX_API_BODY_BYTES)
            .await
            .unwrap_or_default();
        return Err(anyhow!("Claude token exchange failed ({status}): {text}"));
    }

    let resp_bytes = net::read_response_bytes(resp, MAX_API_BODY_BYTES)
        .await
        .context("read Claude token response")?;
    let token: TokenResponse =
        serde_json::from_slice(&resp_bytes).context("decode Claude token JSON")?;
    let expires_at_ms = token
        .expires_in
        .map(|secs| chrono::Utc::now().timestamp_millis() + secs * 1000);

    let record = OAuthTokenRecord {
        access_token: token.access_token,
        refresh_token: token.refresh_token,
        expires_at_ms,
        account_id: None,
        account_label: None,
        plan_label: None,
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

    let body_bytes = serde_json::to_vec(&body).context("encode Claude token refresh payload")?;
    let resp = client
        .post(CLAUDE_TOKEN_URL)
        .header("Content-Type", "application/json")
        .body(body_bytes)
        .send()
        .await
        .context("POST Claude OAuth token refresh")?;

    let status = resp.status();
    if !status.is_success() {
        let text = net::read_response_text(resp, MAX_API_BODY_BYTES)
            .await
            .unwrap_or_default();
        return Err(anyhow!("Claude token refresh failed ({status}): {text}"));
    }

    let resp_bytes = net::read_response_bytes(resp, MAX_API_BODY_BYTES)
        .await
        .context("read refreshed Claude token response")?;
    let token: TokenResponse =
        serde_json::from_slice(&resp_bytes).context("decode refreshed Claude token")?;
    let expires_at_ms = token
        .expires_in
        .map(|secs| chrono::Utc::now().timestamp_millis() + secs * 1000);

    let updated = OAuthTokenRecord {
        access_token: token.access_token,
        refresh_token: token.refresh_token.or_else(|| current.refresh_token.clone()),
        expires_at_ms,
        account_id: current.account_id.clone(),
        account_label: current.account_label.clone(),
        plan_label: current.plan_label.clone(),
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
        plan_label: None,
    });
    config::save_stored_credentials(&stored)
}

/// Clear app-saved Claude credentials.
pub fn clear_stored_credentials() -> Result<()> {
    let mut stored = config::load_stored_credentials();
    stored.claude = None;
    config::save_stored_credentials(&stored)
}

#[cfg(test)]
mod tests {
    use super::format_claude_tier;

    #[test]
    fn formats_claude_subscription_and_rate_limit_tiers() {
        assert_eq!(
            format_claude_tier(Some("max"), Some("default_claude_max_20x")).as_deref(),
            Some("Max 20x")
        );
        assert_eq!(
            format_claude_tier(Some("max"), Some("default_claude_max_5x")).as_deref(),
            Some("Max 5x")
        );
        assert_eq!(
            format_claude_tier(Some("pro"), Some("default_claude_ai")).as_deref(),
            Some("Pro")
        );
        assert_eq!(format_claude_tier(None, None), None);
    }
}
