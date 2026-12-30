use crate::auth::chatgpt as chatgpt_auth;
use crate::models::{
    AuthSource, CreditsInfo, ProviderId, ProviderSnapshot, ProviderStatus, ResetCreditsInfo,
    UsageBucket, WindowKind,
};
use crate::net::{self, MAX_API_BODY_BYTES};
use crate::providers::truncate;
use chrono::{DateTime, Duration, Utc};
use reqwest::{Client, StatusCode};
use serde::Deserialize;

const CHATGPT_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const CODEX_USER_AGENT: &str = "codex-cli/0.1.0";

#[derive(Debug, Deserialize)]
struct ChatGptUsageResponse {
    email: Option<String>,
    plan_type: Option<String>,
    rate_limit: Option<RateLimitObject>,
    additional_rate_limits: Option<Vec<AdditionalRateLimit>>,
    code_review_rate_limit: Option<CodeReviewRateLimit>,
    credits: Option<ChatGptCredits>,
    rate_limit_reset_credits: Option<ChatGptResetCredits>,
}

#[derive(Debug, Deserialize)]
struct RateLimitObject {
    allowed: Option<bool>,
    limit_reached: Option<bool>,
    primary_window: Option<WindowObject>,
    secondary_window: Option<WindowObject>,
}

#[derive(Debug, Deserialize)]
struct ChatGptResetCredits {
    available_count: Option<u32>,
    credits: Option<Vec<ChatGptResetCreditItem>>,
}

#[derive(Debug, Deserialize)]
struct ChatGptResetCreditItem {
    expires_at: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct AdditionalRateLimit {
    #[serde(alias = "title")]
    limit_name: Option<String>,
    #[serde(alias = "id")]
    metered_feature: Option<String>,
    /// Current API nests the windows here; the flat fields below are the older shape.
    rate_limit: Option<RateLimitObject>,
    primary_window: Option<WindowObject>,
    secondary_window: Option<WindowObject>,
}

#[derive(Debug, Deserialize)]
struct CodeReviewRateLimit {
    primary_window: Option<WindowObject>,
}

#[derive(Debug, Deserialize)]
struct WindowObject {
    used_percent: f64,
    limit_window_seconds: Option<i64>,
    reset_after_seconds: Option<i64>,
    reset_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct ChatGptCredits {
    has_credits: Option<bool>,
    unlimited: Option<bool>,
    balance: Option<serde_json::Value>,
}

pub async fn fetch(client: &Client) -> ProviderSnapshot {
    let candidates = chatgpt_auth::discover_all_credentials();
    if candidates.is_empty() {
        return ProviderSnapshot::auth_required(ProviderId::ChatGpt, "No Codex CLI session found. Click Sign In to authenticate via browser.");
    }

    let mut last_auth_failure: Option<ProviderSnapshot> = None;

    for mut creds in candidates {
        if creds.record.is_expired_soon() && creds.record.refresh_token.is_some()
            && let Ok(refreshed) = chatgpt_auth::refresh_access_token(client, &creds.record).await {
                creds.record = refreshed;
            }

        let mut resp = match send_usage_request(
            client,
            &creds.record.access_token,
            creds.record.account_id.as_deref(),
        )
        .await
        {
            Ok(r) => r,
            Err(err) => return error_snapshot(creds.source, format!("ChatGPT request failed: {err}")),
        };

        if matches!(resp.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
            && creds.record.refresh_token.is_some()
            && let Ok(refreshed) = chatgpt_auth::refresh_access_token(client, &creds.record).await {
                creds.record = refreshed;
                match send_usage_request(
                    client,
                    &creds.record.access_token,
                    creds.record.account_id.as_deref(),
                )
                .await
                {
                    Ok(r) => resp = r,
                    Err(err) => {
                        return error_snapshot(creds.source, format!("ChatGPT retry failed: {err}"))
                    }
                }
            }

        let status = resp.status();
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            let body = net::read_response_text(resp, MAX_API_BODY_BYTES)
                .await
                .unwrap_or_default();
            let msg = if body.trim().is_empty() {
                format!("ChatGPT session expired ({status}). Please sign in again via browser.")
            } else {
                format!("ChatGPT auth error ({status}): {}", truncate(body.trim(), 160))
            };
            last_auth_failure = Some(ProviderSnapshot {
                account_label: creds.record.account_label,
                ..ProviderSnapshot::auth_rejected(ProviderId::ChatGpt, creds.source, msg)
            });
            continue;
        }

        if status == StatusCode::TOO_MANY_REQUESTS {
            return error_snapshot(
                creds.source,
                "ChatGPT usage endpoint rate-limited (HTTP 429).".to_string(),
            );
        }

        if !status.is_success() {
            let body = net::read_response_text(resp, MAX_API_BODY_BYTES)
                .await
                .unwrap_or_default();
            return error_snapshot(
                creds.source,
                format!("ChatGPT API error ({status}): {}", truncate(&body, 160)),
            );
        }

        let body = match net::read_response_bytes(resp, MAX_API_BODY_BYTES).await {
            Ok(b) => b,
            Err(err) => return error_snapshot(creds.source, format!("Read ChatGPT body failed: {err}")),
        };

        return match parse_chatgpt_usage_bytes(&body, creds.source.clone(), creds.record.account_label) {
            Ok(snap) => snap,
            Err(err) => error_snapshot(creds.source, err),
        };
    }

    last_auth_failure.unwrap_or_else(|| ProviderSnapshot::auth_required(ProviderId::ChatGpt, "ChatGPT session expired or unauthorized. Please sign in again via browser."))
}

async fn send_usage_request(
    client: &Client,
    access_token: &str,
    account_id: Option<&str>,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut req = client
        .get(CHATGPT_USAGE_URL)
        .header("Authorization", format!("Bearer {access_token}"))
        .header("User-Agent", CODEX_USER_AGENT)
        .header("Accept", "application/json");

    if let Some(acct) = account_id
        && !acct.trim().is_empty() {
            req = req.header("ChatGPT-Account-Id", acct);
        }

    req.send().await
}

pub fn parse_chatgpt_usage_bytes(
    raw: &[u8],
    source: AuthSource,
    fallback_email: Option<String>,
) -> Result<ProviderSnapshot, String> {
    let data: ChatGptUsageResponse = serde_json::from_slice(raw)
        .map_err(|e| format!("Failed to parse ChatGPT usage JSON: {e}"))?;

    let now = Utc::now();
    let mut buckets = Vec::new();
    let mut is_throttled = false;

    if let Some(rl) = data.rate_limit {
        if rl.allowed == Some(false) || rl.limit_reached == Some(true) {
            is_throttled = true;
        }
        if let Some(primary) = rl.primary_window {
            let kind = primary
                .limit_window_seconds
                .map(WindowKind::from_seconds)
                .unwrap_or(WindowKind::FiveHour);
            let label = format!("{} Window", kind.display_label());
            buckets.push(window_to_bucket(
                label,
                Some("ChatGPT / Codex".to_string()),
                kind,
                &primary,
                now,
            ));
        }
        if let Some(secondary) = rl.secondary_window {
            let kind = secondary
                .limit_window_seconds
                .map(WindowKind::from_seconds)
                .unwrap_or(WindowKind::Weekly);
            let label = format!("{} Limit", kind.display_label());
            buckets.push(window_to_bucket(
                label,
                Some("ChatGPT / Codex".to_string()),
                kind,
                &secondary,
                now,
            ));
        }
    }

    if let Some(extras) = data.additional_rate_limits {
        for extra in extras {
            let title = extra
                .limit_name
                .or(extra.metered_feature)
                .unwrap_or_else(|| "Additional".to_string());
            let (primary_window, secondary_window) = match extra.rate_limit {
                Some(rl) => (rl.primary_window, rl.secondary_window),
                None => (extra.primary_window, extra.secondary_window),
            };
            if let Some(primary) = primary_window {
                let kind = primary
                    .limit_window_seconds
                    .map(WindowKind::from_seconds)
                    .unwrap_or(WindowKind::FiveHour);
                buckets.push(window_to_bucket(
                    format!("{} · {}", title, kind.short_label()),
                    Some(title.clone()),
                    kind,
                    &primary,
                    now,
                ));
            }
            if let Some(secondary) = secondary_window {
                let kind = secondary
                    .limit_window_seconds
                    .map(WindowKind::from_seconds)
                    .unwrap_or(WindowKind::Weekly);
                buckets.push(window_to_bucket(
                    format!("{} · {}", title, kind.short_label()),
                    Some(title.clone()),
                    kind,
                    &secondary,
                    now,
                ));
            }
        }
    }

    if let Some(cr) = data.code_review_rate_limit
        && let Some(primary) = cr.primary_window {
            let kind = primary
                .limit_window_seconds
                .map(WindowKind::from_seconds)
                .unwrap_or(WindowKind::Weekly);
            buckets.push(window_to_bucket(
                format!("Code Review · {}", kind.short_label()),
                Some("Code Review".to_string()),
                kind,
                &primary,
                now,
            ));
        }

    let plan_name = data.plan_type.map(|p| title_case(&p));
    let account_label = data.email.or(fallback_email);

    let credits = data.credits.and_then(|c| {
        if c.unlimited == Some(true) {
            Some(CreditsInfo {
                label: "Credits".to_string(),
                detail: "Unlimited".to_string(),
                used_percent: None,
                is_overage: false,
            })
        } else if c.has_credits == Some(true) {
            let bal = match c.balance {
                Some(serde_json::Value::Number(n)) => format!("{n} credits"),
                Some(serde_json::Value::String(s)) => s,
                _ => "Active".to_string(),
            };
            Some(CreditsInfo {
                label: "Credits".to_string(),
                detail: bal,
                used_percent: None,
                is_overage: false,
            })
        } else {
            None
        }
    });

    let reset_credits = data.rate_limit_reset_credits.and_then(|rc| {
        let items = rc.credits.unwrap_or_default();
        let count = rc.available_count.unwrap_or(items.len() as u32);
        if count == 0 {
            return None;
        }
        let next_expires_at = items
            .iter()
            .filter_map(|item| item.expires_at.as_ref().and_then(parse_flexible_timestamp))
            .filter(|dt| *dt > now)
            .min();
        Some(ResetCreditsInfo {
            available_count: count,
            next_expires_at,
        })
    });

    Ok(ProviderSnapshot {
        provider: ProviderId::ChatGpt,
        status: ProviderStatus::Connected,
        auth_source: Some(source),
        plan_name,
        account_label,
        buckets,
        credits,
        is_throttled,
        reset_credits,
        poll_latency_ms: None,
        backoff_until: None,
        last_updated: Some(now),
        last_error: None,
    })
}

#[cfg(test)]
pub fn parse_chatgpt_usage_json(
    raw: &str,
    source: AuthSource,
    fallback_email: Option<String>,
) -> Result<ProviderSnapshot, String> {
    parse_chatgpt_usage_bytes(raw.as_bytes(), source, fallback_email)
}

fn parse_flexible_timestamp(val: &serde_json::Value) -> Option<DateTime<Utc>> {
    match val {
        serde_json::Value::String(s) => DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|dt| dt.with_timezone(&Utc)),
        serde_json::Value::Number(n) => n.as_i64().and_then(|ts| DateTime::from_timestamp(ts, 0)),
        _ => None,
    }
}

fn window_to_bucket(
    label: String,
    group: Option<String>,
    kind: WindowKind,
    w: &WindowObject,
    now: DateTime<Utc>,
) -> UsageBucket {
    let resets_at = w
        .reset_at
        .and_then(|ts| DateTime::from_timestamp(ts, 0))
        .or_else(|| {
            w.reset_after_seconds
                .and_then(Duration::try_seconds)
                .and_then(|d| now.checked_add_signed(d))
        });
    UsageBucket::from_used_percent(label, group, kind, w.used_percent, resets_at)
}

fn title_case(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

fn error_snapshot(source: AuthSource, msg: String) -> ProviderSnapshot {
    ProviderSnapshot::error(ProviderId::ChatGpt, Some(source), msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chatgpt_wham_usage_response() {
        let sample = r#"{
          "email": "user@example.com",
          "plan_type": "plus",
          "rate_limit": {
            "allowed": true,
            "limit_reached": false,
            "primary_window": {
              "used_percent": 45.0,
              "limit_window_seconds": 18000,
              "reset_after_seconds": 7200,
              "reset_at": 1797950000
            },
            "secondary_window": {
              "used_percent": 22.0,
              "limit_window_seconds": 604800,
              "reset_after_seconds": 300000,
              "reset_at": 1798250000
            }
          },
          "credits": {
            "has_credits": true,
            "unlimited": false,
            "balance": 15.0
          }
        }"#;

        let snap = parse_chatgpt_usage_json(sample, AuthSource::BrowserOAuth, None).unwrap();
        assert_eq!(snap.status, ProviderStatus::Connected);
        assert_eq!(snap.plan_name.as_deref(), Some("Plus"));
        assert_eq!(snap.buckets.len(), 2);
        assert_eq!(snap.buckets[0].window, WindowKind::FiveHour);
        assert!((snap.buckets[0].remaining_percent - 55.0).abs() < 0.01);
        assert_eq!(snap.buckets[1].window, WindowKind::Weekly);
        assert!((snap.buckets[1].remaining_percent - 78.0).abs() < 0.01);
        assert!(snap.credits.is_some());
        assert!(!snap.is_throttled);
        assert!(snap.reset_credits.is_none());
    }

    #[test]
    fn parses_throttled_state_and_banked_reset_credits() {
        let future = (Utc::now() + Duration::hours(48)).to_rfc3339();
        let sample = format!(
            r#"{{
              "plan_type": "pro",
              "rate_limit": {{
                "allowed": false,
                "limit_reached": true,
                "primary_window": {{ "used_percent": 100.0, "limit_window_seconds": 18000 }}
              }},
              "rate_limit_reset_credits": {{
                "available_count": 2,
                "credits": [
                  {{ "id": "cr_1", "expires_at": "{future}" }}
                ]
              }}
            }}"#
        );
        let snap = parse_chatgpt_usage_json(&sample, AuthSource::BrowserOAuth, None).unwrap();
        assert!(snap.is_throttled);
        let rc = snap.reset_credits.expect("should parse reset credits");
        assert_eq!(rc.available_count, 2);
        assert!(rc.next_expires_at.is_some());
    }

    #[test]
    fn parses_nested_and_flat_additional_rate_limits() {
        let sample = r#"{
          "additional_rate_limits": [
            {"limit_name": "Model X", "metered_feature": "model_x", "rate_limit": {
              "primary_window": {"used_percent": 10, "limit_window_seconds": 18000},
              "secondary_window": {"used_percent": 30, "limit_window_seconds": 604800}
            }},
            {"title": "Old", "primary_window": {"used_percent": 50, "limit_window_seconds": 18000}}
          ]
        }"#;
        let snap = parse_chatgpt_usage_json(sample, AuthSource::BrowserOAuth, None).unwrap();
        let labels: Vec<_> = snap.buckets.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(labels, ["Model X · 5h", "Model X · 7d", "Old · 5h"]);
    }

    #[test]
    fn absurd_reset_offset_does_not_panic() {
        let sample = r#"{"rate_limit": {"primary_window":
            {"used_percent": 1, "reset_after_seconds": 9223372036854775807}}}"#;
        let snap = parse_chatgpt_usage_json(sample, AuthSource::BrowserOAuth, None).unwrap();
        assert!(snap.buckets[0].resets_at.is_none());
    }
}
