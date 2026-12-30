use crate::auth::{extract_openai_jwt_info, PkcePair};
use crate::config::{self, OAuthTokenRecord};
use crate::models::AuthSource;
use crate::net::{self, MAX_API_BODY_BYTES};
use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

pub const OPENAI_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const OPENAI_AUTHORIZE_URL: &str = "https://auth.openai.com/oauth/authorize";
pub const OPENAI_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
pub const OPENAI_CALLBACK_PORT: u16 = 1455;
pub const OPENAI_REDIRECT_URI: &str = "http://localhost:1455/auth/callback";
pub const OPENAI_SCOPES: &str = "openid profile email offline_access";

#[derive(Debug, Clone)]
pub struct ChatGptCredentials {
    pub record: OAuthTokenRecord,
    pub source: AuthSource,
}

#[derive(Debug, Deserialize)]
struct CodexAuthFile {
    tokens: Option<CodexTokens>,
    access_token: Option<String>,
    refresh_token: Option<String>,
    id_token: Option<String>,
    account_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CodexTokens {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    account_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenAiTokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_in: Option<i64>,
}

/// Candidate paths where OpenAI Codex CLI stores its OAuth session file.
fn cli_credential_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(codex_home) = std::env::var("CODEX_HOME") {
        paths.push(PathBuf::from(codex_home).join("auth.json"));
    }
    if let Some(home) = config::home_dir() {
        paths.push(home.join(".codex").join("auth.json"));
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

struct CachedChatGptCreds {
    stamps: Vec<FileStamp>,
    creds: Vec<ChatGptCredentials>,
}

/// Discover all available ChatGPT credentials (app-saved Browser OAuth + local Codex CLI),
/// trying non-expired / freshest credentials first.
/// Uses file `(mtime, len)` stamps so unchanged credential files aren't re-read/re-parsed every poll.
pub fn discover_all_credentials() -> Vec<ChatGptCredentials> {
    static CACHE: OnceLock<Mutex<Option<CachedChatGptCreds>>> = OnceLock::new();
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

    if stamps[0].exists {
        let stored = config::load_stored_credentials();
        if let Some(record) = stored.chatgpt
            && !record.access_token.trim().is_empty()
        {
            candidates.push(ChatGptCredentials {
                record,
                source: AuthSource::BrowserOAuth,
            });
        }
    }

    for (idx, path) in cli_paths.into_iter().enumerate() {
        if !stamps[idx + 1].exists {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(parsed) = serde_json::from_str::<CodexAuthFile>(&raw) {
                let (access_token, refresh_token, id_token, explicit_account_id) =
                    if let Some(tokens) = parsed.tokens {
                        (
                            tokens.access_token,
                            tokens.refresh_token,
                            tokens.id_token,
                            tokens.account_id,
                        )
                    } else if let Some(access) = parsed.access_token {
                        (
                            access,
                            parsed.refresh_token,
                            parsed.id_token,
                            parsed.account_id,
                        )
                    } else {
                        continue;
                    };

                if access_token.trim().is_empty() {
                    continue;
                }

                if candidates
                    .iter()
                    .any(|c| c.record.access_token == access_token)
                {
                    continue;
                }

                let jwt_source = id_token.as_deref().unwrap_or(&access_token);
                let (jwt_acct, jwt_email) = extract_openai_jwt_info(jwt_source);
                let account_id = explicit_account_id.or(jwt_acct);

                candidates.push(ChatGptCredentials {
                    record: OAuthTokenRecord {
                        access_token,
                        refresh_token,
                        expires_at_ms: None,
                        account_id,
                        account_label: jwt_email,
                        plan_label: None,
                    },
                    source: AuthSource::CliSession(path.display().to_string()),
                });
            }
    }

    candidates.sort_by(|a, b| {
        let a_valid = !a.record.is_expired_soon();
        let b_valid = !b.record.is_expired_soon();
        b_valid.cmp(&a_valid).then_with(|| {
            b.record
                .expires_at_ms
                .unwrap_or(0)
                .cmp(&a.record.expires_at_ms.unwrap_or(0))
        })
    });

    if let Ok(mut guard) = cache.lock() {
        *guard = Some(CachedChatGptCreds {
            stamps,
            creds: candidates.clone(),
        });
    }

    candidates
}

/// Run the full browser OAuth 2.0 + PKCE login for ChatGPT using a temporary localhost:1455
/// callback server, exchange the code for tokens, and persist them locally.
pub async fn run_browser_oauth(client: &Client) -> Result<OAuthTokenRecord> {
    let listener = TcpListener::bind(("127.0.0.1", OPENAI_CALLBACK_PORT))
        .await
        .with_context(|| {
            format!(
                "Could not bind localhost:{OPENAI_CALLBACK_PORT} for ChatGPT OAuth callback (is another login running?)"
            )
        })?;

    let pkce = PkcePair::generate();
    let mut url = Url::parse(OPENAI_AUTHORIZE_URL).context("parse OpenAI authorize URL")?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", OPENAI_CLIENT_ID)
        .append_pair("redirect_uri", OPENAI_REDIRECT_URI)
        .append_pair("scope", OPENAI_SCOPES)
        .append_pair("code_challenge", &pkce.challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("id_token_add_organizations", "true")
        .append_pair("codex_cli_simplified_flow", "true")
        .append_pair("state", &pkce.state);

    crate::auth::open_browser(url.as_str())?;

    // Wait up to 5 minutes for the browser redirect to localhost:1455/auth/callback.
    let code = tokio::time::timeout(
        Duration::from_secs(300),
        wait_for_callback(&listener, &pkce.state),
    )
    .await
    .map_err(|_| anyhow!("Timed out waiting for ChatGPT sign-in in browser"))??;

    // Exchange authorization code for OAuth tokens
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", OPENAI_CLIENT_ID),
        ("code", code.as_str()),
        ("code_verifier", pkce.verifier.as_str()),
        ("redirect_uri", OPENAI_REDIRECT_URI),
    ];

    let resp = client
        .post(OPENAI_TOKEN_URL)
        .form(&form)
        .send()
        .await
        .context("POST OpenAI OAuth token exchange")?;

    let status = resp.status();
    if !status.is_success() {
        let text = net::read_response_text(resp, MAX_API_BODY_BYTES)
            .await
            .unwrap_or_default();
        return Err(anyhow!("ChatGPT token exchange failed ({status}): {text}"));
    }

    let resp_bytes = net::read_response_bytes(resp, MAX_API_BODY_BYTES)
        .await
        .context("read OpenAI token response")?;
    let token: OpenAiTokenResponse =
        serde_json::from_slice(&resp_bytes).context("decode OpenAI token JSON")?;
    let jwt_source = token.id_token.as_deref().unwrap_or(&token.access_token);
    let (account_id, email) = extract_openai_jwt_info(jwt_source);
    let expires_at_ms = token
        .expires_in
        .map(|secs| chrono::Utc::now().timestamp_millis() + secs * 1000);

    let record = OAuthTokenRecord {
        access_token: token.access_token,
        refresh_token: token.refresh_token,
        expires_at_ms,
        account_id,
        account_label: email,
        plan_label: None,
    };

    let mut stored = config::load_stored_credentials();
    stored.chatgpt = Some(record.clone());
    config::save_stored_credentials(&stored)?;
    Ok(record)
}

async fn wait_for_callback(listener: &TcpListener, expected_state: &str) -> Result<String> {
    loop {
        let (mut stream, _) = listener.accept().await.context("accept callback socket")?;
        let mut buf = [0u8; 4096];
        // Browsers open speculative connections that never send a request; don't let one block
        // (or fail) the real callback.
        let n = match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => n,
            _ => continue,
        };
        let req_text = String::from_utf8_lossy(&buf[..n]);
        let first_line = req_text.lines().next().unwrap_or_default();
        let path = first_line.split_whitespace().nth(1).unwrap_or("/");

        if !path.starts_with("/auth/callback") {
            let not_found = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(not_found.as_bytes()).await;
            continue;
        }

        let parsed = Url::parse(&format!("http://localhost{path}"))
            .context("parse OAuth callback query")?;
        let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();

        if let Some(err) = params.get("error") {
            let err_html = err.replace('&', "&amp;").replace('<', "&lt;");
            let html = format!(
                "<html><body style='font-family:sans-serif;padding:32px;background:#111;color:#eee'>\
                 <h2>ChatGPT Sign-In Cancelled</h2><p>Error: {err_html}</p></body></html>"
            );
            let resp = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            return Err(anyhow!("ChatGPT OAuth returned error: {err}"));
        }

        let state = params.get("state").map(String::as_str).unwrap_or_default();
        if state != expected_state {
            let html = "<html><body style='font-family:sans-serif;padding:32px;background:#111;color:#eee'>\
                        <h2>State Mismatch</h2><p>Please retry sign-in from AI Usage Monitor.</p></body></html>";
            let resp = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            return Err(anyhow!("OAuth state mismatch"));
        }

        let Some(code) = params.get("code").cloned() else {
            return Err(anyhow!("Missing authorization code in callback"));
        };

        let html = "<html><body style='font-family:sans-serif;padding:36px;background:#0f172a;color:#e2e8f0;text-align:center'>\
                    <h2 style='color:#38bdf8'>ChatGPT Connected!</h2>\
                    <p>You can close this browser tab and return to AI Usage Monitor.</p></body></html>";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            html.len(),
            html
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        return Ok(code);
    }
}

/// Refresh an expired ChatGPT OAuth access token using its refresh token.
pub async fn refresh_access_token(
    client: &Client,
    current: &OAuthTokenRecord,
) -> Result<OAuthTokenRecord> {
    let refresh_token = current
        .refresh_token
        .as_deref()
        .ok_or_else(|| anyhow!("No refresh token available for ChatGPT"))?;

    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", OPENAI_CLIENT_ID),
        ("refresh_token", refresh_token),
    ];

    let resp = client
        .post(OPENAI_TOKEN_URL)
        .form(&form)
        .send()
        .await
        .context("POST OpenAI OAuth token refresh")?;

    let status = resp.status();
    if !status.is_success() {
        let text = net::read_response_text(resp, MAX_API_BODY_BYTES)
            .await
            .unwrap_or_default();
        return Err(anyhow!("ChatGPT token refresh failed ({status}): {text}"));
    }

    let resp_bytes = net::read_response_bytes(resp, MAX_API_BODY_BYTES)
        .await
        .context("read refreshed OpenAI token response")?;
    let token: OpenAiTokenResponse =
        serde_json::from_slice(&resp_bytes).context("decode refreshed OpenAI token")?;
    let jwt_source = token.id_token.as_deref().unwrap_or(&token.access_token);
    let (jwt_acct, jwt_email) = extract_openai_jwt_info(jwt_source);
    let expires_at_ms = token
        .expires_in
        .map(|secs| chrono::Utc::now().timestamp_millis() + secs * 1000);

    let updated = OAuthTokenRecord {
        access_token: token.access_token,
        refresh_token: token.refresh_token.or_else(|| current.refresh_token.clone()),
        expires_at_ms,
        account_id: jwt_acct.or_else(|| current.account_id.clone()),
        account_label: jwt_email.or_else(|| current.account_label.clone()),
        plan_label: current.plan_label.clone(),
    };

    let mut stored = config::load_stored_credentials();
    stored.chatgpt = Some(updated.clone());
    let _ = config::save_stored_credentials(&stored);
    Ok(updated)
}

/// Save a manually pasted ChatGPT access token (optionally with account ID).
pub fn save_manual_token(token: &str, account_id: Option<&str>) -> Result<()> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("Token cannot be empty"));
    }
    let (jwt_acct, jwt_email) = extract_openai_jwt_info(trimmed);
    let resolved_acct = account_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or(jwt_acct);

    let mut stored = config::load_stored_credentials();
    stored.chatgpt = Some(OAuthTokenRecord {
        access_token: trimmed.to_string(),
        refresh_token: None,
        expires_at_ms: None,
        account_id: resolved_acct,
        account_label: jwt_email,
        plan_label: None,
    });
    config::save_stored_credentials(&stored)
}

/// Clear app-saved ChatGPT credentials.
pub fn clear_stored_credentials() -> Result<()> {
    let mut stored = config::load_stored_credentials();
    stored.chatgpt = None;
    config::save_stored_credentials(&stored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpStream;

    #[tokio::test]
    async fn callback_survives_idle_browser_preconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _idle = TcpStream::connect(addr).await.unwrap();
        let mut real = TcpStream::connect(addr).await.unwrap();
        real.write_all(b"GET /auth/callback?code=abc&state=xyz HTTP/1.1\r\n\r\n")
            .await
            .unwrap();

        let code = tokio::time::timeout(Duration::from_secs(10), wait_for_callback(&listener, "xyz"))
            .await
            .expect("idle connection blocked the callback")
            .unwrap();
        assert_eq!(code, "abc");
    }
}
