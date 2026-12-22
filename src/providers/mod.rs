pub mod antigravity;
pub mod chatgpt;
pub mod claude;

use crate::config::AppConfig;
use crate::models::{
    AuthSource, CreditsInfo, ProviderId, ProviderSnapshot, ProviderStatus, UsageBucket, WindowKind,
};
use chrono::{Duration, Utc};
use reqwest::Client;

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
        return ProviderSnapshot {
            provider,
            status: ProviderStatus::Disabled,
            auth_source: None,
            plan_name: None,
            account_label: None,
            buckets: Vec::new(),
            credits: None,
            last_updated: None,
            last_error: None,
        };
    }

    let snapshot = match provider {
        ProviderId::Antigravity => {
            antigravity::fetch(config.providers.agy_binary_path.as_deref()).await
        }
        ProviderId::Claude => claude::fetch(client).await,
        ProviderId::ChatGpt => chatgpt::fetch(client).await,
    };

    if config.demo_mode && matches!(snapshot.status, ProviderStatus::AuthRequired(_)) {
        return demo_snapshot(provider);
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
            last_updated: Some(now),
            last_error: None,
        },
        ProviderId::Claude => ProviderSnapshot {
            provider,
            status: ProviderStatus::Connected,
            auth_source: Some(AuthSource::Demo),
            plan_name: Some("Claude Max (Demo)".to_string()),
            account_label: None,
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
            }),
            last_updated: Some(now),
            last_error: None,
        },
    }
}
