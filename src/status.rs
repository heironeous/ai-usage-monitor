use crate::net::{self, contains_ascii_icase, MAX_STATUS_BODY_BYTES};
use chrono::{DateTime, Utc};
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use reqwest::{Client, StatusCode};
use serde::de::{self, Deserializer, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::{Mutex, OnceLock};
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

#[derive(Debug, Clone, Default)]
struct CachedStatusEndpoint {
    etag: Option<String>,
    last_modified: Option<String>,
    health: Option<ProviderHealth>,
}

fn status_http_cache() -> &'static Mutex<[CachedStatusEndpoint; 3]> {
    static CACHE: OnceLock<Mutex<[CachedStatusEndpoint; 3]>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::array::from_fn(|_| CachedStatusEndpoint::default())))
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

/// Fetch live status feeds concurrently for enabled providers only, using HTTP conditional
/// requests (`ETag` / `If-Modified-Since`) and gzip compression to avoid re-downloading
/// unchanged multi-megabyte status feeds (notably GCP `incidents.json`).
pub async fn fetch_all(client: &Client, enabled: [bool; 3]) -> [Option<ProviderHealth>; 3] {
    let now = Utc::now();
    let (agy, claude, chatgpt) = tokio::join!(
        async {
            if enabled[0] {
                fetch_gcp_ai_status(client, now).await
            } else {
                None
            }
        },
        async {
            if enabled[1] {
                fetch_statuspage_v2(client, 1, ANTHROPIC_STATUS_URL, ANTHROPIC_PAGE_URL, now).await
            } else {
                None
            }
        },
        async {
            if enabled[2] {
                fetch_statuspage_v2(client, 2, OPENAI_STATUS_URL, OPENAI_PAGE_URL, now).await
            } else {
                None
            }
        },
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

async fn fetch_conditional(
    client: &Client,
    slot: usize,
    api_url: &str,
    now: DateTime<Utc>,
    parse: impl FnOnce(&[u8]) -> Option<ProviderHealth>,
) -> Option<ProviderHealth> {
    let (prev_etag, prev_lm, prev_health) = {
        let guard = status_http_cache().lock().unwrap_or_else(|e| e.into_inner());
        let entry = &guard[slot];
        (
            entry.etag.clone(),
            entry.last_modified.clone(),
            entry.health.clone(),
        )
    };

    let mut req = client
        .get(api_url)
        .timeout(Duration::from_secs(10))
        .header("Accept", "application/json")
        .header("User-Agent", "ai-usage-monitor/0.1");

    if prev_health.is_some() {
        if let Some(ref etag) = prev_etag {
            req = req.header(IF_NONE_MATCH, etag);
        }
        if let Some(ref lm) = prev_lm {
            req = req.header(IF_MODIFIED_SINCE, lm);
        }
    }

    let resp = req.send().await.ok()?;

    if resp.status() == StatusCode::NOT_MODIFIED
        && let Some(mut cached) = prev_health
    {
        cached.checked_at = now;
        if let Ok(mut guard) = status_http_cache().lock() {
            guard[slot].health = Some(cached.clone());
        }
        return Some(cached);
    }

    if !resp.status().is_success() {
        return None;
    }

    let next_etag = resp
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    let next_lm = resp
        .headers()
        .get(LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);

    let bytes = net::read_response_bytes(resp, MAX_STATUS_BODY_BYTES)
        .await
        .ok()?;
    let health = parse(&bytes)?;

    if let Ok(mut guard) = status_http_cache().lock() {
        guard[slot] = CachedStatusEndpoint {
            etag: next_etag.or(prev_etag),
            last_modified: next_lm.or(prev_lm),
            health: Some(health.clone()),
        };
    }

    Some(health)
}

async fn fetch_statuspage_v2(
    client: &Client,
    slot: usize,
    api_url: &str,
    default_page_url: &str,
    now: DateTime<Utc>,
) -> Option<ProviderHealth> {
    fetch_conditional(client, slot, api_url, now, |bytes| {
        parse_statuspage_v2_bytes(bytes, default_page_url, now)
    })
    .await
}

async fn fetch_gcp_ai_status(client: &Client, now: DateTime<Utc>) -> Option<ProviderHealth> {
    fetch_conditional(client, 0, GCP_INCIDENTS_URL, now, |bytes| {
        parse_gcp_incidents_bytes(bytes, now)
    })
    .await
}

/// Parse an Atlassian Statuspage v2 `/api/v2/status.json` payload directly from bytes.
pub fn parse_statuspage_v2_bytes(
    raw: &[u8],
    default_page_url: &str,
    now: DateTime<Utc>,
) -> Option<ProviderHealth> {
    let root: StatuspageV2Root = serde_json::from_slice(raw).ok()?;
    let st = root.status?;
    let indicator = st.indicator.as_deref().unwrap_or("none");
    let level = if indicator.eq_ignore_ascii_case("none")
        || indicator.eq_ignore_ascii_case("operational")
    {
        IncidentLevel::Operational
    } else if indicator.eq_ignore_ascii_case("maintenance")
        || indicator.eq_ignore_ascii_case("under_maintenance")
    {
        IncidentLevel::Maintenance
    } else if indicator.eq_ignore_ascii_case("minor")
        || indicator.eq_ignore_ascii_case("degraded_performance")
    {
        IncidentLevel::Degraded
    } else if indicator.eq_ignore_ascii_case("major")
        || indicator.eq_ignore_ascii_case("partial_outage")
    {
        IncidentLevel::PartialOutage
    } else if indicator.eq_ignore_ascii_case("critical")
        || indicator.eq_ignore_ascii_case("major_outage")
    {
        IncidentLevel::MajorOutage
    } else {
        IncidentLevel::Degraded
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

/// Parse an Atlassian Statuspage v2 `/api/v2/status.json` payload.
#[cfg(test)]
pub fn parse_statuspage_v2(
    raw: &str,
    default_page_url: &str,
    now: DateTime<Utc>,
) -> Option<ProviderHealth> {
    parse_statuspage_v2_bytes(raw.as_bytes(), default_page_url, now)
}

/// Streaming `serde::de::Visitor` that scans GCP's multi-megabyte `incidents.json` array in O(1)
/// memory, retaining only the single worst active Google AI incident instead of allocating a
/// `Vec<GcpIncident>` for thousands of historical resolved incidents.
struct WorstActiveGcpSeed {
    now: DateTime<Utc>,
}

impl<'de> de::DeserializeSeed<'de> for WorstActiveGcpSeed {
    type Value = Option<(u8, ProviderHealth)>;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct SeqVisitor {
            now: DateTime<Utc>,
        }

        impl<'de> Visitor<'de> for SeqVisitor {
            type Value = Option<(u8, ProviderHealth)>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON array of GCP incidents")
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut worst: Option<(u8, ProviderHealth)> = None;
                while let Some(inc) = seq.next_element::<GcpIncident>()? {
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
                        .unwrap_or("");
                    let (rank, level) = if contains_ascii_icase(impact, "outage")
                        || contains_ascii_icase(impact, "high")
                    {
                        (3u8, IncidentLevel::MajorOutage)
                    } else if contains_ascii_icase(impact, "disruption")
                        || contains_ascii_icase(impact, "medium")
                    {
                        (2u8, IncidentLevel::PartialOutage)
                    } else {
                        (1u8, IncidentLevel::Degraded)
                    };

                    if worst.as_ref().is_some_and(|(r, _)| rank <= *r) {
                        continue;
                    }

                    let description = inc
                        .external_desc
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.lines().next().unwrap_or(s).to_string())
                        .or(inc.service_name)
                        .unwrap_or_else(|| "Active Google AI incident".to_string());

                    let status_url = match inc.uri.as_deref().map(str::trim) {
                        Some(u) if u.starts_with("http") => u.to_string(),
                        Some(u) if !u.is_empty() => {
                            format!("{GCP_PAGE_URL}/{}", u.trim_start_matches('/'))
                        }
                        _ => GCP_PAGE_URL.to_string(),
                    };

                    worst = Some((
                        rank,
                        ProviderHealth {
                            level,
                            description,
                            status_url,
                            checked_at: self.now,
                        },
                    ));
                }
                Ok(worst)
            }
        }

        deserializer.deserialize_seq(SeqVisitor { now: self.now })
    }
}

/// Parse Google Cloud's `incidents.json` feed in streaming O(1) memory, surfacing any active
/// Gemini / Vertex AI incident.
pub fn parse_gcp_incidents_bytes(raw: &[u8], now: DateTime<Utc>) -> Option<ProviderHealth> {
    let mut de = serde_json::Deserializer::from_slice(raw);
    let worst = de::DeserializeSeed::deserialize(WorstActiveGcpSeed { now }, &mut de).ok()?;

    Some(worst.map(|(_, h)| h).unwrap_or(ProviderHealth {
        level: IncidentLevel::Operational,
        description: "All Google AI systems operational".to_string(),
        status_url: GCP_PAGE_URL.to_string(),
        checked_at: now,
    }))
}

/// Parse Google Cloud's `incidents.json` feed from a `&str`.
#[cfg(test)]
pub fn parse_gcp_incidents(raw: &str, now: DateTime<Utc>) -> Option<ProviderHealth> {
    parse_gcp_incidents_bytes(raw.as_bytes(), now)
}

fn is_google_ai_incident(inc: &GcpIncident) -> bool {
    let matches_ai = |text: &str| {
        contains_ascii_icase(text, "gemini")
            || contains_ascii_icase(text, "vertex ai")
            || contains_ascii_icase(text, "generative ai")
            || contains_ascii_icase(text, "ai studio")
            || contains_ascii_icase(text, "antigravity")
            || contains_ascii_icase(text, "ai platform")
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
