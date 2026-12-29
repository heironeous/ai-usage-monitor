use crate::auth::{antigravity as agy_auth, chatgpt as chatgpt_auth, claude as claude_auth};
use crate::config::{self, AppConfig};
use crate::instance;
use crate::models::{
    mutate_dashboard_state, read_dashboard_snapshot, DashboardState, ProviderId, ProviderSnapshot,
    ProviderStatus, SharedDashboardState,
};
use crate::notify::{self, AlertTracker};
use crate::providers;
use crate::status;
use crate::telemetry;
use crate::tray::{TrayAction, TrayUpdate, TrayUpdateSender};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use reqwest::Client;
use std::net::TcpListener;
#[cfg(target_os = "windows")]
use std::sync::atomic::AtomicIsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// Commands sent from the UI or System Tray to the background Tokio worker.
#[derive(Debug)]
pub enum PollerCommand {
    ForceRefresh,
    RefreshProvider(ProviderId),
    UpdateConfig(AppConfig),
    StartAntigravityLogin,
    StartChatGptOAuth,
    CompleteClaudeOAuth {
        pending: claude_auth::ClaudePendingAuth,
        code: String,
    },
    SaveManualToken {
        provider: ProviderId,
        token: String,
        account_id: Option<String>,
    },
    ClearCredentials(ProviderId),
}

/// Notifications pushed back from the background worker to the UI (e.g. OAuth completion/errors).
#[derive(Debug, Clone)]
pub enum AuthFeedback {
    Info(ProviderId, String),
    Success(ProviderId, String),
    Error(ProviderId, String),
}

#[cfg(target_os = "windows")]
mod win32_wake {
    pub const SW_SHOW: i32 = 5;
    pub const SW_SHOWNOACTIVATE: i32 = 4;

    #[link(name = "user32")]
    unsafe extern "system" {
        pub fn ShowWindow(hwnd: isize, n_cmd_show: i32) -> i32;
        pub fn SetForegroundWindow(hwnd: isize) -> i32;
        pub fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
        pub fn InvalidateRect(hwnd: isize, rect: *const core::ffi::c_void, erase: i32) -> i32;
    }
}

pub struct SharedRepaintHandle {
    ctx: Mutex<Option<egui::Context>>,
    visible: AtomicBool,
    #[cfg(target_os = "windows")]
    hwnd: AtomicIsize,
}

impl SharedRepaintHandle {
    pub fn new() -> Self {
        Self {
            ctx: Mutex::new(None),
            visible: AtomicBool::new(true),
            #[cfg(target_os = "windows")]
            hwnd: AtomicIsize::new(0),
        }
    }

    pub fn set_context(&self, ctx: egui::Context) {
        if let Ok(mut guard) = self.ctx.lock() {
            *guard = Some(ctx);
        }
    }

    #[cfg(target_os = "windows")]
    pub fn set_hwnd(&self, hwnd: isize) {
        self.hwnd.store(hwnd, Ordering::Relaxed);
    }

    /// True when the window touches no monitor (e.g. its saved position was on an unplugged one).
    #[cfg(target_os = "windows")]
    pub fn is_off_screen(&self) -> bool {
        const MONITOR_DEFAULTTONULL: u32 = 0;
        let h = self.hwnd.load(Ordering::Relaxed);
        h != 0 && unsafe { win32_wake::MonitorFromWindow(h, MONITOR_DEFAULTTONULL) == 0 }
    }

    pub fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Relaxed);
    }

    pub fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Relaxed)
    }

    pub fn request_repaint(&self) {
        if let Ok(guard) = self.ctx.lock()
            && let Some(ctx) = guard.as_ref() {
                ctx.request_repaint();
            }
    }

    /// Force the OS window visible & painted immediately (needed on Windows because hidden
    /// HWNDs never receive `WM_PAINT` / `RedrawRequested` from `ctx.request_repaint()` alone).
    pub fn wake_and_show_window(&self) {
        #[cfg(target_os = "windows")]
        {
            let h = self.hwnd.load(Ordering::Relaxed);
            if h != 0 {
                unsafe {
                    win32_wake::ShowWindow(h, win32_wake::SW_SHOW);
                    win32_wake::SetForegroundWindow(h);
                    win32_wake::InvalidateRect(h, core::ptr::null(), 0);
                }
            }
        }
        if let Ok(guard) = self.ctx.lock()
            && let Some(ctx) = guard.as_ref() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.request_repaint();
            }
    }

    /// Wake a hidden window without stealing focus so `App::update()` can process `Quit`.
    pub fn wake_for_shutdown(&self) {
        #[cfg(target_os = "windows")]
        {
            if !self.is_visible() {
                let h = self.hwnd.load(Ordering::Relaxed);
                if h != 0 {
                    unsafe {
                        win32_wake::ShowWindow(h, win32_wake::SW_SHOWNOACTIVATE);
                        win32_wake::InvalidateRect(h, core::ptr::null(), 0);
                    }
                }
            }
        }
        self.request_repaint();
    }
}

/// Spawn a single lightweight current-thread Tokio runtime (512 KB stack) driving both the
/// background polling loop and the single-instance wakeup listener concurrently.
pub fn spawn_background_runtime(
    initial_config: AppConfig,
    state: SharedDashboardState,
    repaint: Arc<SharedRepaintHandle>,
    tray_update_tx: TrayUpdateSender,
    instance_listener: Option<TcpListener>,
    tray_action_tx: std::sync::mpsc::Sender<TrayAction>,
) -> (
    mpsc::UnboundedSender<PollerCommand>,
    std::sync::mpsc::Receiver<AuthFeedback>,
) {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<PollerCommand>();
    let (feedback_tx, feedback_rx) = std::sync::mpsc::channel::<AuthFeedback>();

    let http_client = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(2)
        .tcp_keepalive(Duration::from_secs(60))
        .build()
        .expect("build reqwest client");

    // Immediately hydrate state with cached snapshots and usage history so the HUD isn't blank.
    let cached = config::load_usage_cache();
    let saved_history = config::load_usage_history();
    let mut initial_tracker = AlertTracker::default();
    if !cached.is_empty() {
        initial_tracker.seed_from_snapshots(
            &cached,
            initial_config.low_quota_threshold_percent as f64,
        );
    }
    let initial_tray = mutate_dashboard_state(&state, |guard| {
        guard.history = saved_history;
        for snap in cached {
            let provider = snap.provider;
            *guard.get_mut(provider) = snap;
        }
        build_tray_update(guard, &initial_config)
    });
    tray_update_tx.send(initial_tray);
    repaint.request_repaint();

    let _ = std::thread::Builder::new()
        .name("usage-poller".to_string())
        .stack_size(512 * 1024)
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("create current-thread tokio runtime");

            rt.block_on(async move {
                // Run the single-instance TCP wakeup listener on the same thread (0 extra OS threads).
                if let Some(listener) = instance_listener {
                    tokio::spawn(instance::run_wakeup_listener(
                        listener,
                        tray_action_tx,
                        repaint.clone(),
                    ));
                }

                let refresher = Refresher {
                    client: http_client,
                    state: state.clone(),
                    repaint: repaint.clone(),
                    tray_update_tx: tray_update_tx.clone(),
                };
                let mut config = initial_config;
                let mut interval_secs = config.refresh_interval_secs.clamp(10, 86_400);
                let mut alert_tracker = initial_tracker;

        // Perform initial fetch immediately on startup.
        let mut claude_backoff_until: Option<Instant> = None;
        if config.show_provider_status {
            refresher.spawn_status_refresh();
        }
        if config.show_local_telemetry {
            refresher.spawn_telemetry_refresh(config.providers.agy_binary_path.clone());
        }
        refresher.refresh_all(&config, &mut claude_backoff_until, &mut alert_tracker, true).await;

        let mut last_poll_wall: DateTime<Utc> = Utc::now();
        let mut last_status_poll_wall: DateTime<Utc> = Utc::now();
        let mut last_telemetry_poll_wall: DateTime<Utc> = Utc::now();
        let mut last_forced = Instant::now();
        let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = heartbeat.tick() => {
                    let now_wall = Utc::now();
                    if config.show_provider_status
                        && now_wall.signed_duration_since(last_status_poll_wall).num_seconds() >= 180
                    {
                        refresher.spawn_status_refresh();
                        last_status_poll_wall = now_wall;
                    }
                    if config.show_local_telemetry
                        && now_wall.signed_duration_since(last_telemetry_poll_wall).num_seconds() >= 20
                    {
                        refresher.spawn_telemetry_refresh(config.providers.agy_binary_path.clone());
                        last_telemetry_poll_wall = now_wall;
                    }
                    // Check wall-clock elapsed time so waking from OS sleep/hibernation
                    // triggers an immediate refresh rather than waiting on a paused monotonic timer.
                    let elapsed = now_wall.signed_duration_since(last_poll_wall).num_seconds();
                    if elapsed >= interval_secs as i64 {
                        refresher.refresh_all(&config, &mut claude_backoff_until, &mut alert_tracker, false).await;
                        last_poll_wall = Utc::now();
                    } else if let Some(reset_pid) = find_just_reset_provider(&state, now_wall) {
                        // A bucket's reset timestamp just elapsed — refresh that provider promptly
                        // instead of sitting on "Resetting…" until the next scheduled cycle.
                        if reset_pid != ProviderId::Claude
                            || claude_backoff_until
                                .map(|u| Instant::now() >= u)
                                .unwrap_or(true)
                        {
                            refresher.refresh_one(&config, reset_pid, &mut claude_backoff_until, Some(&mut alert_tracker)).await;
                        }
                    }
                }
                maybe_cmd = cmd_rx.recv() => {
                    let Some(cmd) = maybe_cmd else {
                        break;
                    };
                    match cmd {
                        // Requests that queued up during a forced refresh (e.g. holding F5) are
                        // already satisfied; replaying each one only invites HTTP 429s.
                        PollerCommand::ForceRefresh
                            if last_forced.elapsed() < Duration::from_secs(2) => {}
                        PollerCommand::ForceRefresh => {
                            claude_backoff_until = None;
                            if config.show_provider_status {
                                refresher.spawn_status_refresh();
                                last_status_poll_wall = Utc::now();
                            }
                            if config.show_local_telemetry {
                                refresher.spawn_telemetry_refresh(config.providers.agy_binary_path.clone());
                                last_telemetry_poll_wall = Utc::now();
                            }
                            refresher.refresh_all(&config, &mut claude_backoff_until, &mut alert_tracker, true).await;
                            last_poll_wall = Utc::now();
                            last_forced = Instant::now();
                        }
                        PollerCommand::RefreshProvider(provider) => {
                            if provider == ProviderId::Claude {
                                claude_backoff_until = None;
                            }
                            refresher.refresh_one(&config, provider, &mut claude_backoff_until, Some(&mut alert_tracker)).await;
                        }
                        PollerCommand::UpdateConfig(new_cfg) => {
                            let refresh_needed =
                                new_cfg.demo_mode != config.demo_mode
                                || new_cfg.providers.antigravity_enabled != config.providers.antigravity_enabled
                                || new_cfg.providers.claude_enabled != config.providers.claude_enabled
                                || new_cfg.providers.chatgpt_enabled != config.providers.chatgpt_enabled
                                || new_cfg.providers.agy_binary_path != config.providers.agy_binary_path
                                || new_cfg.providers.include_agy_partner_pool != config.providers.include_agy_partner_pool;

                            let status_toggled = new_cfg.show_provider_status != config.show_provider_status;
                            let telemetry_toggled = new_cfg.show_local_telemetry != config.show_local_telemetry;

                            config = new_cfg;
                            interval_secs = config.refresh_interval_secs.clamp(10, 86_400);

                            if status_toggled {
                                if config.show_provider_status {
                                    refresher.spawn_status_refresh();
                                    last_status_poll_wall = Utc::now();
                                } else {
                                    mutate_dashboard_state(&state, |guard| {
                                        guard.health = [None, None, None];
                                    });
                                }
                            }
                            if telemetry_toggled {
                                if config.show_local_telemetry {
                                    refresher.spawn_telemetry_refresh(config.providers.agy_binary_path.clone());
                                    last_telemetry_poll_wall = Utc::now();
                                } else {
                                    mutate_dashboard_state(&state, |guard| {
                                        guard.telemetry = Default::default();
                                    });
                                }
                            }

                            if refresh_needed {
                                refresher.refresh_all(&config, &mut claude_backoff_until, &mut alert_tracker, false).await;
                                last_poll_wall = Utc::now();
                            } else {
                                let snap = read_dashboard_snapshot(&state);
                                tray_update_tx.send(build_tray_update(&snap, &config));
                            }
                            mutate_dashboard_state(&state, |guard| {
                                guard.next_refresh_at =
                                    Some(last_poll_wall + ChronoDuration::seconds(interval_secs as i64));
                            });
                            repaint.request_repaint();
                        }
                        PollerCommand::StartAntigravityLogin => {
                            let _ = feedback_tx.send(AuthFeedback::Info(
                                ProviderId::Antigravity,
                                "Opening browser for Google Antigravity sign-in (`agy login`)…".to_string(),
                            ));
                            repaint.request_repaint();
                            let custom_bin = config.providers.agy_binary_path.clone();
                            refresher.spawn_login(
                                &config,
                                &feedback_tx,
                                ProviderId::Antigravity,
                                "Antigravity signed in! Refreshing limits…",
                                async move { agy_auth::launch_browser_login(custom_bin.as_deref()).await },
                            );
                        }
                        PollerCommand::StartChatGptOAuth => {
                            let _ = feedback_tx.send(AuthFeedback::Info(
                                ProviderId::ChatGpt,
                                "Browser opened — complete ChatGPT sign-in (listening on localhost:1455)…".to_string(),
                            ));
                            repaint.request_repaint();
                            let client = refresher.client.clone();
                            refresher.spawn_login(
                                &config,
                                &feedback_tx,
                                ProviderId::ChatGpt,
                                "ChatGPT connected! Refreshing limits…",
                                async move { chatgpt_auth::run_browser_oauth(&client).await.map(drop) },
                            );
                        }
                        PollerCommand::CompleteClaudeOAuth { pending, code } => {
                            claude_backoff_until = None;
                            let client = refresher.client.clone();
                            refresher.spawn_login(
                                &config,
                                &feedback_tx,
                                ProviderId::Claude,
                                "Claude connected! Refreshing limits…",
                                async move {
                                    claude_auth::complete_browser_oauth(&client, &pending, &code)
                                        .await
                                        .map(drop)
                                },
                            );
                        }
                        PollerCommand::SaveManualToken { provider, token, account_id } => {
                            let res = match provider {
                                ProviderId::Claude => claude_auth::save_manual_token(&token),
                                ProviderId::ChatGpt => {
                                    chatgpt_auth::save_manual_token(&token, account_id.as_deref())
                                }
                                ProviderId::Antigravity => {
                                    Err(anyhow::anyhow!("Antigravity uses `agy login` via CLI"))
                                }
                            };
                            match res {
                                Ok(()) => {
                                    if provider == ProviderId::Claude {
                                        claude_backoff_until = None;
                                    }
                                    let _ = feedback_tx.send(AuthFeedback::Success(
                                        provider,
                                        format!("{} token saved. Refreshing…", provider.display_name()),
                                    ));
                                    refresher.refresh_one(&config, provider, &mut claude_backoff_until, Some(&mut alert_tracker)).await;
                                }
                                Err(err) => {
                                    let _ = feedback_tx.send(AuthFeedback::Error(provider, err.to_string()));
                                    repaint.request_repaint();
                                }
                            }
                        }
                        PollerCommand::ClearCredentials(provider) => {
                            let _ = match provider {
                                ProviderId::Claude => {
                                    claude_backoff_until = None;
                                    claude_auth::clear_stored_credentials()
                                }
                                ProviderId::ChatGpt => chatgpt_auth::clear_stored_credentials(),
                                ProviderId::Antigravity => Ok(()),
                            };
                            refresher.refresh_one(&config, provider, &mut claude_backoff_until, Some(&mut alert_tracker)).await;
                        }
                    }
                }
            }
            }
            });
        });

    (cmd_tx, feedback_rx)
}

/// Everything needed to fetch usage and publish the result to the UI, tray, and disk.
#[derive(Clone)]
struct Refresher {
    client: Client,
    state: SharedDashboardState,
    repaint: Arc<SharedRepaintHandle>,
    tray_update_tx: TrayUpdateSender,
}

impl Refresher {
    /// Refresh a single provider. `alert_tracker` is `None` when run from a detached login task,
    /// which has no access to the poll loop's tracker.
    async fn refresh_one(
        &self,
        config: &AppConfig,
        provider: ProviderId,
        claude_backoff_until: &mut Option<Instant>,
        alert_tracker: Option<&mut AlertTracker>,
    ) {
        self.mark_refreshing();
        let mut incoming = providers::fetch_provider(&self.client, provider, config).await;
        update_claude_backoff(&mut incoming, claude_backoff_until);
        self.publish(config, vec![incoming], None, alert_tracker);
    }

    /// Refresh every provider concurrently. Unless `force`d, Claude is skipped while backing off.
    async fn refresh_all(
        &self,
        config: &AppConfig,
        claude_backoff_until: &mut Option<Instant>,
        alert_tracker: &mut AlertTracker,
        force: bool,
    ) {
        self.mark_refreshing();
        let skip_claude = !force && claude_backoff_until.is_some_and(|until| Instant::now() < until);

        let fetch = |provider| providers::fetch_provider(&self.client, provider, config);
        let (antigravity, mut claude, chatgpt) = tokio::join!(
            fetch(ProviderId::Antigravity),
            async {
                if skip_claude {
                    None
                } else {
                    Some(fetch(ProviderId::Claude).await)
                }
            },
            fetch(ProviderId::ChatGpt),
        );
        if let Some(snap) = claude.as_mut() {
            update_claude_backoff(snap, claude_backoff_until);
        }

        let incoming = [Some(antigravity), claude, Some(chatgpt)]
            .into_iter()
            .flatten()
            .collect();
        let interval_secs = config.refresh_interval_secs.clamp(10, 86_400) as i64;
        self.publish(
            config,
            incoming,
            Some(ChronoDuration::seconds(interval_secs)),
            Some(alert_tracker),
        );
    }

    /// Fetch public provider status pages asynchronously without delaying usage polls.
    fn spawn_status_refresh(&self) {
        let client = self.client.clone();
        let state = self.state.clone();
        let repaint = self.repaint.clone();
        tokio::spawn(async move {
            let incoming = status::fetch_all(&client).await;
            mutate_dashboard_state(&state, |guard| {
                for (slot, maybe_health) in guard.health.iter_mut().zip(incoming) {
                    if maybe_health.is_some() {
                        *slot = maybe_health;
                    }
                }
            });
            repaint.request_repaint();
        });
    }

    /// Collect local CLI telemetry (tokens, cache %, context %, active agents) without blocking polls.
    fn spawn_telemetry_refresh(&self, custom_agy_binary: Option<String>) {
        let state = self.state.clone();
        let repaint = self.repaint.clone();
        tokio::spawn(async move {
            let incoming = telemetry::collect_all(custom_agy_binary).await;
            let changed = mutate_dashboard_state(&state, |guard| {
                if guard.telemetry != incoming {
                    guard.telemetry = incoming;
                    true
                } else {
                    false
                }
            });
            if changed {
                repaint.request_repaint();
            }
        });
    }

    /// Run a sign-in flow without blocking the poll loop, then report back and refresh.
    fn spawn_login(
        &self,
        config: &AppConfig,
        feedback_tx: &std::sync::mpsc::Sender<AuthFeedback>,
        provider: ProviderId,
        success_msg: &'static str,
        login: impl Future<Output = anyhow::Result<()>> + Send + 'static,
    ) {
        let this = self.clone();
        let config = config.clone();
        let feedback_tx = feedback_tx.clone();
        tokio::spawn(async move {
            match login.await {
                Ok(()) => {
                    let _ = feedback_tx.send(AuthFeedback::Success(provider, success_msg.to_string()));
                    this.refresh_one(&config, provider, &mut None, None).await;
                }
                Err(err) => {
                    let _ = feedback_tx.send(AuthFeedback::Error(provider, err.to_string()));
                    this.repaint.request_repaint();
                }
            }
        });
    }

    fn mark_refreshing(&self) {
        mutate_dashboard_state(&self.state, |guard| guard.is_refreshing = true);
        self.repaint.request_repaint();
    }

    /// Merge fetched snapshots into shared state, then alert, persist, and redraw.
    /// `next_refresh_in` reschedules the countdown after a full refresh.
    fn publish(
        &self,
        config: &AppConfig,
        incoming: Vec<ProviderSnapshot>,
        next_refresh_in: Option<ChronoDuration>,
        alert_tracker: Option<&mut AlertTracker>,
    ) {
        let now = Utc::now();
        let (tray_update, hist_dirty) = mutate_dashboard_state(&self.state, |guard| {
            let mut dirty = false;
            for snap in incoming {
                dirty |= apply_provider_update(guard, snap, now);
            }
            guard.is_refreshing = false;
            guard.last_refresh = Some(now);
            if let Some(delay) = next_refresh_in {
                guard.next_refresh_at = Some(now + delay);
            }
            (build_tray_update(guard, config), dirty)
        });

        // Zero-copy Arc clone for alert evaluation and background disk persistence.
        let snap = read_dashboard_snapshot(&self.state);
        if let Some(tracker) = alert_tracker {
            for ev in tracker.evaluate(&snap.providers, config, now) {
                notify::send_desktop_notification(ev);
            }
        }
        persist_in_background(snap, hist_dirty);
        self.tray_update_tx.send(tray_update);
        self.repaint.request_repaint();
    }
}

/// Pause scheduled Claude polling for 5 minutes after an HTTP 429; any non-error clears the pause.
fn update_claude_backoff(snap: &mut ProviderSnapshot, backoff_until: &mut Option<Instant>) {
    if snap.provider != ProviderId::Claude {
        return;
    }
    match &snap.status {
        ProviderStatus::Error(msg) if msg.contains("429") => {
            *backoff_until = Some(Instant::now() + Duration::from_secs(300));
            snap.backoff_until = Some(Utc::now() + ChronoDuration::seconds(300));
        }
        ProviderStatus::Error(_) => {}
        _ => {
            *backoff_until = None;
            snap.backoff_until = None;
        }
    }
}

/// Detect if any connected provider has an active bucket whose reset timestamp just passed
/// (by >= 3 seconds) since its last refresh, so we can immediately refresh it to 100%.
fn find_just_reset_provider(state: &SharedDashboardState, now: DateTime<Utc>) -> Option<ProviderId> {
    let snap = read_dashboard_snapshot(state);
    for p in &snap.providers {
        if !matches!(p.status, ProviderStatus::Connected) {
            continue;
        }
        let Some(last_upd) = p.last_updated else {
            continue;
        };
        for b in &p.buckets {
            if b.window_inactive {
                continue;
            }
            if let Some(reset_at) = b.resets_at
                && now.signed_duration_since(reset_at).num_seconds() >= 3 && last_upd < reset_at {
                    return Some(p.provider);
                }
        }
    }
    None
}

/// Offload JSON serialization & disk writes onto a blocking task with zero deep-cloning of state.
fn persist_in_background(snapshot: Arc<DashboardState>, save_history: bool) {
    tokio::task::spawn_blocking(move || {
        let _ = config::save_usage_cache(&snapshot.providers);
        if save_history {
            let _ = config::save_usage_history(&snapshot.history);
        }
    });
}

fn apply_provider_update(
    guard: &mut DashboardState,
    incoming: ProviderSnapshot,
    now: DateTime<Utc>,
) -> bool {
    let mut hist_dirty = false;
    if matches!(incoming.status, ProviderStatus::Connected) && !incoming.is_demo() {
        hist_dirty = guard.history.record_snapshot(&incoming, now);
    }
    let existing = guard.get_mut(incoming.provider);
    // On transient Error (e.g. 429 or brief offline), keep previously known buckets visible.
    if matches!(incoming.status, ProviderStatus::Error(_)) && !existing.buckets.is_empty() {
        existing.status = incoming.status;
        existing.last_error = incoming.last_error;
        if incoming.poll_latency_ms.is_some() {
            existing.poll_latency_ms = incoming.poll_latency_ms;
        }
        if incoming.backoff_until.is_some() {
            existing.backoff_until = incoming.backoff_until;
        }
    } else {
        *existing = incoming;
    }
    hist_dirty
}

fn build_tray_update(state: &DashboardState, config: &AppConfig) -> TrayUpdate {
    let now = Utc::now();
    let threshold = config.low_quota_threshold_percent as f64;
    // Keep tooltip concise (<= 124 chars) so Windows' 128-char NOTIFYICONDATAW limit never clips it.
    let mut lines = Vec::with_capacity(4);
    lines.push("AI Usage Monitor".to_string());
    let mut levels = [None; 3];
    let mut low_alert = false;

    for p in &state.providers {
        let slot = p.provider.index();
        if matches!(p.status, ProviderStatus::Disabled) {
            continue;
        }
        let min_rem = p.min_remaining_percent();
        levels[slot] = min_rem;
        if let Some(rem) = min_rem
            && rem <= threshold {
                low_alert = true;
            }

        let summary = if !p.buckets.is_empty() {
            let bucket_parts: Vec<String> = p
                .buckets
                .iter()
                .take(2)
                .map(|b| {
                    let cd = b.countdown_stack(now);
                    format!(
                        "{} {:.0}% ({})",
                        b.window.short_label(),
                        b.remaining_percent,
                        cd.as_str()
                    )
                })
                .collect();
            format!("{}: {}", p.provider.short_label(), bucket_parts.join(", "))
        } else {
            match &p.status {
                ProviderStatus::AuthRequired(_) => format!("{}: Sign in", p.provider.short_label()),
                ProviderStatus::Error(_) => format!("{}: Error", p.provider.short_label()),
                _ => format!("{}: --", p.provider.short_label()),
            }
        };
        lines.push(summary);
    }

    let mut tooltip = lines.join("\n");
    if tooltip.chars().count() > 124 {
        tooltip = tooltip.chars().take(123).collect::<String>() + "…";
    }

    TrayUpdate {
        tooltip,
        levels,
        low_alert,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_backoff_starts_on_429_and_clears_on_success() {
        let snap = |p, status| ProviderSnapshot::with_status(p, status);
        let rate_limited = || ProviderStatus::Error("HTTP 429".to_string());
        let mut backoff = None;

        let mut gpt = snap(ProviderId::ChatGpt, rate_limited());
        update_claude_backoff(&mut gpt, &mut backoff);
        assert!(backoff.is_none());
        assert!(gpt.backoff_until.is_none());

        let mut cld_429 = snap(ProviderId::Claude, rate_limited());
        update_claude_backoff(&mut cld_429, &mut backoff);
        assert!(backoff.is_some());
        assert!(cld_429.backoff_until.is_some());

        let mut cld_offline = snap(ProviderId::Claude, ProviderStatus::Error("offline".to_string()));
        update_claude_backoff(&mut cld_offline, &mut backoff);
        assert!(backoff.is_some());

        let mut cld_ok = snap(ProviderId::Claude, ProviderStatus::Connected);
        update_claude_backoff(&mut cld_ok, &mut backoff);
        assert!(backoff.is_none());
        assert!(cld_ok.backoff_until.is_none());
    }

    #[test]
    fn demo_snapshots_stay_out_of_history() {
        let mut state = DashboardState::new();
        let mut snap = providers::demo_snapshot(ProviderId::Claude);
        assert!(!apply_provider_update(&mut state, snap.clone(), Utc::now()));
        assert!(state.history.by_provider.is_empty());

        snap.auth_source = None;
        assert!(apply_provider_update(&mut state, snap, Utc::now()));
    }
}
