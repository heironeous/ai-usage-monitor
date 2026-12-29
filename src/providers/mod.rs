pub mod antigravity;
pub mod chatgpt;
pub mod claude;

use crate::config::AppConfig;
use crate::history::{DailyAnchor, UsageHistory, UsageSample};
use crate::models::{
    AuthSource, CreditsInfo, ProviderId, ProviderSnapshot, ProviderStatus, ResetCreditsInfo,
    UsageBucket, WindowKind,
};
use chrono::{Datelike, Duration, Local, Utc};
use reqwest::Client;
use std::time::Instant;

/// Truncate to at most `max` bytes without splitting a multi-byte character.
/// (A plain `&s[..max]` panics mid-character, and release builds abort on panic.)
fn truncate(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Fetch a fresh snapshot for a single provider, honoring enabled flags and demo mode.
pub async fn fetch_provider(
    client: &Client,
    provider: ProviderId,
    config: &AppConfig,
) -> ProviderSnapshot {
    let enabled = match provider {
        ProviderId::Antigravity => config.providers.antigravity_enabled,
        ProviderId::Claude => config.providers.claude_enabled,
        ProviderId::ChatGpt => config.providers.chatgpt_enabled,
    };

    if !enabled {
        return ProviderSnapshot::with_status(provider, ProviderStatus::Disabled);
    }

    let started = Instant::now();
    let mut snapshot = match provider {
        ProviderId::Antigravity => {
            antigravity::fetch(
                config.providers.agy_binary_path.as_deref(),
                config.providers.include_agy_partner_pool,
            )
            .await
        }
        ProviderId::Claude => claude::fetch(client).await,
        ProviderId::ChatGpt => chatgpt::fetch(client).await,
    };
    let elapsed_ms = started.elapsed().as_millis() as u64;

    if config.demo_mode && matches!(snapshot.status, ProviderStatus::AuthRequired(_)) {
        return demo_snapshot(provider);
    }

    if !matches!(
        snapshot.status,
        ProviderStatus::AuthRequired(_) | ProviderStatus::Disabled
    ) {
        snapshot.poll_latency_ms = Some(elapsed_ms);
    }

    snapshot
}

/// Realistic preview snapshot when the user enables Demo Mode in Settings.
pub fn demo_snapshot(provider: ProviderId) -> ProviderSnapshot {
    let now = Utc::now();
    match provider {
        ProviderId::Antigravity => ProviderSnapshot {
            provider,
            status: ProviderStatus::Connected,
            auth_source: Some(AuthSource::Demo),
            plan_name: Some("Google AI Pro (Demo)".to_string()),
            account_label: Some("demo@gmail.com".to_string()),
            buckets: vec![
                UsageBucket::from_remaining_fraction(
                    "Gemini · 5-Hour",
                    Some("Gemini Models".to_string()),
                    WindowKind::FiveHour,
                    0.78,
                    Some(now + Duration::minutes(165)),
                ),
                UsageBucket::from_remaining_fraction(
                    "Gemini · Weekly",
                    Some("Gemini Models".to_string()),
                    WindowKind::Weekly,
                    0.64,
                    Some(now + Duration::hours(76)),
                ),
            ],
            credits: None,
            is_throttled: false,
            reset_credits: None,
            poll_latency_ms: Some(340),
            backoff_until: None,
            last_updated: Some(now),
            last_error: None,
        },
        ProviderId::Claude => ProviderSnapshot {
            provider,
            status: ProviderStatus::Connected,
            auth_source: Some(AuthSource::Demo),
            plan_name: Some("Max 5x (Demo)".to_string()),
            account_label: Some("demo@anthropic.example".to_string()),
            buckets: vec![
                UsageBucket::from_used_percent(
                    "5-Hour Session",
                    Some("All Models".to_string()),
                    WindowKind::FiveHour,
                    41.0,
                    Some(now + Duration::minutes(112)),
                ),
                UsageBucket::from_used_percent(
                    "Weekly All Models",
                    Some("All Models".to_string()),
                    WindowKind::Weekly,
                    29.0,
                    Some(now + Duration::hours(108)),
                ),
                UsageBucket::from_used_percent(
                    "Weekly Sonnet",
                    Some("Sonnet".to_string()),
                    WindowKind::Weekly,
                    14.0,
                    Some(now + Duration::hours(108)),
                ),
            ],
            credits: None,
            is_throttled: false,
            reset_credits: None,
            poll_latency_ms: Some(210),
            backoff_until: None,
            last_updated: Some(now),
            last_error: None,
        },
        ProviderId::ChatGpt => ProviderSnapshot {
            provider,
            status: ProviderStatus::Connected,
            auth_source: Some(AuthSource::Demo),
            plan_name: Some("Plus (Demo)".to_string()),
            account_label: Some("demo@example.com".to_string()),
            buckets: vec![
                UsageBucket::from_used_percent(
                    "5-Hour Window",
                    Some("ChatGPT / Codex".to_string()),
                    WindowKind::FiveHour,
                    62.0,
                    Some(now + Duration::minutes(84)),
                ),
                UsageBucket::from_used_percent(
                    "Weekly Limit",
                    Some("ChatGPT / Codex".to_string()),
                    WindowKind::Weekly,
                    38.0,
                    Some(now + Duration::hours(124)),
                ),
                UsageBucket::from_used_percent(
                    "Code Review",
                    Some("Auxiliary".to_string()),
                    WindowKind::Hourly,
                    18.0,
                    Some(now + Duration::minutes(39)),
                ),
            ],
            credits: Some(CreditsInfo {
                label: "Extra Credits".to_string(),
                detail: "$12.50 available".to_string(),
                used_percent: None,
                is_overage: false,
            }),
            is_throttled: false,
            reset_credits: Some(ResetCreditsInfo {
                available_count: 2,
                next_expires_at: Some(now + Duration::hours(82)),
            }),
            poll_latency_ms: Some(185),
            backoff_until: None,
            last_updated: Some(now),
            last_error: None,
        },
    }
}

/// Realistic sample history curves for `--demo` mode so sparklines and ETA forecasts render nicely.
pub fn demo_history() -> UsageHistory {
    let now = Utc::now().timestamp();
    let mut hist = UsageHistory::default();

    let push_curve = |hist: &mut UsageHistory, provider: ProviderId, label: &str, vals: &[f32]| {
        let mut samples = Vec::with_capacity(vals.len());
        let step = 300; // 5-min steps
        let n = vals.len();
        for (i, &v) in vals.iter().enumerate() {
            samples.push(UsageSample {
                timestamp: now - ((n - 1 - i) as i64) * step,
                remaining_percent: v,
            });
        }
        hist.by_provider
            .entry(provider)
            .or_default()
            .insert(label.to_string(), samples);
    };

    push_curve(
        &mut hist,
        ProviderId::Antigravity,
        "Gemini · 5-Hour",
        &[96.0, 94.0, 91.0, 90.0, 86.0, 84.0, 82.0, 80.0, 79.0, 78.0],
    );
    push_curve(
        &mut hist,
        ProviderId::Antigravity,
        "Gemini · Weekly",
        &[72.0, 71.0, 70.0, 69.0, 68.0, 67.0, 66.0, 65.0, 65.0, 64.0],
    );
    push_curve(
        &mut hist,
        ProviderId::Claude,
        "5-Hour Session",
        &[82.0, 78.0, 75.0, 72.0, 69.0, 66.0, 64.0, 62.0, 60.0, 59.0],
    );
    push_curve(
        &mut hist,
        ProviderId::Claude,
        "Weekly All Models",
        &[79.0, 78.0, 77.0, 76.0, 75.0, 74.0, 73.0, 72.0, 72.0, 71.0],
    );
    push_curve(
        &mut hist,
        ProviderId::ChatGpt,
        "5-Hour Window",
        &[74.0, 70.0, 65.0, 60.0, 56.0, 52.0, 48.0, 44.0, 41.0, 38.0],
    );
    push_curve(
        &mut hist,
        ProviderId::ChatGpt,
        "Weekly Limit",
        &[70.0, 69.0, 68.0, 67.0, 66.0, 65.0, 64.0, 63.0, 63.0, 62.0],
    );

    let today_ord = Local::now().date_naive().num_days_from_ce();
    let set_anchor = |hist: &mut UsageHistory, provider: ProviderId, label: &str, start: f32| {
        hist.daily_anchors.entry(provider).or_default().insert(
            label.to_string(),
            DailyAnchor {
                day_ordinal: today_ord,
                start_remaining_percent: start,
            },
        );
    };
    set_anchor(&mut hist, ProviderId::Antigravity, "Gemini · Weekly", 74.0);
    set_anchor(&mut hist, ProviderId::Claude, "Weekly All Models", 88.0);
    set_anchor(&mut hist, ProviderId::ChatGpt, "Weekly Limit", 71.0);

    hist
}

#[cfg(test)]
mod tests {
    use super::truncate;

    #[test]
    fn truncate_never_splits_a_character() {
        assert_eq!(truncate("héllo", 2), "h");
        assert_eq!(truncate("héllo", 3), "hé");
        assert_eq!(truncate("ok", 10), "ok");
    }
}
