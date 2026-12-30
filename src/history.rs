use crate::models::{ProviderId, ProviderSnapshot, StackStr, UsageBucket, WindowKind};
use chrono::{DateTime, Datelike, Local, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const MAX_SAMPLES_PER_BUCKET: usize = 60;
const MIN_SAMPLE_SPACING_SECS: i64 = 45;
const MAX_LOOKBACK_SECS: i64 = 3 * 3600; // Analyze burn rate over up to the last 3 hours
/// Steady-state daily share of a 7-day rolling budget (100 / 7 ≈ 14.29%).
pub const STEADY_DAILY_WEEKLY_BUDGET_PCT: f64 = 100.0 / 7.0;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DailyAnchor {
    /// Local calendar day ordinal (`NaiveDate::num_days_from_ce()`).
    pub day_ordinal: i32,
    /// Remaining % at the start of this local day (or immediately after a mid-day reset).
    pub start_remaining_percent: f32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct UsageSample {
    pub timestamp: i64,
    pub remaining_percent: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BurnForecast {
    /// At current burn rate, quota will hit 0% before the window resets.
    DepletesBeforeReset {
        eta_secs: i64,
        rate_per_hour: f64,
    },
    /// At current burn rate, quota will survive until reset with `projected_remaining` left.
    SafeUntilReset {
        projected_remaining: f64,
        rate_per_hour: f64,
    },
}

impl BurnForecast {
    pub fn short_text(&self) -> String {
        match self {
            BurnForecast::DepletesBeforeReset { eta_secs, .. } => {
                format!("Empty in ~{} at current pace", format_duration_short(*eta_secs))
            }
            BurnForecast::SafeUntilReset {
                projected_remaining,
                rate_per_hour,
            } => {
                format!(
                    "~{:.0}%/h burn · ~{:.0}% left at reset",
                    rate_per_hour, projected_remaining
                )
            }
        }
    }

    pub fn compact_badge_stack(&self) -> StackStr<24> {
        let mut out = StackStr::<24>::new();
        match self {
            BurnForecast::DepletesBeforeReset { eta_secs, .. } => {
                let _ = out.write_str("Empty ~");
                write_duration_short(*eta_secs, &mut out);
            }
            BurnForecast::SafeUntilReset { rate_per_hour, .. } => {
                let _ = write!(out, "~{:.0}%/h", rate_per_hour);
            }
        }
        out
    }

    pub fn is_warning(&self) -> bool {
        matches!(self, BurnForecast::DepletesBeforeReset { .. })
    }
}

/// Rolling usage history per provider bucket for sparklines and burn-rate ETA forecasting.
/// Nested by `ProviderId` -> bucket label so hot-path lookups take `&str` with zero heap allocations.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageHistory {
    pub by_provider: BTreeMap<ProviderId, BTreeMap<String, Vec<UsageSample>>>,
    /// Start-of-day remaining % anchors for weekly buckets so we can measure today's share of 7d budget.
    pub daily_anchors: BTreeMap<ProviderId, BTreeMap<String, DailyAnchor>>,
}

impl UsageHistory {
    /// Append samples from a provider snapshot. Returns `true` if any new sample was recorded.
    pub fn record_snapshot(&mut self, snap: &ProviderSnapshot, now: DateTime<Utc>) -> bool {
        if snap.buckets.is_empty() {
            return false;
        }
        let ts = now.timestamp();
        let today_ord = now.with_timezone(&Local).date_naive().num_days_from_ce();
        let mut recorded = false;
        let provider_map = self.by_provider.entry(snap.provider).or_default();
        let anchor_map = self.daily_anchors.entry(snap.provider).or_default();

        for bucket in &snap.buckets {
            let rem_f32 = bucket.remaining_percent as f32;

            if bucket.window == WindowKind::Weekly && !bucket.window_inactive {
                match anchor_map.get_mut(bucket.label.as_str()) {
                    Some(anchor) if anchor.day_ordinal == today_ord => {
                        // Reset jump mid-day -> re-anchor to post-reset level.
                        if rem_f32 - anchor.start_remaining_percent > 12.0 {
                            anchor.start_remaining_percent = rem_f32;
                            recorded = true;
                        }
                    }
                    _ => {
                        anchor_map.insert(
                            bucket.label.clone(),
                            DailyAnchor {
                                day_ordinal: today_ord,
                                start_remaining_percent: rem_f32,
                            },
                        );
                        recorded = true;
                    }
                }
            }

            let entry = if let Some(existing) = provider_map.get_mut(bucket.label.as_str()) {
                existing
            } else {
                provider_map
                    .entry(bucket.label.clone())
                    .or_insert_with(|| Vec::with_capacity(16))
            };

            if let Some(last) = entry.last() {
                let dt = ts - last.timestamp;
                let dp = (rem_f32 - last.remaining_percent).abs();
                if dt < MIN_SAMPLE_SPACING_SECS && dp < 1.5 {
                    continue;
                }
            }

            entry.push(UsageSample {
                timestamp: ts,
                remaining_percent: rem_f32,
            });
            recorded = true;

            if entry.len() > MAX_SAMPLES_PER_BUCKET {
                let excess = entry.len() - MAX_SAMPLES_PER_BUCKET;
                entry.drain(0..excess);
            }
        }
        recorded
    }

    /// Return how many percentage points of a Weekly bucket have been burned since local midnight,
    /// using a precomputed `today_ord` to avoid repeated OS timezone lookups in hot render loops.
    pub fn weekly_burn_today_for_day(
        &self,
        provider: ProviderId,
        bucket: &UsageBucket,
        today_ord: i32,
    ) -> Option<f64> {
        if bucket.window != WindowKind::Weekly || bucket.window_inactive {
            return None;
        }
        if let Some(anchor) = self
            .daily_anchors
            .get(&provider)
            .and_then(|m| m.get(bucket.label.as_str()))
            && anchor.day_ordinal == today_ord
        {
            let burned = (anchor.start_remaining_percent as f64) - bucket.remaining_percent;
            if burned >= 0.5 {
                return Some(burned);
            }
        }
        None
    }

    /// Return how many percentage points of a Weekly bucket have been burned since local midnight.
    #[cfg(test)]
    pub fn weekly_burn_today(
        &self,
        provider: ProviderId,
        bucket: &UsageBucket,
        now: DateTime<Utc>,
    ) -> Option<f64> {
        let today_ord = now.with_timezone(&Local).date_naive().num_days_from_ce();
        self.weekly_burn_today_for_day(provider, bucket, today_ord)
    }

    /// Zero-allocation lookup of recorded samples for a provider bucket.
    #[inline]
    pub fn samples_for(&self, provider: ProviderId, label: &str) -> &[UsageSample] {
        self.by_provider
            .get(&provider)
            .and_then(|m| m.get(label))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Estimate burn rate (%/hour) and time-to-depletion from samples since the most recent reset.
    pub fn forecast(
        &self,
        provider: ProviderId,
        bucket: &UsageBucket,
        now: DateTime<Utc>,
    ) -> Option<BurnForecast> {
        if bucket.window_inactive || bucket.remaining_percent <= 0.1 {
            return None;
        }
        let reset = bucket.resets_at?;
        let secs_to_reset = reset.signed_duration_since(now).num_seconds();
        if secs_to_reset <= 60 {
            return None;
        }

        let samples = self.samples_for(provider, &bucket.label);
        if samples.len() < 2 {
            return None;
        }

        // Only look at samples within MAX_LOOKBACK_SECS and AFTER the most recent reset jump.
        let cutoff_ts = now.timestamp() - MAX_LOOKBACK_SECS;
        let mut start_idx = samples
            .iter()
            .position(|s| s.timestamp >= cutoff_ts)
            .unwrap_or(samples.len().saturating_sub(2));

        // Walk backward to detect any upward reset jump (> 12% increase).
        for i in (start_idx + 1..samples.len()).rev() {
            if samples[i].remaining_percent - samples[i - 1].remaining_percent > 12.0 {
                start_idx = i;
                break;
            }
        }

        let window = &samples[start_idx..];
        if window.len() < 2 {
            return None;
        }

        let first = window.first()?;
        let last = window.last()?;
        let dt_secs = last.timestamp - first.timestamp;
        if dt_secs < 120 {
            // Need at least 2 minutes of span for a meaningful burn rate.
            return None;
        }

        let burned = (first.remaining_percent - last.remaining_percent) as f64;
        if burned <= 0.5 {
            // Effectively idle — don't show a noisy forecast.
            return None;
        }

        let rate_per_sec = burned / (dt_secs as f64);
        let rate_per_hour = rate_per_sec * 3600.0;
        let eta_secs = (bucket.remaining_percent / rate_per_sec).round() as i64;

        if eta_secs < secs_to_reset {
            Some(BurnForecast::DepletesBeforeReset {
                eta_secs: eta_secs.max(60),
                rate_per_hour,
            })
        } else {
            let projected_burn = rate_per_sec * (secs_to_reset as f64);
            let projected_remaining = (bucket.remaining_percent - projected_burn).clamp(0.0, 100.0);
            Some(BurnForecast::SafeUntilReset {
                projected_remaining,
                rate_per_hour,
            })
        }
    }
}

fn write_duration_short<const N: usize>(secs: i64, out: &mut StackStr<N>) {
    let s = secs.max(60);
    let days = s / 86_400;
    let hours = (s % 86_400) / 3_600;
    let mins = (s % 3_600) / 60;
    if days > 0 {
        let _ = write!(out, "{days}d {hours}h");
    } else if hours > 0 {
        let _ = write!(out, "{hours}h {mins:02}m");
    } else {
        let _ = write!(out, "{mins}m");
    }
}

fn format_duration_short(secs: i64) -> String {
    let mut out = StackStr::<16>::new();
    write_duration_short(secs, &mut out);
    out.as_str().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ProviderStatus, WindowKind};
    use chrono::Duration;

    fn make_snap(rem: f64, reset_in_mins: i64, now: DateTime<Utc>) -> ProviderSnapshot {
        ProviderSnapshot {
            provider: ProviderId::Claude,
            status: ProviderStatus::Connected,
            auth_source: None,
            plan_name: None,
            account_label: None,
            buckets: vec![UsageBucket::from_remaining_fraction(
                "5-Hour Session",
                None,
                WindowKind::FiveHour,
                rem / 100.0,
                Some(now + Duration::minutes(reset_in_mins)),
            )],
            credits: None,
            is_throttled: false,
            reset_credits: None,
            poll_latency_ms: None,
            backoff_until: None,
            last_updated: Some(now),
            last_error: None,
        }
    }

    #[test]
    fn forecasts_depletion_before_reset_when_burning_fast() {
        let base = Utc::now();
        let mut hist = UsageHistory::default();
        assert!(hist.record_snapshot(
            &make_snap(60.0, 210, base - Duration::minutes(30)),
            base - Duration::minutes(30)
        ));
        let latest = make_snap(40.0, 180, base);
        assert!(hist.record_snapshot(&latest, base));

        let forecast = hist
            .forecast(ProviderId::Claude, &latest.buckets[0], base)
            .expect("should produce forecast");
        assert!(forecast.is_warning());
        match forecast {
            BurnForecast::DepletesBeforeReset {
                eta_secs,
                rate_per_hour,
            } => {
                assert!((rate_per_hour - 40.0).abs() < 1.0);
                assert!((eta_secs - 3600).abs() < 120);
            }
            _ => panic!("expected DepletesBeforeReset"),
        }
    }

    #[test]
    fn ignores_samples_before_reset_jump() {
        let base = Utc::now();
        let mut hist = UsageHistory::default();
        hist.record_snapshot(
            &make_snap(15.0, 10, base - Duration::minutes(40)),
            base - Duration::minutes(40),
        );
        hist.record_snapshot(
            &make_snap(95.0, 290, base - Duration::minutes(20)),
            base - Duration::minutes(20),
        );
        let latest = make_snap(90.0, 270, base);
        hist.record_snapshot(&latest, base);

        let forecast = hist
            .forecast(ProviderId::Claude, &latest.buckets[0], base)
            .expect("should produce forecast after reset");
        assert!(!forecast.is_warning());
        match forecast {
            BurnForecast::SafeUntilReset {
                projected_remaining,
                rate_per_hour,
            } => {
                assert!((rate_per_hour - 15.0).abs() < 1.0);
                assert!(projected_remaining > 15.0 && projected_remaining < 35.0);
            }
            _ => panic!("expected SafeUntilReset"),
        }
    }

    #[test]
    fn tracks_daily_share_of_weekly_budget_and_reanchors_after_reset() {
        let now = Utc::now();
        let mut hist = UsageHistory::default();

        let make_weekly = |rem: f64| ProviderSnapshot {
            provider: ProviderId::Claude,
            status: ProviderStatus::Connected,
            auth_source: None,
            plan_name: None,
            account_label: None,
            buckets: vec![UsageBucket::from_remaining_fraction(
                "Weekly All Models",
                None,
                WindowKind::Weekly,
                rem / 100.0,
                Some(now + Duration::hours(90)),
            )],
            credits: None,
            is_throttled: false,
            reset_credits: None,
            poll_latency_ms: None,
            backoff_until: None,
            last_updated: Some(now),
            last_error: None,
        };

        let s1 = make_weekly(82.0);
        hist.record_snapshot(&s1, now - Duration::hours(2));
        let s2 = make_weekly(64.0);
        hist.record_snapshot(&s2, now - Duration::hours(1));

        let burned = hist
            .weekly_burn_today(ProviderId::Claude, &s2.buckets[0], now)
            .expect("should report today's weekly burn");
        assert!((burned - 18.0).abs() < 0.1);

        // Weekly reset jumps back to 100% -> anchor resets and subsequent burn counts from 100%
        let s3 = make_weekly(100.0);
        hist.record_snapshot(&s3, now - Duration::minutes(15));
        let s4 = make_weekly(96.0);
        hist.record_snapshot(&s4, now);
        let post_reset = hist
            .weekly_burn_today(ProviderId::Claude, &s4.buckets[0], now)
            .expect("should report post-reset burn");
        assert!((post_reset - 4.0).abs() < 0.1);
    }
}
