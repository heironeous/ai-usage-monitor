use crate::history::UsageHistory;
use crate::status::ProviderHealth;
use crate::telemetry::ProviderTelemetry;
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::fmt::{self, Write as _};
use std::sync::{Arc, RwLock};

/// Stack-allocated UTF-8 string for zero-heap formatting of percentages, countdowns, and timers.
#[derive(Debug, Clone, Copy)]
pub struct StackStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackStr<N> {
    #[inline]
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        // Safety: only valid UTF-8 bytes from `&str` are ever written via `fmt::Write`.
        unsafe { std::str::from_utf8_unchecked(&self.buf[..self.len]) }
    }
}

impl<const N: usize> fmt::Write for StackStr<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let avail = N.saturating_sub(self.len);
        let to_copy = bytes.len().min(avail);
        // Ensure we never split a multi-byte UTF-8 char if truncated
        let mut safe_len = to_copy;
        while safe_len > 0 && !s.is_char_boundary(safe_len) {
            safe_len -= 1;
        }
        self.buf[self.len..self.len + safe_len].copy_from_slice(&bytes[..safe_len]);
        self.len += safe_len;
        Ok(())
    }
}

/// Supported AI subscription providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    Antigravity,
    Claude,
    ChatGpt,
}

impl ProviderId {
    pub const ALL: [ProviderId; 3] = [
        ProviderId::Antigravity,
        ProviderId::Claude,
        ProviderId::ChatGpt,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        match self {
            ProviderId::Antigravity => 0,
            ProviderId::Claude => 1,
            ProviderId::ChatGpt => 2,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            ProviderId::Antigravity => "Antigravity",
            ProviderId::Claude => "Claude",
            ProviderId::ChatGpt => "ChatGPT",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            ProviderId::Antigravity => "AGY",
            ProviderId::Claude => "CLD",
            ProviderId::ChatGpt => "GPT",
        }
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

/// Time window classification for a usage limit bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowKind {
    Hourly,
    FiveHour,
    Daily,
    Weekly,
    Monthly,
    Custom(String),
}

impl WindowKind {
    pub fn short_label(&self) -> &str {
        match self {
            WindowKind::Hourly => "1h",
            WindowKind::FiveHour => "5h",
            WindowKind::Daily => "24h",
            WindowKind::Weekly => "7d",
            WindowKind::Monthly => "30d",
            WindowKind::Custom(s) => s.as_str(),
        }
    }

    pub fn display_label(&self) -> &str {
        match self {
            WindowKind::Hourly => "Hourly",
            WindowKind::FiveHour => "5-Hour",
            WindowKind::Daily => "Daily",
            WindowKind::Weekly => "Weekly",
            WindowKind::Monthly => "Monthly",
            WindowKind::Custom(s) => s.as_str(),
        }
    }

    /// Duration of this rolling window in seconds, when well-defined (used for pacing ticks).
    pub fn duration_secs(&self) -> Option<i64> {
        match self {
            WindowKind::Hourly => Some(3_600),
            WindowKind::FiveHour => Some(18_000),
            WindowKind::Daily => Some(86_400),
            WindowKind::Weekly => Some(604_800),
            WindowKind::Monthly => Some(2_592_000),
            WindowKind::Custom(_) => None,
        }
    }

    /// Classify a rolling window length in seconds into a human-friendly WindowKind.
    pub fn from_seconds(secs: i64) -> Self {
        match secs {
            0..=5400 => WindowKind::Hourly,
            5401..=25200 => WindowKind::FiveHour,
            25201..=129600 => WindowKind::Daily,
            129601..=691200 => WindowKind::Weekly,
            691201..=2764800 => WindowKind::Monthly,
            other => {
                let hours = other / 3600;
                if hours >= 24 {
                    WindowKind::Custom(format!("{}d", hours / 24))
                } else {
                    WindowKind::Custom(format!("{}h", hours.max(1)))
                }
            }
        }
    }
}

/// A single rate-limit / quota bucket belonging to a provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageBucket {
    /// Display name (e.g. "Gemini Models · 5-Hour", "Session (5h)", "Weekly All Models")
    pub label: String,
    /// Optional model group (e.g. "Gemini", "3rd-Party", "Sonnet", "Opus", "Codex")
    pub group: Option<String>,
    /// Window type (Hourly, 5-Hour, Weekly, etc.)
    pub window: WindowKind,
    /// Remaining capacity from 0.0 (exhausted) to 100.0 (full).
    pub remaining_percent: f64,
    /// Used capacity from 0.0 to 100.0.
    pub used_percent: f64,
    /// Exact UTC timestamp when this bucket resets, if active/known.
    pub resets_at: Option<DateTime<Utc>>,
    /// Whether the window is currently inactive/unstarted (100% remaining, no active timer).
    pub window_inactive: bool,
}

impl UsageBucket {
    pub fn from_remaining_fraction(
        label: impl Into<String>,
        group: Option<String>,
        window: WindowKind,
        remaining_fraction: f64,
        resets_at: Option<DateTime<Utc>>,
    ) -> Self {
        let clamped_rem = (remaining_fraction * 100.0).clamp(0.0, 100.0);
        let used = (100.0 - clamped_rem).clamp(0.0, 100.0);
        let window_inactive = resets_at.map(|t| t.timestamp() <= 0).unwrap_or(false);
        let effective_reset = if window_inactive { None } else { resets_at };
        Self {
            label: label.into(),
            group,
            window,
            remaining_percent: clamped_rem,
            used_percent: used,
            resets_at: effective_reset,
            window_inactive,
        }
    }

    pub fn from_used_percent(
        label: impl Into<String>,
        group: Option<String>,
        window: WindowKind,
        used_percent: f64,
        resets_at: Option<DateTime<Utc>>,
    ) -> Self {
        let clamped_used = used_percent.clamp(0.0, 100.0);
        let remaining = (100.0 - clamped_used).clamp(0.0, 100.0);
        let window_inactive = resets_at.map(|t| t.timestamp() <= 0).unwrap_or(false);
        let effective_reset = if window_inactive { None } else { resets_at };
        Self {
            label: label.into(),
            group,
            window,
            remaining_percent: remaining,
            used_percent: clamped_used,
            resets_at: effective_reset,
            window_inactive,
        }
    }

    /// Zero-allocation stack-formatted countdown for hot render loops.
    pub fn countdown_stack(&self, now: DateTime<Utc>) -> StackStr<24> {
        let mut out = StackStr::<24>::new();
        if self.window_inactive {
            let _ = out.write_str("Ready");
            return out;
        }
        let Some(reset) = self.resets_at else {
            let _ = out.write_str("—");
            return out;
        };
        let total_secs = reset.signed_duration_since(now).num_seconds();
        if total_secs <= 0 {
            let _ = out.write_str("Resetting…");
            return out;
        }
        let days = total_secs / 86_400;
        let hours = (total_secs % 86_400) / 3_600;
        let mins = (total_secs % 3_600) / 60;
        if days > 0 {
            let _ = write!(out, "{}d {}h", days, hours);
        } else if hours > 0 {
            let _ = write!(out, "{}h {:02}m", hours, mins);
        } else if mins > 0 {
            let _ = write!(out, "{}m", mins);
        } else {
            let _ = out.write_str("<1m");
        }
        out
    }

    /// Format remaining time until reset as a concise human-readable countdown.
    pub fn countdown_text(&self, now: DateTime<Utc>) -> String {
        self.countdown_stack(now).as_str().to_string()
    }

    /// Percentage of the rolling window's time still remaining (0.0..=100.0).
    /// Useful for drawing a steady-burn pacing marker on the remaining-quota bar:
    /// if remaining_percent > time_remaining_percent, you're burning slower than steady pace.
    pub fn time_remaining_percent(&self, now: DateTime<Utc>) -> Option<f64> {
        if self.window_inactive {
            return None;
        }
        let reset = self.resets_at?;
        let window_secs = self.window.duration_secs()? as f64;
        if window_secs <= 0.0 {
            return None;
        }
        let rem_secs = reset.signed_duration_since(now).num_seconds().max(0) as f64;
        Some(((rem_secs / window_secs) * 100.0).clamp(0.0, 100.0))
    }

    /// Human-readable pacing status comparing remaining quota vs remaining window time.
    pub fn pacing_summary(&self, now: DateTime<Utc>) -> Option<String> {
        let time_rem = self.time_remaining_percent(now)?;
        let diff = self.remaining_percent - time_rem;
        if diff.abs() < 4.0 {
            Some(format!("On pace ({:.0}% window time left)", time_rem))
        } else if diff > 0.0 {
            Some(format!(
                "Under pace (+{:.0}% buffer · {:.0}% time left)",
                diff, time_rem
            ))
        } else {
            Some(format!(
                "Burning fast ({:.0}% vs {:.0}% time left)",
                self.remaining_percent, time_rem
            ))
        }
    }

    /// Format the exact local reset timestamp using a caller-supplied `now_local` to avoid
    /// repeated OS clock/timezone lookups per bucket per frame.
    pub fn reset_local_text_at(&self, now_local: DateTime<Local>) -> Option<String> {
        if self.window_inactive {
            return Some("Starts on next prompt".to_string());
        }
        self.resets_at.map(|utc| {
            let local: DateTime<Local> = utc.with_timezone(&Local);
            if local.date_naive() == now_local.date_naive() {
                local.format("Today %H:%M").to_string()
            } else {
                local.format("%a %b %d %H:%M").to_string()
            }
        })
    }
}

/// Optional credit/overage summary when a plan reports extra credits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreditsInfo {
    pub label: String,
    pub detail: String,
    /// Optional 0.0..=100.0 utilization when a cap/limit is known (e.g. Claude Extra Usage).
    #[serde(default)]
    pub used_percent: Option<f64>,
    /// True when the account is actively spending paid overage credits beyond included quota.
    #[serde(default)]
    pub is_overage: bool,
}

/// Banked manual rate-limit reset credits (e.g. ChatGPT WHAM reset credits).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetCreditsInfo {
    pub available_count: u32,
    pub next_expires_at: Option<DateTime<Utc>>,
}

impl ResetCreditsInfo {
    pub fn summary_text(&self, now: DateTime<Utc>) -> String {
        let noun = if self.available_count == 1 {
            "reset"
        } else {
            "resets"
        };
        if let Some(exp) = self.next_expires_at {
            let secs = exp.signed_duration_since(now).num_seconds();
            if secs > 0 {
                let days = secs / 86_400;
                let hours = (secs % 86_400) / 3_600;
                let exp_str = if days > 0 {
                    format!("{days}d {hours}h")
                } else if hours > 0 {
                    format!("{hours}h")
                } else {
                    format!("{}m", (secs / 60).max(1))
                };
                return format!("{} {noun} banked · next exp {exp_str}", self.available_count);
            }
        }
        format!("{} {noun} banked", self.available_count)
    }
}

/// How credentials were obtained for a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthSource {
    CliSession(String),
    BrowserOAuth,
    ManualToken,
    Demo,
}

impl AuthSource {
    pub fn short_badge(&self) -> &'static str {
        match self {
            AuthSource::CliSession(_) => "CLI",
            AuthSource::BrowserOAuth => "OAuth",
            AuthSource::ManualToken => "Token",
            AuthSource::Demo => "Demo",
        }
    }
}

/// Current operational state for a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderStatus {
    /// Successfully loaded usage limits.
    Connected,
    /// Fetching right now (previous buckets may still be shown).
    Refreshing,
    /// No local CLI session or saved OAuth token found — prompt user to sign in.
    AuthRequired(String),
    /// Connected previously, hit temporary error (e.g. network / 429 rate limit).
    Error(String),
    /// Disabled by user in settings.
    Disabled,
}

/// Full usage snapshot for a single provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderSnapshot {
    pub provider: ProviderId,
    pub status: ProviderStatus,
    pub auth_source: Option<AuthSource>,
    pub plan_name: Option<String>,
    pub account_label: Option<String>,
    pub buckets: Vec<UsageBucket>,
    pub credits: Option<CreditsInfo>,
    /// True when the provider explicitly reports requests are currently blocked / limit reached.
    #[serde(default)]
    pub is_throttled: bool,
    /// Optional banked rate-limit reset credits (e.g. ChatGPT WHAM).
    #[serde(default)]
    pub reset_credits: Option<ResetCreditsInfo>,
    /// Round-trip latency of the most recent fetch attempt in milliseconds.
    #[serde(default)]
    pub poll_latency_ms: Option<u64>,
    /// When set and in the future, scheduled polling is paused (e.g. after HTTP 429).
    #[serde(default)]
    pub backoff_until: Option<DateTime<Utc>>,
    pub last_updated: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
}

impl ProviderSnapshot {
    /// Snapshot carrying only a status, with no usage data.
    pub fn with_status(provider: ProviderId, status: ProviderStatus) -> Self {
        Self {
            provider,
            status,
            auth_source: None,
            plan_name: None,
            account_label: None,
            buckets: Vec::new(),
            credits: None,
            is_throttled: false,
            reset_credits: None,
            poll_latency_ms: None,
            backoff_until: None,
            last_updated: None,
            last_error: None,
        }
    }

    pub fn initial(provider: ProviderId) -> Self {
        Self::with_status(provider, ProviderStatus::Refreshing)
    }

    pub fn auth_required(provider: ProviderId, msg: impl Into<String>) -> Self {
        Self::with_status(provider, ProviderStatus::AuthRequired(msg.into()))
    }

    /// The provider rejected credentials that were found in `source`.
    pub fn auth_rejected(provider: ProviderId, source: AuthSource, msg: String) -> Self {
        Self {
            auth_source: Some(source),
            last_error: Some(msg.clone()),
            ..Self::auth_required(provider, msg)
        }
    }

    /// A temporary failure; any previously known usage stays visible.
    pub fn error(provider: ProviderId, source: Option<AuthSource>, msg: String) -> Self {
        Self {
            auth_source: source,
            last_error: Some(msg.clone()),
            ..Self::with_status(provider, ProviderStatus::Error(msg))
        }
    }

    /// Sample data from Demo Mode, which must never reach history, cache, or alerts.
    pub fn is_demo(&self) -> bool {
        self.auth_source == Some(AuthSource::Demo)
    }

    /// Lowest remaining percentage across all active buckets (for health indicator & tray summary).
    pub fn min_remaining_percent(&self) -> Option<f64> {
        self.buckets
            .iter()
            .map(|b| b.remaining_percent)
            .reduce(f64::min)
    }
}

/// Live dashboard state shared between the background poller and the GUI.
#[derive(Debug, Clone)]
pub struct DashboardState {
    pub providers: [ProviderSnapshot; 3],
    pub health: [Option<ProviderHealth>; 3],
    pub telemetry: [ProviderTelemetry; 3],
    pub history: UsageHistory,
    pub is_refreshing: bool,
    pub last_refresh: Option<DateTime<Utc>>,
    pub next_refresh_at: Option<DateTime<Utc>>,
}

impl DashboardState {
    pub fn new() -> Self {
        Self {
            providers: [
                ProviderSnapshot::initial(ProviderId::Antigravity),
                ProviderSnapshot::initial(ProviderId::Claude),
                ProviderSnapshot::initial(ProviderId::ChatGpt),
            ],
            health: [None, None, None],
            telemetry: Default::default(),
            history: UsageHistory::default(),
            is_refreshing: true,
            last_refresh: None,
            next_refresh_at: None,
        }
    }

    #[inline]
    pub fn health_for(&self, id: ProviderId) -> Option<&ProviderHealth> {
        self.health[id.index()].as_ref()
    }

    #[inline]
    pub fn telemetry_for(&self, id: ProviderId) -> &ProviderTelemetry {
        &self.telemetry[id.index()]
    }

    #[inline]
    pub fn get(&self, id: ProviderId) -> &ProviderSnapshot {
        &self.providers[id.index()]
    }

    #[inline]
    pub fn get_mut(&mut self, id: ProviderId) -> &mut ProviderSnapshot {
        &mut self.providers[id.index()]
    }

    /// Return the connected provider with the highest minimum remaining headroom,
    /// when at least 2 providers are connected with active buckets (zero allocations).
    pub fn best_headroom_provider(&self) -> Option<(ProviderId, f64)> {
        let mut count = 0u8;
        let mut best: Option<(ProviderId, f64)> = None;

        for p in &self.providers {
            if matches!(
                p.status,
                ProviderStatus::Disabled | ProviderStatus::AuthRequired(_)
            ) {
                continue;
            }
            if let Some(rem) = p.min_remaining_percent() {
                count += 1;
                if best.map(|(_, b)| rem > b).unwrap_or(true) {
                    best = Some((p.provider, rem));
                }
            }
        }

        if count >= 2 { best } else { None }
    }
}

/// Copy-on-write shared handle: UI reads in O(1) via `Arc::clone` with zero deep clones,
/// while the background poller mutates infrequently via `Arc::make_mut`.
pub type SharedDashboardState = Arc<RwLock<Arc<DashboardState>>>;

pub fn new_shared_dashboard_state() -> SharedDashboardState {
    Arc::new(RwLock::new(Arc::new(DashboardState::new())))
}

pub fn read_dashboard_snapshot(shared: &SharedDashboardState) -> Arc<DashboardState> {
    match shared.read() {
        Ok(guard) => Arc::clone(&*guard),
        Err(poisoned) => Arc::clone(&*poisoned.into_inner()),
    }
}

pub fn mutate_dashboard_state<R>(
    shared: &SharedDashboardState,
    f: impl FnOnce(&mut DashboardState) -> R,
) -> R {
    match shared.write() {
        Ok(mut guard) => f(Arc::make_mut(&mut *guard)),
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            f(Arc::make_mut(&mut *guard))
        }
    }
}

impl Default for DashboardState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn window_classification_covers_hourly_five_hour_and_weekly() {
        assert_eq!(WindowKind::from_seconds(3600), WindowKind::Hourly);
        assert_eq!(WindowKind::from_seconds(18_000), WindowKind::FiveHour);
        assert_eq!(WindowKind::from_seconds(604_800), WindowKind::Weekly);
        assert_eq!(WindowKind::from_seconds(86_400), WindowKind::Daily);
    }

    #[test]
    fn bucket_countdown_formats_cleanly() {
        let now = Utc::now();
        let b1 = UsageBucket::from_remaining_fraction(
            "5h",
            None,
            WindowKind::FiveHour,
            0.75,
            Some(now + Duration::minutes(135)),
        );
        assert_eq!(b1.countdown_text(now), "2h 15m");
        assert!((b1.remaining_percent - 75.0).abs() < 0.01);
        assert!((b1.used_percent - 25.0).abs() < 0.01);

        let b_epoch = UsageBucket::from_remaining_fraction(
            "5h",
            None,
            WindowKind::FiveHour,
            1.0,
            DateTime::from_timestamp(0, 0),
        );
        assert!(b_epoch.window_inactive);
        assert_eq!(b_epoch.countdown_text(now), "Ready");
    }

    #[test]
    fn pacing_calculation_compares_quota_against_window_time() {
        let now = Utc::now();
        // 5-hour window with 2.5h left = 50% time remaining; 70% quota left = +20% buffer.
        let b = UsageBucket::from_remaining_fraction(
            "5-Hour",
            None,
            WindowKind::FiveHour,
            0.70,
            Some(now + Duration::minutes(150)),
        );
        let time_rem = b.time_remaining_percent(now).unwrap();
        assert!((time_rem - 50.0).abs() < 1.0);
        let summary = b.pacing_summary(now).unwrap();
        assert!(summary.contains("Under pace"));
    }

    #[test]
    fn reset_credits_formats_expiry_and_legacy_cache_deserializes() {
        let now = Utc::now();
        let rc = ResetCreditsInfo {
            available_count: 2,
            next_expires_at: Some(now + Duration::hours(50)),
        };
        let text = rc.summary_text(now);
        assert!(text.contains("2 resets banked"));
        assert!(text.contains("2d"));

        // Older cache.json entries lack new fields; #[serde(default)] must keep them valid.
        let legacy = r#"{
          "provider": "claude",
          "status": "Connected",
          "auth_source": null,
          "plan_name": "Subscription",
          "account_label": null,
          "buckets": [],
          "credits": {"label": "Extra", "detail": "$1.00"},
          "last_updated": null,
          "last_error": null
        }"#;
        let snap: ProviderSnapshot = serde_json::from_str(legacy).unwrap();
        assert!(!snap.is_throttled);
        assert!(snap.reset_credits.is_none());
        assert!(!snap.credits.unwrap().is_overage);
    }
}
