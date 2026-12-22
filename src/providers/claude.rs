use crate::auth::claude as claude_auth;
use crate::models::{
    AuthSource, CreditsInfo, ProviderId, ProviderSnapshot, ProviderStatus, UsageBucket, WindowKind,
};
use chrono::{DateTime, Utc};
use reqwest::{Client, StatusCode};
use serde::Deserialize;

const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const CLAUDE_BETA_HEADER: &str = "oauth-2025-04-20";
const CLAUDE_USER_AGENT: &str = "claude-code/2.1.0";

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
        return ProviderSnapshot {
            provider: ProviderId::Claude,
            status: ProviderStatus::AuthRequired(
                "No Claude Code CLI session found. Click Sign In to authenticate via browser."
                    .to_string(),
            ),
            auth_source: None,
            plan_name: None,
            account_label: None,
            buckets: Vec::new(),
            credits: None,
            last_updated: None,
            last_error: None,
        };
    }

    let mut last_auth_failure: Option<ProviderSnapshot> = None;

    for mut creds in candidates {
        // Proactively refresh if token is expired or expiring within 2 minutes.
        if creds.record.is_expired_soon() && creds.record.refresh_token.is_some() {
            if let Ok(refreshed) = claude_auth::refresh_access_token(client, &creds.record).await {
                creds.record = refreshed;
            }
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
        {
            if let Ok(refreshed) = claude_auth::refresh_access_token(client, &creds.record).await {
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
        }

        let status = resp.status();
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            let body = resp.text().await.unwrap_or_default();
            let detail = extract_anthropic_error(&body);
            tracing::warn!(
                source = ?creds.source,
                %status,
                %detail,
                "Claude usage endpoint rejected credentials"
            );
            let msg = if detail.is_empty() {
                format!("Claude authorization rejected ({status}). Please sign in again.")
            } else {
                format!("Claude auth error ({status}): {detail}")
            };
            last_auth_failure = Some(ProviderSnapshot {
                provider: ProviderId::Claude,
                status: ProviderStatus::AuthRequired(msg.clone()),
                auth_source: Some(creds.source),
                plan_name: None,
                account_label: None,
                buckets: Vec::new(),
                credits: None,
                last_updated: None,
                last_error: Some(msg),
            });
            // Try the next credential candidate (e.g. CLI vs Browser OAuth) before giving up.
            continue;
        }

        if status == StatusCode::TOO_MANY_REQUESTS {
            let body = resp.text().await.unwrap_or_default();
            let detail = extract_anthropic_error(&body);
            tracing::warn!(%detail, "Claude usage endpoint returned HTTP 429");
            return error_snapshot(
                creds.source,
                "Claude rate-limited (HTTP 429) — backing off for 5m.".to_string(),
            );
        }

        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let detail = extract_anthropic_error(&body);
            return error_snapshot(
                creds.source,
                format!("Claude API error ({status}): {detail}"),
            );
        }

        let body = match resp.text().await {
            Ok(b) => b,
            Err(err) => {
                return error_snapshot(creds.source, format!("Read Claude body failed: {err}"));
            }
        };

        return match parse_claude_usage_json(&body, creds.source.clone()) {
            Ok(snap) => snap,
            Err(err) => error_snapshot(creds.source, err),
        };
    }

    last_auth_failure.unwrap_or_else(|| ProviderSnapshot {
        provider: ProviderId::Claude,
        status: ProviderStatus::AuthRequired(
            "Claude session expired or unauthorized. Please sign in again via browser.".to_string(),
        ),
        auth_source: None,
        plan_name: None,
        account_label: None,
        buckets: Vec::new(),
        credits: None,
        last_updated: None,
        last_error: None,
    })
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

pub fn parse_claude_usage_json(raw: &str, source: AuthSource) -> Result<ProviderSnapshot, String> {
    let data: ClaudeUsageResponse = serde_json::from_str(raw)
        .map_err(|e| format!("Failed to parse Claude usage JSON: {e}"))?;

    let mut buckets = Vec::new();
    let push_window = |buckets: &mut Vec<UsageBucket>,
                       label: &str,
                       group: Option<&str>,
                       kind: WindowKind,
                       w: Option<ClaudeWindow>| {
        if let Some(win) = w {
            if let Some(utilization) = win.utilization {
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
            Some(CreditsInfo {
                label: "Extra Usage".to_string(),
                detail,
            })
        } else {
            None
        }
    });

    Ok(ProviderSnapshot {
        provider: ProviderId::Claude,
        status: ProviderStatus::Connected,
        auth_source: Some(source),
        plan_name: Some("Subscription".to_string()),
        account_label: None,
        buckets,
        credits,
        last_updated: Some(Utc::now()),
        last_error: None,
    })
}

fn error_snapshot(source: AuthSource, msg: String) -> ProviderSnapshot {
    ProviderSnapshot {
        provider: ProviderId::Claude,
        status: ProviderStatus::Error(msg.clone()),
        auth_source: Some(source),
        plan_name: None,
        account_label: None,
        buckets: Vec::new(),
        credits: None,
        last_updated: None,
        last_error: Some(msg),
    }
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        s
    } else {
        &s[..max]
    }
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

        let snap = parse_claude_usage_json(sample, AuthSource::BrowserOAuth).unwrap();
        assert_eq!(snap.status, ProviderStatus::Connected);
        assert_eq!(snap.buckets.len(), 3);
        assert!((snap.buckets[0].remaining_percent - 67.0).abs() < 0.01);
        assert_eq!(snap.buckets[0].window, WindowKind::FiveHour);
        assert!((snap.buckets[1].remaining_percent - 87.0).abs() < 0.01);
        assert_eq!(snap.buckets[1].window, WindowKind::Weekly);
        assert!(snap.credits.is_none());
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
