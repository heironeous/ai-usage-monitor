use crate::auth::claude as claude_auth;
use crate::models::{
    AuthSource, CreditsInfo, ProviderId, ProviderSnapshot, ProviderStatus, UsageBucket, WindowKind,
};
use crate::net::{self, MAX_API_BODY_BYTES};
use crate::providers::truncate;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CLAUDE_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
const CLAUDE_BETA_HEADER: &str = "oauth-2025-04-20";
const CLAUDE_USER_AGENT: &str = "claude-code/2.1.0";

#[derive(Debug, Clone, Default)]
struct CachedClaudeProfile {
    plan_name: Option<String>,
    account_label: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ClaudeProfileResponse {
    email: Option<String>,
    subscription_type: Option<String>,
    rate_limit_tier: Option<String>,
    account: Option<ClaudeProfileAccount>,
    organization: Option<ClaudeProfileOrg>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ClaudeProfileAccount {
    email: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ClaudeProfileOrg {
    organization_type: Option<String>,
    rate_limit_tier: Option<String>,
    subscription_type: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ClaudeUsageResponse {
    one_hour: Option<ClaudeWindow>,
    five_hour: Option<ClaudeWindow>,
    seven_day: Option<ClaudeWindow>,
    seven_day_opus: Option<ClaudeWindow>,
    seven_day_sonnet: Option<ClaudeWindow>,
    seven_day_oauth_apps: Option<ClaudeWindow>,
    extra_usage: Option<ClaudeExtraUsage>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ClaudeWindow {
    utilization: Option<f64>,
    resets_at: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ClaudeExtraUsage {
    is_enabled: Option<bool>,
    monthly_limit: Option<f64>,
    used_credits: Option<f64>,
    utilization: Option<f64>,
}

pub async fn fetch(client: &Client) -> ProviderSnapshot {
    let candidates = claude_auth::discover_all_credentials();
    if candidates.is_empty() {
        return ProviderSnapshot::auth_required(ProviderId::Claude, "No Claude Code CLI session found. Click Sign In to authenticate via browser.");
    }

    let mut last_auth_failure: Option<ProviderSnapshot> = None;

    for mut creds in candidates {
        // Proactively refresh if token is expired or expiring within 2 minutes.
        if creds.record.is_expired_soon() && creds.record.refresh_token.is_some()
            && let Ok(refreshed) = claude_auth::refresh_access_token(client, &creds.record).await {
                creds.record = refreshed;
            }

        let mut resp = match send_usage_request(client, &creds.record.access_token).await {
            Ok(r) => r,
            Err(err) => {
                return error_snapshot(creds.source, format!("Claude request failed: {err}"));
            }
        };

        // Retry once after token refresh on 401/403.
        if matches!(resp.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
            && creds.record.refresh_token.is_some()
            && let Ok(refreshed) = claude_auth::refresh_access_token(client, &creds.record).await {
                creds.record = refreshed;
                match send_usage_request(client, &creds.record.access_token).await {
                    Ok(r) => resp = r,
                    Err(err) => {
                        return error_snapshot(
                            creds.source,
                            format!("Claude retry failed: {err}"),
                        );
                    }
                }
            }

        let status = resp.status();
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            let body = net::read_response_text(resp, MAX_API_BODY_BYTES)
                .await
                .unwrap_or_default();
            let detail = extract_anthropic_error(&body);
            log::warn!(
                "Claude usage endpoint rejected credentials (source={:?}, status={status}, detail={detail})",
                creds.source
            );
            let msg = if detail.is_empty() {
                format!("Claude authorization rejected ({status}). Please sign in again.")
            } else {
                format!("Claude auth error ({status}): {detail}")
            };
            last_auth_failure = Some(ProviderSnapshot::auth_rejected(ProviderId::Claude, creds.source, msg));
            // Try the next credential candidate (e.g. CLI vs Browser OAuth) before giving up.
            continue;
        }

        if status == StatusCode::TOO_MANY_REQUESTS {
            let backoff_secs = net::parse_retry_after_secs(resp.headers(), 30, 900).unwrap_or(300);
            let body = net::read_response_text(resp, MAX_API_BODY_BYTES)
                .await
                .unwrap_or_default();
            let detail = extract_anthropic_error(&body);
            log::warn!("Claude usage endpoint returned HTTP 429 (retry_after={backoff_secs}s, detail={detail})");
            let mut snap = error_snapshot(
                creds.source,
                format!(
                    "Claude rate-limited (HTTP 429) — backing off for {}m.",
                    (backoff_secs / 60).max(1)
                ),
            );
            snap.backoff_until = Some(Utc::now() + ChronoDuration::seconds(backoff_secs as i64));
            return snap;
        }

        if !status.is_success() {
            let body = net::read_response_text(resp, MAX_API_BODY_BYTES)
                .await
                .unwrap_or_default();
            let detail = extract_anthropic_error(&body);
            return error_snapshot(
                creds.source,
                format!("Claude API error ({status}): {detail}"),
            );
        }

        let body = match net::read_response_bytes(resp, MAX_API_BODY_BYTES).await {
            Ok(b) => b,
            Err(err) => {
                return error_snapshot(creds.source, format!("Read Claude body failed: {err}"));
            }
        };

        let mut plan_name = creds.record.plan_label.clone();
        let mut account_label = creds.record.account_label.clone();
        if plan_name.is_none() || account_label.is_none() {
            let profile = fetch_profile_cached(client, &creds.record.access_token).await;
            if plan_name.is_none() {
                plan_name = profile.plan_name;
            }
            if account_label.is_none() {
                account_label = profile.account_label;
            }
        }

        return match parse_claude_usage_bytes(&body, creds.source.clone(), plan_name, account_label)
        {
            Ok(snap) => snap,
            Err(err) => error_snapshot(creds.source, err),
        };
    }

    last_auth_failure.unwrap_or_else(|| ProviderSnapshot::auth_required(ProviderId::Claude, "Claude session expired or unauthorized. Please sign in again via browser."))
}

fn token_cache_key(token: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(token.as_bytes());
    h.finalize().into()
}

/// Fetch `/api/oauth/profile` at most once per access token (caching both hits and failures)
/// so we can display the real tier/email without adding polling pressure to Anthropic.
async fn fetch_profile_cached(client: &Client, access_token: &str) -> CachedClaudeProfile {
    static CACHE: OnceLock<Mutex<HashMap<[u8; 32], CachedClaudeProfile>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = token_cache_key(access_token);

    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(&key)
    {
        return hit.clone();
    }

    let profile = match client
        .get(CLAUDE_PROFILE_URL)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("anthropic-beta", CLAUDE_BETA_HEADER)
        .header("User-Agent", CLAUDE_USER_AGENT)
        .header("Accept", "application/json")
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => net::read_response_bytes(resp, MAX_API_BODY_BYTES)
            .await
            .ok()
            .map(|b| parse_claude_profile_bytes(&b))
            .unwrap_or_default(),
        _ => CachedClaudeProfile::default(),
    };

    if let Ok(mut guard) = cache.lock() {
        if guard.len() > 8 {
            guard.clear();
        }
        guard.insert(key, profile.clone());
    }
    profile
}

fn parse_claude_profile_bytes(raw: &[u8]) -> CachedClaudeProfile {
    let Ok(parsed) = serde_json::from_slice::<ClaudeProfileResponse>(raw) else {
        return CachedClaudeProfile::default();
    };
    let account_label = parsed
        .account
        .and_then(|a| a.email)
        .or(parsed.email)
        .filter(|s| !s.trim().is_empty());
    let org = parsed.organization.unwrap_or_default();
    let plan_name = claude_auth::format_claude_tier(
        org.subscription_type
            .as_deref()
            .or(parsed.subscription_type.as_deref())
            .or(org.organization_type.as_deref()),
        org.rate_limit_tier
            .as_deref()
            .or(parsed.rate_limit_tier.as_deref()),
    );
    CachedClaudeProfile {
        plan_name,
        account_label,
    }
}

#[cfg(test)]
fn parse_claude_profile_json(raw: &str) -> CachedClaudeProfile {
    parse_claude_profile_bytes(raw.as_bytes())
}

async fn send_usage_request(
    client: &Client,
    access_token: &str,
) -> Result<reqwest::Response, reqwest::Error> {
    client
        .get(CLAUDE_USAGE_URL)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("anthropic-beta", CLAUDE_BETA_HEADER)
        .header("User-Agent", CLAUDE_USER_AGENT)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .send()
        .await
}

fn extract_anthropic_error(body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            return truncate(msg, 180).to_string();
        }
        if let Some(msg) = val.get("message").and_then(|m| m.as_str()) {
            return truncate(msg, 180).to_string();
        }
    }
    truncate(body.trim(), 160).to_string()
}

pub fn parse_claude_usage_bytes(
    raw: &[u8],
    source: AuthSource,
    plan_name: Option<String>,
    account_label: Option<String>,
) -> Result<ProviderSnapshot, String> {
    let data: ClaudeUsageResponse = serde_json::from_slice(raw)
        .map_err(|e| format!("Failed to parse Claude usage JSON: {e}"))?;

    let mut buckets = Vec::new();
    let push_window = |buckets: &mut Vec<UsageBucket>,
                       label: &str,
                       group: Option<&str>,
                       kind: WindowKind,
                       w: Option<ClaudeWindow>| {
        if let Some(win) = w
            && let Some(utilization) = win.utilization {
                let resets_at = win
                    .resets_at
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&Utc));
                buckets.push(UsageBucket::from_used_percent(
                    label,
                    group.map(ToString::to_string),
                    kind,
                    utilization,
                    resets_at,
                ));
            }
    };

    push_window(
        &mut buckets,
        "Hourly",
        Some("All Models"),
        WindowKind::Hourly,
        data.one_hour,
    );
    push_window(
        &mut buckets,
        "5-Hour Session",
        Some("All Models"),
        WindowKind::FiveHour,
        data.five_hour,
    );
    push_window(
        &mut buckets,
        "Weekly All Models",
        Some("All Models"),
        WindowKind::Weekly,
        data.seven_day,
    );
    push_window(
        &mut buckets,
        "Weekly Sonnet",
        Some("Sonnet"),
        WindowKind::Weekly,
        data.seven_day_sonnet,
    );
    push_window(
        &mut buckets,
        "Weekly Opus",
        Some("Opus"),
        WindowKind::Weekly,
        data.seven_day_opus,
    );
    push_window(
        &mut buckets,
        "Weekly OAuth Apps",
        Some("Apps"),
        WindowKind::Weekly,
        data.seven_day_oauth_apps,
    );

    let credits = data.extra_usage.and_then(|ex| {
        if ex.is_enabled == Some(true) {
            let detail = match (ex.used_credits, ex.monthly_limit) {
                (Some(used), Some(limit)) => {
                    format!("${:.2} / ${:.2} used", used / 100.0, limit / 100.0)
                }
                (Some(used), None) => format!("${:.2} used", used / 100.0),
                _ => ex
                    .utilization
                    .map(|u| format!("{:.0}% used", u))
                    .unwrap_or_else(|| "Enabled".to_string()),
            };
            let used_percent = ex.utilization.or_else(|| {
                match (ex.used_credits, ex.monthly_limit) {
                    (Some(u), Some(l)) if l > 0.0 => Some((u / l * 100.0).clamp(0.0, 100.0)),
                    _ => None,
                }
            });
            let is_overage = ex.used_credits.is_some_and(|u| u > 0.0)
                || used_percent.is_some_and(|p| p > 0.0);
            Some(CreditsInfo {
                label: "Extra Usage".to_string(),
                detail,
                used_percent,
                is_overage,
            })
        } else {
            None
        }
    });

    Ok(ProviderSnapshot {
        provider: ProviderId::Claude,
        status: ProviderStatus::Connected,
        auth_source: Some(source),
        plan_name: plan_name.or_else(|| Some("Subscription".to_string())),
        account_label,
        buckets,
        credits,
        is_throttled: false,
        reset_credits: None,
        poll_latency_ms: None,
        backoff_until: None,
        last_updated: Some(Utc::now()),
        last_error: None,
    })
}

#[cfg(test)]
pub fn parse_claude_usage_json(
    raw: &str,
    source: AuthSource,
    plan_name: Option<String>,
    account_label: Option<String>,
) -> Result<ProviderSnapshot, String> {
    parse_claude_usage_bytes(raw.as_bytes(), source, plan_name, account_label)
}

fn error_snapshot(source: AuthSource, msg: String) -> ProviderSnapshot {
    ProviderSnapshot::error(ProviderId::Claude, Some(source), msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_oauth_usage_response() {
        let sample = r#"{
          "five_hour": {
            "utilization": 33.0,
            "resets_at": "2026-12-22T15:00:00.528743+00:00"
          },
          "seven_day": {
            "utilization": 13.0,
            "resets_at": "2026-12-28T00:59:59.951713+00:00"
          },
          "seven_day_opus": {
            "utilization": null,
            "resets_at": null
          },
          "seven_day_sonnet": {
            "utilization": 1.0,
            "resets_at": "2026-12-27T03:00:00.951719+00:00"
          },
          "extra_usage": {
            "is_enabled": false,
            "monthly_limit": null,
            "used_credits": null,
            "utilization": null
          }
        }"#;

        let snap = parse_claude_usage_json(
            sample,
            AuthSource::BrowserOAuth,
            Some("Max 5x".to_string()),
            Some("dev@example.com".to_string()),
        )
        .unwrap();
        assert_eq!(snap.status, ProviderStatus::Connected);
        assert_eq!(snap.plan_name.as_deref(), Some("Max 5x"));
        assert_eq!(snap.account_label.as_deref(), Some("dev@example.com"));
        assert_eq!(snap.buckets.len(), 3);
        assert!((snap.buckets[0].remaining_percent - 67.0).abs() < 0.01);
        assert_eq!(snap.buckets[0].window, WindowKind::FiveHour);
        assert!((snap.buckets[1].remaining_percent - 87.0).abs() < 0.01);
        assert_eq!(snap.buckets[1].window, WindowKind::Weekly);
        assert!(snap.credits.is_none());
    }

    #[test]
    fn marks_active_extra_usage_as_overage_and_parses_profile() {
        let sample = r#"{
          "five_hour": { "utilization": 100.0, "resets_at": "2026-12-22T15:00:00+00:00" },
          "extra_usage": {
            "is_enabled": true,
            "monthly_limit": 5000,
            "used_credits": 1250,
            "utilization": 25.0
          }
        }"#;
        let snap = parse_claude_usage_json(sample, AuthSource::BrowserOAuth, None, None).unwrap();
        let credits = snap.credits.expect("extra usage should be present");
        assert!(credits.is_overage);
        assert_eq!(credits.used_percent, Some(25.0));
        assert_eq!(credits.detail, "$12.50 / $50.00 used");

        let prof = parse_claude_profile_json(
            r#"{"account":{"email":"ada@example.com"},"organization":{"rate_limit_tier":"default_claude_max_20x"}}"#,
        );
        assert_eq!(prof.account_label.as_deref(), Some("ada@example.com"));
        assert_eq!(prof.plan_name.as_deref(), Some("Max 20x"));
    }

    #[test]
    fn extracts_anthropic_error_message() {
        let body = r#"{"type":"error","error":{"type":"permission_error","message":"OAuth token does not meet scope requirement user:profile"}}"#;
        assert_eq!(
            extract_anthropic_error(body),
            "OAuth token does not meet scope requirement user:profile"
        );
    }
}
