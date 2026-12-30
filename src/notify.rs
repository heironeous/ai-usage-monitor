use crate::config::AppConfig;
use crate::models::{ProviderSnapshot, ProviderStatus};
use chrono::{DateTime, Utc};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BucketAlertLevel {
    Normal,
    Low,
    Exhausted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationEvent {
    pub title: String,
    pub body: String,
}

/// Stateful transition tracker ensuring each low-quota warning or quota reset fires only once.
/// Partitioned by `ProviderId` so steady-state lookups take `&str` with zero heap allocations.
#[derive(Debug, Default)]
pub struct AlertTracker {
    levels: [HashMap<String, BucketAlertLevel>; 3],
    initialized: bool,
}

impl AlertTracker {
    /// Seed initial state from cached snapshots without firing stale startup notifications.
    pub fn seed_from_snapshots(&mut self, snapshots: &[ProviderSnapshot], threshold_pct: f64) {
        let mut any = false;
        for snap in snapshots {
            let map = &mut self.levels[snap.provider.index()];
            for bucket in &snap.buckets {
                let level = classify_level(bucket.remaining_percent, threshold_pct);
                if let Some(slot) = map.get_mut(bucket.label.as_str()) {
                    *slot = level;
                } else {
                    map.insert(bucket.label.clone(), level);
                }
                any = true;
            }
        }
        if any {
            self.initialized = true;
        }
    }

    /// Evaluate freshly fetched snapshots and return any OS notifications to dispatch.
    pub fn evaluate(
        &mut self,
        snapshots: &[ProviderSnapshot],
        config: &AppConfig,
        now: DateTime<Utc>,
    ) -> Vec<NotificationEvent> {
        let threshold = config.low_quota_threshold_percent as f64;
        let mut events = Vec::new();

        for snap in snapshots {
            if !matches!(snap.status, ProviderStatus::Connected) || snap.is_demo() {
                continue;
            }
            let map = &mut self.levels[snap.provider.index()];
            for bucket in &snap.buckets {
                let current = classify_level(bucket.remaining_percent, threshold);
                let prev = if let Some(slot) = map.get_mut(bucket.label.as_str()) {
                    Some(std::mem::replace(slot, current))
                } else {
                    map.insert(bucket.label.clone(), current);
                    None
                };

                // Don't blast notifications on the very first fresh poll when no cache existed,
                // unless a bucket is completely exhausted.
                let Some(prev_level) = prev else {
                    if self.initialized && config.notify_on_low_quota && current == BucketAlertLevel::Exhausted {
                        events.push(NotificationEvent {
                            title: format!("{} Quota Exhausted", snap.provider.display_name()),
                            body: format!(
                                "{} is at {:.0}% · resets in {}",
                                bucket.label,
                                bucket.remaining_percent,
                                bucket.countdown_text(now)
                            ),
                        });
                    }
                    continue;
                };

                // Transition into Exhausted
                if config.notify_on_low_quota
                    && current == BucketAlertLevel::Exhausted
                    && prev_level != BucketAlertLevel::Exhausted
                {
                    events.push(NotificationEvent {
                        title: format!("{} Quota Exhausted", snap.provider.display_name()),
                        body: format!(
                            "{} reached 0% · resets in {}",
                            bucket.label,
                            bucket.countdown_text(now)
                        ),
                    });
                }
                // Transition from Normal -> Low
                else if config.notify_on_low_quota
                    && current == BucketAlertLevel::Low
                    && prev_level == BucketAlertLevel::Normal
                {
                    events.push(NotificationEvent {
                        title: format!("{} Quota Low", snap.provider.display_name()),
                        body: format!(
                            "{}: {:.0}% remaining · resets in {}",
                            bucket.label,
                            bucket.remaining_percent,
                            bucket.countdown_text(now)
                        ),
                    });
                }
                // Recovery / Reset from Low or Exhausted back to >= 90%
                else if config.notify_on_reset
                    && current == BucketAlertLevel::Normal
                    && bucket.remaining_percent >= 90.0
                    && matches!(prev_level, BucketAlertLevel::Low | BucketAlertLevel::Exhausted)
                {
                    events.push(NotificationEvent {
                        title: format!("{} Quota Reset", snap.provider.display_name()),
                        body: format!(
                            "{} has reset ({:.0}% remaining)",
                            bucket.label, bucket.remaining_percent
                        ),
                    });
                }
            }
        }

        self.initialized = true;
        events
    }
}

fn classify_level(remaining_pct: f64, threshold_pct: f64) -> BucketAlertLevel {
    if remaining_pct <= 1.0 {
        BucketAlertLevel::Exhausted
    } else if remaining_pct <= threshold_pct {
        BucketAlertLevel::Low
    } else {
        BucketAlertLevel::Normal
    }
}

/// Dispatch a non-blocking OS desktop notification on Windows or Linux.
pub fn send_desktop_notification(event: NotificationEvent) {
    std::thread::spawn(move || {
        #[cfg(target_os = "windows")]
        {
            send_windows_toast(&event.title, &event.body);
        }
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("notify-send")
                .args(["-a", "AI Usage Monitor", &event.title, &event.body])
                .status();
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            let _ = event;
        }
    });
}

#[cfg(target_os = "windows")]
fn send_windows_toast(title: &str, body: &str) {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let xml_title = escape_xml(title);
    let xml_body = escape_xml(body);

    // Use Windows' built-in WinRT ToastNotificationManager via PowerShell (no extra crates needed).
    let ps_script = format!(
        "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null; \
         [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null; \
         $xml = New-Object Windows.Data.Xml.Dom.XmlDocument; \
         $xml.LoadXml('<toast><visual><binding template=\"ToastText02\"><text id=\"1\">{xml_title}</text><text id=\"2\">{xml_body}</text></binding></visual></toast>'); \
         $toast = New-Object Windows.UI.Notifications.ToastNotification $xml; \
         $notifier = [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('AI Usage Monitor'); \
         $notifier.Show($toast)"
    );

    let _ = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &ps_script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

#[cfg(any(target_os = "windows", test))]
fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
        // PowerShell also accepts these typographic quotes as string delimiters, so an unescaped
        // one in a server-supplied label could break out of the single-quoted script literal.
        .replace('\u{2018}', "&#8216;")
        .replace('\u{2019}', "&#8217;")
        .replace('\u{201A}', "&#8218;")
        .replace('\u{201B}', "&#8219;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ProviderId, UsageBucket, WindowKind};
    use chrono::Duration;

    fn snap(rem: f64, now: DateTime<Utc>) -> ProviderSnapshot {
        ProviderSnapshot {
            provider: ProviderId::ChatGpt,
            status: ProviderStatus::Connected,
            auth_source: None,
            plan_name: None,
            account_label: None,
            buckets: vec![UsageBucket::from_remaining_fraction(
                "5-Hour Window",
                None,
                WindowKind::FiveHour,
                rem / 100.0,
                Some(now + Duration::minutes(90)),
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
    fn fires_once_on_low_and_once_on_reset() {
        let now = Utc::now();
        let cfg = AppConfig::default(); // threshold = 20%, both notifications enabled
        let mut tracker = AlertTracker::default();

        // Baseline at 60% -> no notification
        assert!(tracker.evaluate(&[snap(60.0, now)], &cfg, now).is_empty());

        // Drops to 18% -> 1 low-quota notification
        let ev1 = tracker.evaluate(&[snap(18.0, now)], &cfg, now);
        assert_eq!(ev1.len(), 1);
        assert!(ev1[0].title.contains("Low"));

        // Still at 14% -> deduplicated (no spam)
        assert!(tracker.evaluate(&[snap(14.0, now)], &cfg, now).is_empty());

        // Resets to 100% -> 1 reset notification
        let ev2 = tracker.evaluate(&[snap(100.0, now)], &cfg, now);
        assert_eq!(ev2.len(), 1);
        assert!(ev2[0].title.contains("Reset"));
    }

    #[test]
    fn escaping_neutralizes_powershell_smart_quotes() {
        let out = escape_xml("a\u{2018}b\u{2019}c\u{201A}d\u{201B}e");
        assert!(out.is_ascii(), "{out}");
    }

    #[test]
    fn demo_data_never_notifies() {
        let now = Utc::now();
        let mut tracker = AlertTracker::default();
        tracker.evaluate(&[snap(60.0, now)], &AppConfig::default(), now);
        let mut demo = snap(5.0, now);
        demo.auth_source = Some(crate::models::AuthSource::Demo);
        assert!(tracker.evaluate(&[demo], &AppConfig::default(), now).is_empty());
    }

    #[test]
    fn xml_escaping_handles_special_chars() {
        assert_eq!(escape_xml("A & B <C> 'D'"), "A &amp; B &lt;C&gt; &apos;D&apos;");
    }
}
