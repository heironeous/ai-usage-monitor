use crate::auth::{antigravity as agy_auth, chatgpt as chatgpt_auth, claude as claude_auth};
use crate::config::{self, AppConfig};
use crate::instance;
use crate::models::{
    mutate_dashboard_state, read_dashboard_snapshot, DashboardState, ProviderId, ProviderStatus,
    SharedDashboardState,
};
use crate::notify::{self, AlertTracker};
use crate::providers;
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
        if let Ok(guard) = self.ctx.lock() {
            if let Some(ctx) = guard.as_ref() {
                ctx.request_repaint();
            }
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
        if let Ok(guard) = self.ctx.lock() {
            if let Some(ctx) = guard.as_ref() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.request_repaint();
            }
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

                let mut config = initial_config;
                let mut interval_secs = config.refresh_interval_secs.clamp(10, 86_400);
                let mut alert_tracker = initial_tracker;

        // Perform initial fetch immediately on startup.
        let mut claude_backoff_until: Option<tokio::time::Instant> = None;
        run_refresh(
            &http_client,
            &config,
            &state,
            &repaint,
            &tray_update_tx,
            &mut claude_backoff_until,
            &mut alert_tracker,
            true,
        )
        .await;

        let mut last_poll_wall: DateTime<Utc> = Utc::now();
        let mut last_forced = tokio::time::Instant::now();
        let mut heartbeat = tokio::time::interval(Duration::from_secs(5));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = heartbeat.tick() => {
                    let now_wall = Utc::now();
                    // Check wall-clock elapsed time so waking from OS sleep/hibernation
                    // triggers an immediate refresh rather than waiting on a paused monotonic timer.
                    let elapsed = now_wall.signed_duration_since(last_poll_wall).num_seconds();
                    if elapsed >= interval_secs as i64 {
                        run_refresh(
                            &http_client,
                            &config,
                            &state,
                            &repaint,
                            &tray_update_tx,
                            &mut claude_backoff_until,
                            &mut alert_tracker,
                            false,
                        )
                        .await;
                        last_poll_wall = Utc::now();
                    } else if let Some(reset_pid) = find_just_reset_provider(&state, now_wall) {
                        // A bucket's reset timestamp just elapsed — refresh that provider promptly
                        // instead of sitting on "Resetting…" until the next scheduled cycle.
                        if reset_pid != ProviderId::Claude
                            || claude_backoff_until
                                .map(|u| tokio::time::Instant::now() >= u)
                                .unwrap_or(true)
                        {
                            run_single_refresh(
                                &http_client,
                                &config,
                                reset_pid,
                                &state,
                                &repaint,
                                &tray_update_tx,
                                &mut claude_backoff_until,
                                Some(&mut alert_tracker),
                            )
                            .await;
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
                            run_refresh(
                                &http_client,
                                &config,
                                &state,
                                &repaint,
                                &tray_update_tx,
                                &mut claude_backoff_until,
                                &mut alert_tracker,
                                true,
                            )
                            .await;
                            last_poll_wall = Utc::now();
                            last_forced = tokio::time::Instant::now();
                        }
                        PollerCommand::RefreshProvider(provider) => {
                            if provider == ProviderId::Claude {
                                claude_backoff_until = None;
                            }
                            run_single_refresh(
                                &http_client,
                                &config,
                                provider,
                                &state,
                                &repaint,
                                &tray_update_tx,
                                &mut claude_backoff_until,
                                Some(&mut alert_tracker),
                            )
                            .await;
                        }
                        PollerCommand::UpdateConfig(new_cfg) => {
                            let refresh_needed =
                                new_cfg.demo_mode != config.demo_mode
                                || new_cfg.providers.antigravity_enabled != config.providers.antigravity_enabled
                                || new_cfg.providers.claude_enabled != config.providers.claude_enabled
                                || new_cfg.providers.chatgpt_enabled != config.providers.chatgpt_enabled
                                || new_cfg.providers.agy_binary_path != config.providers.agy_binary_path;

                            config = new_cfg;
                            interval_secs = config.refresh_interval_secs.clamp(10, 86_400);

                            if refresh_needed {
                                run_refresh(
                                    &http_client,
                                    &config,
                                    &state,
                                    &repaint,
                                    &tray_update_tx,
                                    &mut claude_backoff_until,
                                    &mut alert_tracker,
                                    false,
                                )
                                .await;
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
                            let custom_bin = config.providers.agy_binary_path.clone();
                            let fb = feedback_tx.clone();
                            let rep = repaint.clone();
                            let state_c = state.clone();
                            let cfg_c = config.clone();
                            let client_c = http_client.clone();
                            let tray_c = tray_update_tx.clone();
                            tokio::spawn(async move {
                                let _ = fb.send(AuthFeedback::Info(
                                    ProviderId::Antigravity,
                                    "Opening browser for Google Antigravity sign-in (`agy login`)…".to_string(),
                                ));
                                rep.request_repaint();
                                match agy_auth::launch_browser_login(custom_bin.as_deref()).await {
                                    Ok(()) => {
                                        let _ = fb.send(AuthFeedback::Success(
                                            ProviderId::Antigravity,
                                            "Antigravity signed in! Refreshing limits…".to_string(),
                                        ));
                                        let mut unused = None;
                                        run_single_refresh(
                                            &client_c,
                                            &cfg_c,
                                            ProviderId::Antigravity,
                                            &state_c,
                                            &rep,
                                            &tray_c,
                                            &mut unused,
                                            None,
                                        )
                                        .await;
                                    }
                                    Err(err) => {
                                        let _ = fb.send(AuthFeedback::Error(
                                            ProviderId::Antigravity,
                                            err.to_string(),
                                        ));
                                        rep.request_repaint();
                                    }
                                }
                            });
                        }
                        PollerCommand::StartChatGptOAuth => {
                            let fb = feedback_tx.clone();
                            let rep = repaint.clone();
                            let state_c = state.clone();
                            let cfg_c = config.clone();
                            let client_c = http_client.clone();
                            let tray_c = tray_update_tx.clone();
                            tokio::spawn(async move {
                                let _ = fb.send(AuthFeedback::Info(
                                    ProviderId::ChatGpt,
                                    "Browser opened — complete ChatGPT sign-in (listening on localhost:1455)…".to_string(),
                                ));
                                rep.request_repaint();
                                match chatgpt_auth::run_browser_oauth(&client_c).await {
                                    Ok(_) => {
                                        let _ = fb.send(AuthFeedback::Success(
                                            ProviderId::ChatGpt,
                                            "ChatGPT connected! Refreshing limits…".to_string(),
                                        ));
                                        let mut unused = None;
                                        run_single_refresh(
                                            &client_c,
                                            &cfg_c,
                                            ProviderId::ChatGpt,
                                            &state_c,
                                            &rep,
                                            &tray_c,
                                            &mut unused,
                                            None,
                                        )
                                        .await;
                                    }
                                    Err(err) => {
                                        let _ = fb.send(AuthFeedback::Error(
                                            ProviderId::ChatGpt,
                                            err.to_string(),
                                        ));
                                        rep.request_repaint();
                                    }
                                }
                            });
                        }
                        PollerCommand::CompleteClaudeOAuth { pending, code } => {
                            let fb = feedback_tx.clone();
                            let rep = repaint.clone();
                            let state_c = state.clone();
                            let cfg_c = config.clone();
                            let client_c = http_client.clone();
                            let tray_c = tray_update_tx.clone();
                            claude_backoff_until = None;
                            tokio::spawn(async move {
                                match claude_auth::complete_browser_oauth(&client_c, &pending, &code).await {
                                    Ok(_) => {
                                        let _ = fb.send(AuthFeedback::Success(
                                            ProviderId::Claude,
                                            "Claude connected! Refreshing limits…".to_string(),
                                        ));
                                        let mut unused = None;
                                        run_single_refresh(
                                            &client_c,
                                            &cfg_c,
                                            ProviderId::Claude,
                                            &state_c,
                                            &rep,
                                            &tray_c,
                                            &mut unused,
                                            None,
                                        )
                                        .await;
                                    }
                                    Err(err) => {
                                        let _ = fb.send(AuthFeedback::Error(
                                            ProviderId::Claude,
                                            err.to_string(),
                                        ));
                                        rep.request_repaint();
                                    }
                                }
                            });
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
                                    run_single_refresh(
                                        &http_client,
                                        &config,
                                        provider,
                                        &state,
                                        &repaint,
                                        &tray_update_tx,
                                        &mut claude_backoff_until,
                                        Some(&mut alert_tracker),
                                    )
                                    .await;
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
                            run_single_refresh(
                                &http_client,
                                &config,
                                provider,
                                &state,
                                &repaint,
                                &tray_update_tx,
                                &mut claude_backoff_until,
                                Some(&mut alert_tracker),
                            )
                            .await;
                        }
                    }
                }
            }
            }
            });
        });

    (cmd_tx, feedback_rx)
}

async fn run_single_refresh(
    client: &Client,
    config: &AppConfig,
    provider: ProviderId,
    state: &SharedDashboardState,
    repaint: &Arc<SharedRepaintHandle>,
    tray_update_tx: &TrayUpdateSender,
    claude_backoff_until: &mut Option<tokio::time::Instant>,
    alert_tracker: Option<&mut AlertTracker>,
) {
    mutate_dashboard_state(state, |guard| {
        guard.is_refreshing = true;
    });
    repaint.request_repaint();

    let incoming = providers::fetch_provider(client, provider, config).await;
    if provider == ProviderId::Claude {
        if let ProviderStatus::Error(msg) = &incoming.status {
            if msg.contains("429") {
                *claude_backoff_until = Some(tokio::time::Instant::now() + Duration::from_secs(300));
            }
        } else {
            *claude_backoff_until = None;
        }
    }

    let now = Utc::now();
    let (tray_update, hist_dirty) = mutate_dashboard_state(state, |guard| {
        let dirty = apply_provider_update(guard, incoming, now);
        guard.is_refreshing = false;
        guard.last_refresh = Some(now);
        (build_tray_update(guard, config), dirty)
    });

    // Zero-copy Arc clone for alert evaluation and background disk persistence.
    let snap = read_dashboard_snapshot(state);
    if let Some(tracker) = alert_tracker {
        for ev in tracker.evaluate(&snap.providers, config, now) {
            notify::send_desktop_notification(ev);
        }
    }
    persist_in_background(snap, hist_dirty);
    tray_update_tx.send(tray_update);
    repaint.request_repaint();
}

async fn run_refresh(
    client: &Client,
    config: &AppConfig,
    state: &SharedDashboardState,
    repaint: &Arc<SharedRepaintHandle>,
    tray_update_tx: &TrayUpdateSender,
    claude_backoff_until: &mut Option<tokio::time::Instant>,
    alert_tracker: &mut AlertTracker,
    force: bool,
) {
    mutate_dashboard_state(state, |guard| {
        guard.is_refreshing = true;
    });
    repaint.request_repaint();

    let skip_claude = !force
        && claude_backoff_until
            .map(|until| tokio::time::Instant::now() < until)
            .unwrap_or(false);

    let (agy_snap, claude_opt, chatgpt_snap) = tokio::join!(
        providers::fetch_provider(client, ProviderId::Antigravity, config),
        async {
            if skip_claude {
                None
            } else {
                Some(providers::fetch_provider(client, ProviderId::Claude, config).await)
            }
        },
        providers::fetch_provider(client, ProviderId::ChatGpt, config),
    );

    if let Some(ref c_snap) = claude_opt {
        if let ProviderStatus::Error(msg) = &c_snap.status {
            if msg.contains("429") {
                *claude_backoff_until = Some(tokio::time::Instant::now() + Duration::from_secs(300));
            }
        } else {
            *claude_backoff_until = None;
        }
    }

    let interval_secs = config.refresh_interval_secs.clamp(10, 86_400) as i64;
    let now = Utc::now();

    let (tray_update, hist_dirty) = mutate_dashboard_state(state, |guard| {
        let mut dirty = apply_provider_update(guard, agy_snap, now);
        if let Some(c) = claude_opt {
            dirty |= apply_provider_update(guard, c, now);
        }
        dirty |= apply_provider_update(guard, chatgpt_snap, now);
        guard.is_refreshing = false;
        guard.last_refresh = Some(now);
        guard.next_refresh_at = Some(now + ChronoDuration::seconds(interval_secs));
        (build_tray_update(guard, config), dirty)
    });

    // Zero-copy Arc clone for alert evaluation and background disk persistence.
    let snap = read_dashboard_snapshot(state);
    for ev in alert_tracker.evaluate(&snap.providers, config, now) {
        notify::send_desktop_notification(ev);
    }
    persist_in_background(snap, hist_dirty);

    tray_update_tx.send(tray_update);
    repaint.request_repaint();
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
            if let Some(reset_at) = b.resets_at {
                if now.signed_duration_since(reset_at).num_seconds() >= 3 && last_upd < reset_at {
                    return Some(p.provider);
                }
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
    incoming: crate::models::ProviderSnapshot,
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
        if let Some(rem) = min_rem {
            if rem <= threshold {
                low_alert = true;
            }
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
    fn demo_snapshots_stay_out_of_history() {
        let mut state = DashboardState::new();
        let mut snap = providers::demo_snapshot(ProviderId::Claude);
        assert!(!apply_provider_update(&mut state, snap.clone(), Utc::now()));
        assert!(state.history.by_provider.is_empty());

        snap.auth_source = None;
        assert!(apply_provider_update(&mut state, snap, Utc::now()));
    }
}
