use crate::auth::antigravity::{agy_command, find_agy_binary};
use crate::models::{
    AuthSource, ProviderId, ProviderSnapshot, ProviderStatus, UsageBucket, WindowKind,
};
use crate::net::contains_ascii_icase;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Deserialize)]
struct AgyRoot {
    command: Option<AgyCommand>,
    data: Option<AgyData>,
    groups: Option<Vec<AgyGroup>>,
}

#[derive(Debug, Deserialize)]
struct AgyCommand {
    status: Option<String>,
    error: Option<String>,
    data: Option<AgyData>,
}

#[derive(Debug, Deserialize)]
struct AgyData {
    plan: Option<String>,
    account: Option<String>,
    email: Option<String>,
    groups: Option<Vec<AgyGroup>>,
}

#[derive(Debug, Deserialize)]
struct AgyGroup {
    id: Option<String>,
    description: Option<String>,
    name: Option<String>,
    buckets: Option<Vec<AgyBucket>>,
}

#[derive(Debug, Deserialize)]
struct AgyBucket {
    id: Option<String>,
    label: Option<String>,
    remaining_fraction: Option<f64>,
    used_fraction: Option<f64>,
    remaining_percent: Option<f64>,
    reset_time: Option<String>,
    resets_at: Option<String>,
}

pub async fn fetch(custom_binary: Option<&str>, include_partner_pool: bool) -> ProviderSnapshot {
    let Some(binary) = find_agy_binary(custom_binary) else {
        return ProviderSnapshot::auth_required(ProviderId::Antigravity, "Antigravity CLI (`agy`) not found. Install `agy` and run `agy login` (or set binary path in Settings).");
    };

    let output = tokio::time::timeout(
        Duration::from_secs(20),
        // Without kill_on_drop, a hung `agy` would outlive the timeout and pile up every poll.
        agy_command(&binary)
            .args(["usage", "--json"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await;

    let output = match output {
        Ok(Ok(out)) => out,
        Ok(Err(err)) => {
            return error_snapshot(format!("Failed to execute `agy usage --json`: {err}"));
        }
        Err(_) => {
            return error_snapshot("`agy usage --json` timed out after 20s".to_string());
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    if !output.status.success() {
        let combined = format!("{stderr} {stdout}").to_lowercase();
        if combined.contains("login")
            || combined.contains("sign in")
            || combined.contains("not signed in")
            || combined.contains("unauthenticated")
            || combined.contains("auth")
        {
            return ProviderSnapshot::auth_required(ProviderId::Antigravity, "Antigravity CLI is not signed in. Click Sign In to authenticate via browser.");
        }
        let msg = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("`agy usage --json` exited with {}", output.status)
        };
        return error_snapshot(msg);
    }

    match parse_agy_usage_json(&stdout, binary.display().to_string(), include_partner_pool) {
        Ok(snapshot) => snapshot,
        Err(err) => error_snapshot(err),
    }
}

pub fn parse_agy_usage_json(
    raw: &str,
    binary_display: String,
    include_partner_pool: bool,
) -> Result<ProviderSnapshot, String> {
    // Some CLI builds print log lines before JSON; locate the first `{`.
    let json_slice = raw
        .find('{')
        .map(|idx| &raw[idx..])
        .ok_or_else(|| "Unexpected non-JSON output from `agy usage --json`".to_string())?;

    let root: AgyRoot = serde_json::from_str(json_slice)
        .map_err(|e| format!("Failed to parse `agy usage --json`: {e}"))?;

    if let Some(cmd) = &root.command
        && let Some(status) = &cmd.status
            && !status.eq_ignore_ascii_case("SUCCESS") && !status.eq_ignore_ascii_case("OK") {
                let err_msg = cmd
                    .error
                    .clone()
                    .unwrap_or_else(|| format!("Antigravity returned status: {status}"));
                let lower = err_msg.to_lowercase();
                if lower.contains("auth") || lower.contains("login") || lower.contains("sign in") {
                    return Ok(ProviderSnapshot::auth_required(ProviderId::Antigravity, err_msg));
                }
                return Err(err_msg);
            }

    let data = root.command.and_then(|c| c.data).or(root.data);
    let plan_name = data.as_ref().and_then(|d| d.plan.clone());
    let account_label = data
        .as_ref()
        .and_then(|d| d.email.clone().or_else(|| d.account.clone()));
    let groups = data
        .and_then(|d| d.groups)
        .or(root.groups)
        .unwrap_or_default();

    let mut buckets = Vec::new();
    for group in groups {
        let is_partner = is_third_party_partner_group(&group);
        if is_partner && !include_partner_pool {
            continue;
        }
        let group_title = if is_partner {
            "Partner".to_string()
        } else {
            short_group_name(
                group.id.as_deref(),
                group.name.as_deref().or(group.description.as_deref()),
            )
        };
        for b in group.buckets.unwrap_or_default() {
            let bucket_id = b.id.as_deref().or(b.label.as_deref()).unwrap_or("quota");
            let window = parse_window_kind(bucket_id);
            let reset_str = b.reset_time.as_deref().or(b.resets_at.as_deref());
            let resets_at = reset_str
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.with_timezone(&Utc));

            let label = format!("{} · {}", group_title, window.display_label());
            let bucket = if let Some(rem_frac) = b.remaining_fraction {
                UsageBucket::from_remaining_fraction(
                    label,
                    Some(group_title.clone()),
                    window,
                    rem_frac,
                    resets_at,
                )
            } else if let Some(used_frac) = b.used_fraction {
                UsageBucket::from_remaining_fraction(
                    label,
                    Some(group_title.clone()),
                    window,
                    1.0 - used_frac,
                    resets_at,
                )
            } else if let Some(rem_pct) = b.remaining_percent {
                UsageBucket::from_remaining_fraction(
                    label,
                    Some(group_title.clone()),
                    window,
                    rem_pct / 100.0,
                    resets_at,
                )
            } else {
                continue;
            };
            buckets.push(bucket);
        }
    }

    Ok(ProviderSnapshot {
        provider: ProviderId::Antigravity,
        status: ProviderStatus::Connected,
        auth_source: Some(AuthSource::CliSession(binary_display)),
        plan_name,
        account_label,
        buckets,
        credits: None,
        is_throttled: false,
        reset_credits: None,
        poll_latency_ms: None,
        backoff_until: None,
        last_updated: Some(Utc::now()),
        last_error: None,
    })
}

fn is_third_party_partner_group(group: &AgyGroup) -> bool {
    let fields = [
        group.id.as_deref(),
        group.name.as_deref(),
        group.description.as_deref(),
    ];
    fields.into_iter().flatten().any(|text| {
        contains_ascii_icase(text, "third-party")
            || contains_ascii_icase(text, "third_party")
            || contains_ascii_icase(text, "3rd-party")
            || contains_ascii_icase(text, "partner")
            || contains_ascii_icase(text, "claude")
            || contains_ascii_icase(text, "gpt")
    })
}

fn short_group_name(id: Option<&str>, desc: Option<&str>) -> String {
    if let Some(id_val) = id
        && contains_ascii_icase(id_val, "gemini")
    {
        return "Gemini".to_string();
    }
    if let Some(d) = desc {
        if let Some((prefix, _)) = d.split_once('(') {
            return prefix.trim().to_string();
        }
        return d.trim().to_string();
    }
    id.unwrap_or("Quota").to_string()
}

fn parse_window_kind(id: &str) -> WindowKind {
    // Check longer windows first so a version number ("gemini-2.5-weekly") isn't read as "5-hour".
    if contains_ascii_icase(id, "week")
        || contains_ascii_icase(id, "7d")
        || contains_ascii_icase(id, "seven")
    {
        WindowKind::Weekly
    } else if contains_ascii_icase(id, "month") || contains_ascii_icase(id, "30d") {
        WindowKind::Monthly
    } else if contains_ascii_icase(id, "day")
        || contains_ascii_icase(id, "daily")
        || contains_ascii_icase(id, "24h")
    {
        WindowKind::Daily
    } else if id.contains('5') || contains_ascii_icase(id, "five") {
        WindowKind::FiveHour
    } else if contains_ascii_icase(id, "hour") || id.eq_ignore_ascii_case("1h") {
        WindowKind::Hourly
    } else {
        WindowKind::Custom(id.to_string())
    }
}

fn error_snapshot(msg: String) -> ProviderSnapshot {
    ProviderSnapshot::error(ProviderId::Antigravity, None, msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_kind_ignores_model_version_digits() {
        assert_eq!(parse_window_kind("gemini-2.5-weekly"), WindowKind::Weekly);
        assert_eq!(parse_window_kind("gemini-2.5-daily"), WindowKind::Daily);
        assert_eq!(parse_window_kind("five-hour"), WindowKind::FiveHour);
        assert_eq!(parse_window_kind("5h"), WindowKind::FiveHour);
        assert_eq!(parse_window_kind("hourly"), WindowKind::Hourly);
    }

    #[test]
    fn parses_agy_usage_json_response() {
        let sample = r#"{
          "command": {
            "status": "SUCCESS",
            "data": {
              "groups": [
                {
                  "id": "gemini-models",
                  "description": "Gemini Models (5-hour + weekly)",
                  "buckets": [
                    {
                      "id": "five-hour",
                      "remaining_fraction": 0.9463,
                      "reset_time": "2026-12-22T12:15:00Z"
                    },
                    {
                      "id": "weekly",
                      "remaining_fraction": 0.9172,
                      "reset_time": "2026-12-25T08:00:00Z"
                    }
                  ]
                },
                {
                  "id": "third-party-models",
                  "description": "Shared Claude & GPT models (5-hour + weekly)",
                  "buckets": [
                    {
                      "id": "five-hour",
                      "remaining_fraction": 1.0,
                      "reset_time": "1970-01-01T00:00:00Z"
                    }
                  ]
                }
              ]
            }
          }
        }"#;

        let snap = parse_agy_usage_json(sample, "agy".to_string(), false).unwrap();
        assert_eq!(snap.status, ProviderStatus::Connected);
        // Third-party ("Claude & GPT models") group should be filtered out by default.
        assert_eq!(snap.buckets.len(), 2);
        assert_eq!(snap.buckets[0].window, WindowKind::FiveHour);
        assert!((snap.buckets[0].remaining_percent - 94.63).abs() < 0.05);
        assert_eq!(snap.buckets[1].window, WindowKind::Weekly);

        let snap_with_partner = parse_agy_usage_json(sample, "agy".to_string(), true).unwrap();
        assert_eq!(snap_with_partner.buckets.len(), 3);
        assert_eq!(snap_with_partner.buckets[2].label, "Partner · 5-Hour");
    }
}
