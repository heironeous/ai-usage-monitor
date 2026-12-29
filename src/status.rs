use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const ANTHROPIC_STATUS_URL: &str = "https://status.anthropic.com/api/v2/status.json";
const ANTHROPIC_PAGE_URL: &str = "https://status.anthropic.com";

const OPENAI_STATUS_URL: &str = "https://status.openai.com/api/v2/status.json";
const OPENAI_PAGE_URL: &str = "https://status.openai.com";

const GCP_INCIDENTS_URL: &str = "https://status.cloud.google.com/incidents.json";
const GCP_PAGE_URL: &str = "https://status.cloud.google.com";

/// Normalized service incident level across provider status feeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IncidentLevel {
    Operational,
    Maintenance,
    Degraded,
    PartialOutage,
    MajorOutage,
}

impl IncidentLevel {
    pub fn is_incident(self) -> bool {
        !matches!(self, IncidentLevel::Operational)
    }

    pub fn is_severe(self) -> bool {
        matches!(self, IncidentLevel::PartialOutage | IncidentLevel::MajorOutage)
    }

    pub fn short_label(self) -> &'static str {
        match self {
            IncidentLevel::Operational => "OK",
            IncidentLevel::Maintenance => "Maint",
            IncidentLevel::Degraded => "Degraded",
            IncidentLevel::PartialOutage => "Outage",
            IncidentLevel::MajorOutage => "Major Outage",
        }
    }
}

/// Live health summary fetched from a provider's public status page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderHealth {
    pub level: IncidentLevel,
    pub description: String,
    pub status_url: String,
    pub checked_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
struct StatuspageV2Root {
    page: Option<StatuspageV2Page>,
    status: Option<StatuspageV2Status>,
}

#[derive(Debug, Deserialize)]
struct StatuspageV2Page {
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct StatuspageV2Status {
    indicator: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GcpIncident {
    external_desc: Option<String>,
    service_name: Option<String>,
    severity: Option<String>,
    status_impact: Option<String>,
    end: Option<String>,
    uri: Option<String>,
    affected_products: Option<Vec<GcpAffectedProduct>>,
}

#[derive(Debug, Deserialize)]
struct GcpAffectedProduct {
    title: Option<String>,
}

/// Fetch live status feeds for all 3 providers concurrently with a tight timeout.
pub async fn fetch_all(client: &Client) -> [Option<ProviderHealth>; 3] {
    let now = Utc::now();
    let (agy, claude, chatgpt) = tokio::join!(
        fetch_gcp_ai_status(client, now),
        fetch_statuspage_v2(client, ANTHROPIC_STATUS_URL, ANTHROPIC_PAGE_URL, now),
        fetch_statuspage_v2(client, OPENAI_STATUS_URL, OPENAI_PAGE_URL, now),
    );
    [agy, claude, chatgpt]
}

/// Realistic operational demo health entries for `--demo` / preview mode.
pub fn demo_health(now: DateTime<Utc>) -> [Option<ProviderHealth>; 3] {
    [
        Some(ProviderHealth {
            level: IncidentLevel::Operational,
            description: "All Google AI systems operational".to_string(),
            status_url: GCP_PAGE_URL.to_string(),
            checked_at: now,
        }),
        Some(ProviderHealth {
            level: IncidentLevel::Operational,
            description: "All Systems Operational".to_string(),
            status_url: ANTHROPIC_PAGE_URL.to_string(),
            checked_at: now,
        }),
        Some(ProviderHealth {
            level: IncidentLevel::Operational,
            description: "All Systems Operational".to_string(),
            status_url: OPENAI_PAGE_URL.to_string(),
            checked_at: now,
        }),
    ]
}

async fn fetch_statuspage_v2(
    client: &Client,
    api_url: &str,
    default_page_url: &str,
    now: DateTime<Utc>,
) -> Option<ProviderHealth> {
    let resp = tokio::time::timeout(
        Duration::from_secs(10),
        client
            .get(api_url)
            .header("Accept", "application/json")
            .header("User-Agent", "ai-usage-monitor/0.1")
            .send(),
    )
    .await
    .ok()?
    .ok()?;

    if !resp.status().is_success() {
        return None;
    }
    let body = resp.text().await.ok()?;
    parse_statuspage_v2(&body, default_page_url, now)
}

async fn fetch_gcp_ai_status(client: &Client, now: DateTime<Utc>) -> Option<ProviderHealth> {
    let resp = tokio::time::timeout(
        Duration::from_secs(10),
        client
            .get(GCP_INCIDENTS_URL)
            .header("Accept", "application/json")
            .header("User-Agent", "ai-usage-monitor/0.1")
            .send(),
    )
    .await
    .ok()?
    .ok()?;

    if !resp.status().is_success() {
        return None;
    }
    let body = resp.text().await.ok()?;
    parse_gcp_incidents(&body, now)
}

/// Parse an Atlassian Statuspage v2 `/api/v2/status.json` payload.
pub fn parse_statuspage_v2(
    raw: &str,
    default_page_url: &str,
    now: DateTime<Utc>,
) -> Option<ProviderHealth> {
    let root: StatuspageV2Root = serde_json::from_str(raw).ok()?;
    let st = root.status?;
    let indicator = st.indicator.as_deref().unwrap_or("none").to_lowercase();
    let level = match indicator.as_str() {
        "none" | "operational" => IncidentLevel::Operational,
        "maintenance" | "under_maintenance" => IncidentLevel::Maintenance,
        "minor" | "degraded_performance" => IncidentLevel::Degraded,
        "major" | "partial_outage" => IncidentLevel::PartialOutage,
        "critical" | "major_outage" => IncidentLevel::MajorOutage,
        _ => IncidentLevel::Degraded,
    };
    let description = st
        .description
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| match level {
            IncidentLevel::Operational => "All Systems Operational".to_string(),
            _ => level.short_label().to_string(),
        });
    let status_url = root
        .page
        .and_then(|p| p.url)
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| default_page_url.to_string());

    Some(ProviderHealth {
        level,
        description,
        status_url,
        checked_at: now,
    })
}

/// Parse Google Cloud's `incidents.json` feed, surfacing any active Gemini / Vertex AI incident.
pub fn parse_gcp_incidents(raw: &str, now: DateTime<Utc>) -> Option<ProviderHealth> {
    let incidents: Vec<GcpIncident> = serde_json::from_str(raw).ok()?;

    let mut worst: Option<(u8, ProviderHealth)> = None;

    for inc in incidents {
        // Active incidents have no `end` timestamp (or an empty string).
        if inc
            .end
            .as_deref()
            .is_some_and(|e| !e.trim().is_empty())
        {
            continue;
        }
        if !is_google_ai_incident(&inc) {
            continue;
        }

        let impact = inc
            .status_impact
            .as_deref()
            .or(inc.severity.as_deref())
            .unwrap_or("")
            .to_lowercase();
        let (rank, level) = if impact.contains("outage") || impact.contains("high") {
            (3u8, IncidentLevel::MajorOutage)
        } else if impact.contains("disruption") || impact.contains("medium") {
            (2u8, IncidentLevel::PartialOutage)
        } else {
            (1u8, IncidentLevel::Degraded)
        };

        let description = inc
            .external_desc
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.lines().next().unwrap_or(s).to_string())
            .or_else(|| inc.service_name.clone())
            .unwrap_or_else(|| "Active Google AI incident".to_string());

        let status_url = match inc.uri.as_deref().map(str::trim) {
            Some(u) if u.starts_with("http") => u.to_string(),
            Some(u) if !u.is_empty() => {
                format!("{GCP_PAGE_URL}/{}", u.trim_start_matches('/'))
            }
            _ => GCP_PAGE_URL.to_string(),
        };

        let candidate = ProviderHealth {
            level,
            description,
            status_url,
            checked_at: now,
        };
        if worst.as_ref().is_none_or(|(r, _)| rank > *r) {
            worst = Some((rank, candidate));
        }
    }

    Some(worst.map(|(_, h)| h).unwrap_or(ProviderHealth {
        level: IncidentLevel::Operational,
        description: "All Google AI systems operational".to_string(),
        status_url: GCP_PAGE_URL.to_string(),
        checked_at: now,
    }))
}

fn is_google_ai_incident(inc: &GcpIncident) -> bool {
    let matches_ai = |text: &str| {
        let lower = text.to_lowercase();
        lower.contains("gemini")
            || lower.contains("vertex ai")
            || lower.contains("generative ai")
            || lower.contains("ai studio")
            || lower.contains("antigravity")
            || lower.contains("ai platform")
    };

    if inc.service_name.as_deref().is_some_and(matches_ai) {
        return true;
    }
    if inc.external_desc.as_deref().is_some_and(matches_ai) {
        return true;
    }
    if let Some(products) = &inc.affected_products {
        return products
            .iter()
            .filter_map(|p| p.title.as_deref())
            .any(matches_ai);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_statuspage_v2_indicators() {
        let now = Utc::now();
        let ok = parse_statuspage_v2(
            r#"{"page":{"url":"https://status.anthropic.com"},"status":{"indicator":"none","description":"All Systems Operational"}}"#,
            ANTHROPIC_PAGE_URL,
            now,
        )
        .unwrap();
        assert_eq!(ok.level, IncidentLevel::Operational);
        assert!(!ok.level.is_incident());

        let minor = parse_statuspage_v2(
            r#"{"status":{"indicator":"minor","description":"Elevated error rates on Claude API"}}"#,
            ANTHROPIC_PAGE_URL,
            now,
        )
        .unwrap();
        assert_eq!(minor.level, IncidentLevel::Degraded);
        assert!(minor.level.is_incident());
        assert!(!minor.level.is_severe());

        let crit = parse_statuspage_v2(
            r#"{"status":{"indicator":"critical","description":"Major Outage"}}"#,
            OPENAI_PAGE_URL,
            now,
        )
        .unwrap();
        assert_eq!(crit.level, IncidentLevel::MajorOutage);
        assert!(crit.level.is_severe());
    }

    #[test]
    fn parses_gcp_incidents_and_filters_to_active_ai_services() {
        let now = Utc::now();
        let sample = r#"[
          {
            "service_name": "Cloud SQL",
            "external_desc": "Unrelated DB issue",
            "status_impact": "SERVICE_OUTAGE",
            "end": null
          },
          {
            "service_name": "Vertex AI",
            "external_desc": "Resolved Gemini latency",
            "status_impact": "SERVICE_DISRUPTION",
            "end": "2026-12-20T10:00:00Z"
          },
          {
            "service_name": "Vertex AI",
            "external_desc": "Elevated errors on Gemini models\nMore details...",
            "status_impact": "SERVICE_DISRUPTION",
            "end": null,
            "uri": "incidents/abc123"
          }
        ]"#;

        let health = parse_gcp_incidents(sample, now).unwrap();
        assert_eq!(health.level, IncidentLevel::PartialOutage);
        assert_eq!(health.description, "Elevated errors on Gemini models");
        assert_eq!(
            health.status_url,
            "https://status.cloud.google.com/incidents/abc123"
        );

        let all_resolved = r#"[{"service_name":"Vertex AI","end":"2026-12-20T10:00:00Z"}]"#;
        let ok = parse_gcp_incidents(all_resolved, now).unwrap();
        assert_eq!(ok.level, IncidentLevel::Operational);
    }
}
