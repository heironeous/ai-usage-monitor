pub mod auth_modal;
pub mod icons;
pub mod overlay;
pub mod settings;

use crate::auth::claude::ClaudePendingAuth;
use crate::config::{self, AppConfig, OverlayTheme};
use crate::models::{read_dashboard_snapshot, DashboardState, ProviderId, SharedDashboardState, StackStr};
use crate::poller::{AuthFeedback, PollerCommand, SharedRepaintHandle};
use crate::tray::{TrayAction, TrayCheckState, TrayController};
use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, ResizeDirection, Stroke, ViewportCommand, WindowLevel,
};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Clone, Copy)]
pub enum ScreenCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub bg_rgb: (u8, u8, u8),
    pub card_rgb: (u8, u8, u8),
    pub border_rgb: (u8, u8, u8),
    pub text_primary: Color32,
    pub text_muted: Color32,
}

pub fn theme_palette(theme: OverlayTheme) -> ThemePalette {
    match theme {
        OverlayTheme::Obsidian => ThemePalette {
            bg_rgb: (15, 20, 32),
            card_rgb: (30, 41, 59),
            border_rgb: (148, 163, 184),
            text_primary: Color32::from_rgb(241, 245, 249),
            text_muted: Color32::from_rgb(148, 163, 184),
        },
        OverlayTheme::Midnight => ThemePalette {
            bg_rgb: (10, 12, 22),
            card_rgb: (22, 27, 46),
            border_rgb: (129, 140, 248),
            text_primary: Color32::from_rgb(238, 242, 255),
            text_muted: Color32::from_rgb(148, 163, 198),
        },
        OverlayTheme::Nord => ThemePalette {
            bg_rgb: (36, 41, 51),
            card_rgb: (46, 52, 64),
            border_rgb: (136, 192, 208),
            text_primary: Color32::from_rgb(236, 239, 244),
            text_muted: Color32::from_rgb(163, 177, 198),
        },
        OverlayTheme::HighContrast => ThemePalette {
            bg_rgb: (5, 7, 11),
            card_rgb: (17, 24, 39),
            border_rgb: (226, 232, 240),
            text_primary: Color32::WHITE,
            text_muted: Color32::from_rgb(203, 213, 225),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveView {
    Overlay,
    Settings,
    Auth(ProviderId),
}

#[derive(Default)]
pub struct AuthFormState {
    pub claude_pending: Option<ClaudePendingAuth>,
    pub claude_code_input: String,
    pub manual_token_input: String,
    pub manual_account_id_input: String,
    pub show_manual_section: bool,
    pub status_banner: Option<(bool, String)>,
}


pub struct UsageMonitorApp {
    pub config: AppConfig,
    pub state: SharedDashboardState,
    pub poller_tx: UnboundedSender<PollerCommand>,
    pub feedback_rx: std::sync::mpsc::Receiver<AuthFeedback>,
    pub tray: TrayController,
    repaint_handle: Arc<SharedRepaintHandle>,

    pub active_view: ActiveView,
    pub is_visible: bool,
    pub allow_exit: bool,
    pub auth_form: AuthFormState,
    pub agy_path_draft: String,
    pub toast: Option<(Instant, bool, String)>,
    pub collapsed_providers: [bool; 3],
    opacity_hud_until: Option<Instant>,
    last_saved_window: Instant,
    config_dirty_since: Option<Instant>,
    initialized_viewport: bool,
    last_auto_fit_height: f32,
    screenshot_path: Option<std::path::PathBuf>,
    screenshot_frames: u8,
    screenshot_requested: bool,
    read_only_config: bool,
    /// Compact mode was suspended to show Settings/Sign-in; restore it on return.
    restore_compact: bool,
    pending_mode_resize: bool,
    /// True when running natively on Wayland (no X11/XWayland), where the compositor restricts
    /// programmatic always-on-top, positioning, and hiding the window.
    pub is_wayland: bool,
    last_tray_available: bool,
    /// Delayed viewport flag re-sync (X11/Mutter may ignore `_NET_WM_STATE_ABOVE` sent before
    /// `MapNotify` finishes right after initial launch or unhide).
    reapply_viewport_at: Option<Instant>,
}

impl UsageMonitorApp {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        config: AppConfig,
        state: SharedDashboardState,
        poller_tx: UnboundedSender<PollerCommand>,
        feedback_rx: std::sync::mpsc::Receiver<AuthFeedback>,
        tray: TrayController,
        repaint_handle: Arc<SharedRepaintHandle>,
        screenshot_path: Option<std::path::PathBuf>,
        read_only_config: bool,
    ) -> Self {
        repaint_handle.set_context(cc.egui_ctx.clone());
        #[allow(unused_mut)]
        let mut is_wayland = false;
        {
            use raw_window_handle::HasWindowHandle as _;
            if let Ok(handle) = cc.window_handle() {
                match handle.as_raw() {
                    #[cfg(target_os = "windows")]
                    raw_window_handle::RawWindowHandle::Win32(win32) => {
                        repaint_handle.set_hwnd(win32.hwnd.get());
                    }
                    #[cfg(target_os = "linux")]
                    raw_window_handle::RawWindowHandle::Wayland(_) => {
                        is_wayland = true;
                    }
                    _ => {}
                }
            }
        }
        #[cfg(target_os = "linux")]
        log::info!(
            "Linux window backend: {}",
            if is_wayland { "Wayland" } else { "X11/XWayland" }
        );
        apply_dark_theme(&cc.egui_ctx);

        let agy_path_draft = config
            .providers
            .agy_binary_path
            .clone()
            .unwrap_or_default();
        let initial_tray_available = tray.is_available();

        Self {
            config,
            state,
            poller_tx,
            feedback_rx,
            tray,
            repaint_handle,
            active_view: ActiveView::Overlay,
            is_visible: true,
            allow_exit: false,
            auth_form: AuthFormState::default(),
            agy_path_draft,
            toast: None,
            collapsed_providers: [false; 3],
            opacity_hud_until: None,
            last_saved_window: Instant::now(),
            config_dirty_since: None,
            initialized_viewport: false,
            last_auto_fit_height: 0.0,
            screenshot_path,
            screenshot_frames: 0,
            screenshot_requested: false,
            read_only_config,
            restore_compact: false,
            pending_mode_resize: false,
            is_wayland,
            last_tray_available: initial_tray_available,
            reapply_viewport_at: None,
        }
    }

    /// Save settings now, except in `--demo` / `--screenshot` runs, whose preview defaults
    /// must not overwrite the user's real config.
    pub fn persist_config(&self) {
        if self.read_only_config {
            return;
        }
        let mut cfg = self.config.clone();
        cfg.compact_mode |= self.restore_compact;
        if let Err(err) = config::save_config(&cfg) {
            log::warn!("Could not save settings: {err:#}");
        }
    }

    pub fn mark_config_dirty(&mut self) {
        if !self.read_only_config {
            self.config_dirty_since = Some(Instant::now());
        }
    }

    fn flush_debounced_config(&mut self, force: bool) {
        if self.read_only_config {
            self.config_dirty_since = None;
            return;
        }
        let should_flush = match self.config_dirty_since {
            Some(since) => force || since.elapsed() >= Duration::from_millis(600),
            None => false,
        };
        if should_flush {
            self.persist_config();
            self.config_dirty_since = None;
        }
    }

    pub fn push_toast(&mut self, is_error: bool, msg: String) {
        self.toast = Some((Instant::now(), is_error, msg));
    }

    pub fn open_auth_for(&mut self, provider: ProviderId) {
        self.auth_form = AuthFormState::default();
        self.active_view = ActiveView::Auth(provider);
        self.ensure_non_compact_size();
    }

    pub fn save_and_broadcast_config(&mut self, ctx: &egui::Context) {
        self.persist_config();
        let _ = self
            .poller_tx
            .send(PollerCommand::UpdateConfig(self.config.clone()));
        self.sync_viewport_flags(ctx);
    }

    pub fn tray_available(&self) -> bool {
        self.tray.is_available()
    }

    pub fn can_hide_to_tray(&self) -> bool {
        self.tray_available() && !self.is_wayland
    }

    /// Click-through is only applied when a system tray is active so the user can always disable it.
    pub fn effective_click_through(&self) -> bool {
        self.config.click_through && self.tray_available()
    }

    pub fn sync_viewport_flags(&self, ctx: &egui::Context) {
        let level = if self.config.always_on_top {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        };
        ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
        ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(
            self.effective_click_through(),
        ));
    }

    #[cfg(target_os = "linux")]
    fn schedule_viewport_resync(&mut self) {
        if !self.is_wayland {
            self.reapply_viewport_at = Some(Instant::now() + Duration::from_millis(120));
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn schedule_viewport_resync(&mut self) {}

    pub fn required_compact_height(&self) -> f32 {
        let state = read_dashboard_snapshot(&self.state);
        Self::required_compact_height_for(&state)
    }

    pub fn required_compact_height_for(state: &DashboardState) -> f32 {
        let mut h = 24.0 /* outer margin + 3px shell inset */ + 33.0 /* title bar + hairline */ + 28.0 /* footer + progress hairline */ + 16.0;
        let mut count = 0usize;
        for p in &state.providers {
            if matches!(p.status, crate::models::ProviderStatus::Disabled) {
                continue;
            }
            count += 1;
            let rows = p.buckets.len().min(2);
            // Card padding + header row (with emblem) + bucket rows + spacing
            let card_h = if rows == 0 {
                34.0
            } else {
                30.0 + (rows as f32) * 20.5
            };
            h += card_h + 6.0;
        }
        if count == 0 {
            h += 60.0;
        }
        h.clamp(180.0, 580.0)
    }

    pub fn apply_window_size_for_mode(&mut self, ctx: &egui::Context) {
        let size = if self.config.compact_mode && self.active_view == ActiveView::Overlay {
            let min_h = self.required_compact_height();
            self.last_auto_fit_height = min_h;
            let h = if self.config.compact_auto_fit {
                min_h
            } else {
                self.config.compact_size[1].clamp(160.0, 720.0)
            };
            egui::vec2(self.config.compact_size[0].clamp(250.0, 560.0), h)
        } else {
            egui::vec2(
                self.config.window_size[0].clamp(300.0, 720.0),
                self.config.window_size[1].clamp(300.0, 960.0),
            )
        };
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
        // Let the resize land before tracking geometry, or the old mode's size is saved for this one.
        self.last_saved_window = Instant::now();
    }

    /// Re-enter compact mode once the user leaves Settings/Sign-in, by whichever route.
    fn sync_mode_after_navigation(&mut self, ctx: &egui::Context) {
        if self.restore_compact && self.active_view == ActiveView::Overlay {
            self.restore_compact = false;
            self.config.compact_mode = true;
            self.pending_mode_resize = true;
        }
        if std::mem::take(&mut self.pending_mode_resize) {
            self.apply_window_size_for_mode(ctx);
            ctx.request_repaint();
        }
    }

    fn toggle_compact(&mut self, ctx: &egui::Context) {
        self.config.compact_mode = !self.config.compact_mode;
        self.active_view = ActiveView::Overlay;
        self.save_and_broadcast_config(ctx);
        self.apply_window_size_for_mode(ctx);
    }

    pub fn snap_to_corner(&mut self, ctx: &egui::Context, corner: ScreenCorner) {
        let margin = 16.0_f32;
        let taskbar_pad = 48.0_f32;
        let (monitor_size, win_size) = ctx.input(|i| {
            let vp = i.viewport();
            let mon = vp.monitor_size.unwrap_or(egui::vec2(1920.0, 1080.0));
            let win = vp
                .outer_rect
                .or(vp.inner_rect)
                .map(|r| r.size())
                .unwrap_or(egui::vec2(320.0, 320.0));
            (mon, win)
        });

        let pos = match corner {
            ScreenCorner::TopLeft => [margin, margin],
            ScreenCorner::TopRight => [(monitor_size.x - win_size.x - margin).max(0.0), margin],
            ScreenCorner::BottomLeft => [
                margin,
                (monitor_size.y - win_size.y - taskbar_pad).max(0.0),
            ],
            ScreenCorner::BottomRight => [
                (monitor_size.x - win_size.x - margin).max(0.0),
                (monitor_size.y - win_size.y - taskbar_pad).max(0.0),
            ],
        };

        self.config.window_pos = Some(pos);
        self.persist_config();
        ctx.send_viewport_cmd(ViewportCommand::OuterPosition(egui::pos2(pos[0], pos[1])));
    }

    fn ensure_non_compact_size(&mut self) {
        if self.config.compact_mode {
            self.config.compact_mode = false;
            self.restore_compact = true;
            self.pending_mode_resize = true;
        }
    }

    fn current_tray_check_state(&self) -> TrayCheckState {
        TrayCheckState {
            visible: self.is_visible,
            compact: self.config.compact_mode,
            always_on_top: self.config.always_on_top,
            click_through: self.effective_click_through(),
            global_hotkey_enabled: self.config.global_hotkey_enabled,
        }
    }

    fn copy_usage_summary(&mut self, ctx: &egui::Context) {
        let snap = read_dashboard_snapshot(&self.state);
        let now = chrono::Utc::now();
        let mut lines = Vec::new();
        for p in &snap.providers {
            if matches!(p.status, crate::models::ProviderStatus::Disabled) {
                continue;
            }
            if p.buckets.is_empty() {
                continue;
            }
            let parts: Vec<String> = p
                .buckets
                .iter()
                .map(|b| {
                    format!(
                        "{}: {:.0}% left (resets {})",
                        b.label,
                        b.remaining_percent,
                        b.countdown_text(now)
                    )
                })
                .collect();
            let mut line = format!("{} — {}", p.provider.display_name(), parts.join(" | "));
            if p.is_throttled {
                line.push_str(" [THROTTLED]");
            }
            if let Some(h) = snap.health_for(p.provider)
                && h.level.is_incident()
            {
                line.push_str(&format!(" [{}]", h.level.short_label()));
            }
            let tel = snap.telemetry_for(p.provider);
            if tel.today_total_tokens() > 0 {
                line.push_str(&format!(
                    " ({} tok today)",
                    crate::telemetry::ProviderTelemetry::format_tokens(tel.today_total_tokens())
                ));
            }
            lines.push(line);
        }
        if let Some(refill) = snap.next_refill(now) {
            lines.push(format!(
                "Next refill: {} {} in {}",
                refill.provider.display_name(),
                refill.window_short,
                refill.countdown_stack(now).as_str()
            ));
        }
        if lines.is_empty() {
            self.push_toast(true, "No active usage limits to copy yet".to_string());
        } else {
            ctx.copy_text(lines.join("\n"));
            self.push_toast(false, "Copied usage summary to clipboard".to_string());
        }
    }

    fn handle_tray_actions(&mut self, ctx: &egui::Context) {
        while let Ok(action) = self.tray.action_rx.try_recv() {
            match action {
                TrayAction::SetVisible(visible) => {
                    if !visible && !self.can_hide_to_tray() {
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                        continue;
                    }
                    self.is_visible = visible;
                    self.repaint_handle.set_visible(visible);
                    ctx.send_viewport_cmd(ViewportCommand::Visible(visible));
                    if visible {
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                        #[cfg(target_os = "linux")]
                        if !self.is_wayland
                            && let Some([x, y]) = self.config.window_pos
                        {
                            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(egui::pos2(x, y)));
                        }
                        self.sync_viewport_flags(ctx);
                        self.schedule_viewport_resync();
                        ctx.send_viewport_cmd(ViewportCommand::Focus);
                    }
                }
                TrayAction::ToggleCompact => {
                    self.config.compact_mode = !self.config.compact_mode;
                    if self.config.compact_mode {
                        self.active_view = ActiveView::Overlay;
                    }
                    self.save_and_broadcast_config(ctx);
                    self.apply_window_size_for_mode(ctx);
                }
                TrayAction::ToggleAlwaysOnTop => {
                    self.config.always_on_top = !self.config.always_on_top;
                    self.save_and_broadcast_config(ctx);
                }
                TrayAction::ToggleClickThrough => {
                    if !self.config.click_through && !self.tray_available() {
                        self.push_toast(
                            true,
                            "Click-through requires an active system tray to disable".to_string(),
                        );
                        continue;
                    }
                    self.config.click_through = !self.config.click_through;
                    self.save_and_broadcast_config(ctx);
                    let msg = if self.effective_click_through() {
                        "Click-through ON (disable from tray icon)".to_string()
                    } else {
                        "Click-through OFF".to_string()
                    };
                    self.push_toast(false, msg);
                }
                TrayAction::CopySummary => {
                    self.copy_usage_summary(ctx);
                }
                TrayAction::ForceRefresh => {
                    // Already dispatched directly from the tray callback so it works when hidden too.
                    self.push_toast(false, "Refreshing usage limits…".to_string());
                }
                TrayAction::OpenSettings => {
                    self.is_visible = true;
                    self.config.click_through = false;
                    self.active_view = ActiveView::Settings;
                    self.ensure_non_compact_size();
                    self.sync_viewport_flags(ctx);
                    self.schedule_viewport_resync();
                    self.apply_window_size_for_mode(ctx);
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                TrayAction::Quit => {
                    self.persist_config();
                    self.allow_exit = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
    }

    fn handle_auth_feedback(&mut self) {
        while let Ok(fb) = self.feedback_rx.try_recv() {
            match fb {
                AuthFeedback::Info(_p, msg) => {
                    self.auth_form.status_banner = Some((false, msg.clone()));
                    self.push_toast(false, msg);
                }
                AuthFeedback::Success(p, msg) => {
                    self.auth_form.status_banner = Some((false, msg.clone()));
                    self.push_toast(false, msg);
                    if self.active_view == ActiveView::Auth(p) {
                        self.active_view = ActiveView::Overlay;
                    }
                }
                AuthFeedback::Error(_p, msg) => {
                    self.auth_form.status_banner = Some((true, msg.clone()));
                    self.push_toast(true, msg);
                }
            }
        }
    }

    fn track_window_geometry(&mut self, ctx: &egui::Context) {
        if self.last_saved_window.elapsed() < Duration::from_secs(3) {
            return;
        }
        ctx.input(|i| {
            let vp = i.viewport();
            let mut changed = false;
            if let Some(outer) = vp.outer_rect {
                let pos = [outer.min.x, outer.min.y];
                if self.config.window_pos != Some(pos) {
                    self.config.window_pos = Some(pos);
                    changed = true;
                }
            }
            if let Some(inner) = vp.inner_rect {
                let sz = [inner.width(), inner.height()];
                if self.config.compact_mode {
                    if (sz[0] - self.config.compact_size[0]).abs() > 4.0
                        || (sz[1] - self.config.compact_size[1]).abs() > 4.0
                    {
                        self.config.compact_size = sz;
                        changed = true;
                    }
                } else if (sz[0] - self.config.window_size[0]).abs() > 4.0
                    || (sz[1] - self.config.window_size[1]).abs() > 4.0
                {
                    self.config.window_size = sz;
                    changed = true;
                }
            }
            if changed {
                self.config_dirty_since = Some(Instant::now());
                self.last_saved_window = Instant::now();
            }
        });
    }
}

impl eframe::App for UsageMonitorApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::TRANSPARENT.to_array()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.initialized_viewport {
            self.initialized_viewport = true;
            self.sync_viewport_flags(ctx);
            self.schedule_viewport_resync();
            self.apply_window_size_for_mode(ctx);
            #[cfg(target_os = "windows")]
            if self.repaint_handle.is_off_screen() {
                ctx.send_viewport_cmd(ViewportCommand::OuterPosition(egui::pos2(40.0, 40.0)));
            }
        }

        if let Some(due) = self.reapply_viewport_at
            && Instant::now() >= due
        {
            self.reapply_viewport_at = None;
            if self.is_visible {
                self.sync_viewport_flags(ctx);
            }
        }

        // React if the Linux system tray host appears or disappears dynamically.
        let tray_now = self.tray_available();
        if tray_now != self.last_tray_available {
            self.last_tray_available = tray_now;
            if !tray_now {
                if !self.is_visible {
                    self.is_visible = true;
                    self.repaint_handle.set_visible(true);
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    self.schedule_viewport_resync();
                }
                if self.config.click_through {
                    self.sync_viewport_flags(ctx);
                }
            } else if self.config.click_through {
                self.sync_viewport_flags(ctx);
            }
        }

        // Intercept OS close button: hide to system tray when a tray host is active,
        // otherwise exit cleanly so the window cannot become unreachable.
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_exit {
            if self.can_hide_to_tray() {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.is_visible = false;
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            } else {
                self.persist_config();
                self.allow_exit = true;
            }
        }

        self.handle_tray_actions(ctx);
        self.handle_auth_feedback();
        self.flush_debounced_config(self.allow_exit);
        self.repaint_handle.set_visible(self.is_visible);
        let check_state = self.current_tray_check_state();
        self.tray.sync_check_states(check_state);

        // When hidden in the system tray or minimized, skip UI layout/rendering and schedule ZERO
        // periodic repaints so idle CPU & GPU usage stays near 0%. Tray/OS events wake directly.
        if !self.is_visible || ctx.input(|i| i.viewport().minimized == Some(true)) {
            return;
        }

        // Single O(1) snapshot acquisition shared across header, body, auto-fit, and repaint timer.
        let snapshot = read_dashboard_snapshot(&self.state);

        // Keyboard shortcuts when focused: F5 / Ctrl+R refreshes; Ctrl+C copies summary; Esc goes back.
        let (force_refresh_key, copy_summary_key) = ctx.input(|i| {
            let refresh = i.key_pressed(egui::Key::F5)
                || (i.modifiers.command && i.key_pressed(egui::Key::R));
            let copy = self.active_view == ActiveView::Overlay
                && i.modifiers.command
                && i.key_pressed(egui::Key::C);
            (refresh, copy)
        });
        if force_refresh_key {
            let _ = self.poller_tx.send(PollerCommand::ForceRefresh);
            self.push_toast(false, "Refreshing usage limits…".to_string());
        }
        if copy_summary_key {
            self.copy_usage_summary(ctx);
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && self.active_view != ActiveView::Overlay {
            self.active_view = ActiveView::Overlay;
        }

        // Clear expired toast after 5 seconds and expired scroll-opacity HUD pill.
        if let Some((created, _, _)) = &self.toast
            && created.elapsed() > Duration::from_secs(5) {
                self.toast = None;
            }
        if let Some(until) = self.opacity_hud_until
            && Instant::now() >= until {
                self.opacity_hud_until = None;
            }

        let palette = theme_palette(self.config.theme);
        let click_through_active = self.effective_click_through();
        let pointer_inside = ctx.input(|i| i.pointer.hover_pos().is_some());
        let base_opacity = self.config.overlay_opacity.clamp(0.20, 0.98);
        let effective_opacity = if self.config.hover_brighten
            && pointer_inside
            && !click_through_active
        {
            base_opacity.max(0.95)
        } else {
            base_opacity
        };
        let alpha = (effective_opacity * 255.0) as u8;
        let bg_fill = Color32::from_rgba_unmultiplied(
            palette.bg_rgb.0,
            palette.bg_rgb.1,
            palette.bg_rgb.2,
            alpha,
        );
        let border_alpha = ((effective_opacity + 0.15).min(1.0) * 155.0) as u8;
        let border_color = if click_through_active {
            Color32::from_rgba_unmultiplied(56, 189, 248, 210)
        } else {
            Color32::from_rgba_unmultiplied(
                palette.border_rgb.0,
                palette.border_rgb.1,
                palette.border_rgb.2,
                border_alpha,
            )
        };

        // Inset the rounded glass shell 3px inside the OS viewport on all 4 sides so
        // OpenGL/DWM fractional DPI scaling never clips edges or anti-aliased rounded corners.
        let screen_rect = ctx.screen_rect();
        let shell_rect = screen_rect.shrink(3.0);
        let corner_r = 12.0_f32;
        let padding = if self.config.compact_mode { 9.0 } else { 12.0 };
        let content_rect = shell_rect.shrink(padding);

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| {
                let painter = ui.painter();

                // Soft dark outer rim strictly inside the 3px transparent margin (never hits 0px)
                painter.rect_stroke(
                    shell_rect.expand(1.2),
                    CornerRadius::same(corner_r as u8 + 1),
                    Stroke::new(1.2_f32, Color32::from_black_alpha(85)),
                    egui::StrokeKind::Inside,
                );

                // Main frosted-glass rounded shell with crisp Inside stroke (all 4 sides always visible)
                painter.rect(
                    shell_rect,
                    CornerRadius::same(corner_r as u8),
                    bg_fill,
                    Stroke::new(
                        if click_through_active { 1.5_f32 } else { 1.0_f32 },
                        border_color,
                    ),
                    egui::StrokeKind::Inside,
                );

                // Subtle top-edge specular sheen aligned cleanly inside the shell
                icons::paint_top_specular_sheen(painter, shell_rect, corner_r, 40);

                // Strictly clip all inner UI to content_rect so no child can push borders off-screen
                ui.scope_builder(egui::UiBuilder::new().max_rect(content_rect), |ui| {
                    ui.set_clip_rect(content_rect);
                    ui.set_min_size(content_rect.size());
                    ui.set_max_size(content_rect.size());

                    // Header / Drag bar
                    self.render_title_bar(ctx, ui, snapshot.is_refreshing);

                    // Crisp hairline separator below header
                    let sep_y = ui.cursor().top() + 3.0;
                    ui.painter().line_segment(
                        [
                            egui::pos2(content_rect.left(), sep_y),
                            egui::pos2(content_rect.right(), sep_y),
                        ],
                        Stroke::new(
                            0.75_f32,
                            Color32::from_rgba_unmultiplied(
                                palette.border_rgb.0,
                                palette.border_rgb.1,
                                palette.border_rgb.2,
                                40,
                            ),
                        ),
                    );
                    ui.add_space(7.0);

                    // Optional transient toast notification
                    if let Some((_, is_err, msg)) = &self.toast {
                        let (fill, text_col) = if *is_err {
                            (
                                Color32::from_rgba_unmultiplied(127, 29, 29, 215),
                                Color32::from_rgb(254, 202, 202),
                            )
                        } else {
                            (
                                Color32::from_rgba_unmultiplied(15, 118, 110, 195),
                                Color32::from_rgb(204, 251, 241),
                            )
                        };
                        egui::Frame::NONE
                            .fill(fill)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(8, 4))
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(msg).size(10.5).color(text_col),
                                    )
                                    .wrap(),
                                );
                            });
                        ui.add_space(5.0);
                    }

                    match self.active_view {
                        ActiveView::Overlay => overlay::render(self, &snapshot, ctx, ui),
                        ActiveView::Settings => settings::render(self, &snapshot, ctx, ui),
                        ActiveView::Auth(provider) => auth_modal::render(self, ctx, ui, provider),
                    }
                });
            });

        // Auto-grow/shrink compact HUD when provider buckets finish loading if auto-fit is enabled.
        if self.config.compact_mode
            && self.config.compact_auto_fit
            && self.active_view == ActiveView::Overlay
        {
            let needed_h = Self::required_compact_height_for(&snapshot);
            if (needed_h - self.last_auto_fit_height).abs() > 3.0 {
                self.last_auto_fit_height = needed_h;
                let w = self.config.compact_size[0].clamp(250.0, 560.0);
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(egui::vec2(w, needed_h)));
            }
        }

        self.sync_mode_after_navigation(ctx);
        self.handle_window_resize(ctx);
        self.track_window_geometry(ctx);
        self.repaint_handle.set_visible(self.is_visible);
        let end_check = self.current_tray_check_state();
        self.tray.sync_check_states(end_check);

        // Optional automated framebuffer capture (`--screenshot <raw_rgba_path>`)
        if let Some(target_path) = self.screenshot_path.as_ref() {
            let captured = ctx.input(|i| {
                i.events.iter().find_map(|ev| match ev {
                    egui::Event::Screenshot { image, .. } => Some(Arc::clone(image)),
                    _ => None,
                })
            });
            if let Some(img) = captured {
                let mut bytes = Vec::with_capacity(8 + img.pixels.len() * 4);
                bytes.extend_from_slice(&(img.size[0] as u32).to_le_bytes());
                bytes.extend_from_slice(&(img.size[1] as u32).to_le_bytes());
                for px in &img.pixels {
                    bytes.extend_from_slice(&px.to_array());
                }
                let _ = std::fs::write(target_path, bytes);
                self.allow_exit = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
            self.screenshot_frames = self.screenshot_frames.saturating_add(1);
            if self.screenshot_frames >= 8 && !self.screenshot_requested {
                self.screenshot_requested = true;
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
            }
            ctx.request_repaint();
            return;
        }

        // Adaptive repaint cadence when visible:
        // - 20fps (50ms) only while refresh spinner animates (~0.3–1s)
        // - Exact wakeup for short transient timers (reapply, opacity pill, config debounce, toast)
        // - 1s when hovered, within 10s of refresh, or showing a live seconds backoff countdown
        // - 5s–15s when passively sitting unhovered (cuts idle GPU frames by 80–93%)
        // - 30s in Settings/Auth where no countdown is shown.
        let now_utc = chrono::Utc::now();
        let now_inst = Instant::now();
        let has_expanded_backoff = !self.config.compact_mode
            && snapshot.providers.iter().any(|p| {
                p.backoff_until
                    .is_some_and(|u| u.signed_duration_since(now_utc).num_seconds() > 0)
            });
        let next_refresh_secs = snapshot
            .next_refresh_at
            .map(|t| t.signed_duration_since(now_utc).num_seconds());

        let repaint_delay = compute_repaint_delay(RepaintSignals {
            is_refreshing: snapshot.is_refreshing,
            reapply_in: self
                .reapply_viewport_at
                .map(|due| due.saturating_duration_since(now_inst)),
            opacity_hud_in: self
                .opacity_hud_until
                .map(|until| until.saturating_duration_since(now_inst)),
            config_flush_in: self.config_dirty_since.map(|since| {
                Duration::from_millis(600).saturating_sub(since.elapsed())
            }),
            toast_remaining: self
                .toast
                .as_ref()
                .map(|(created, _, _)| Duration::from_secs(5).saturating_sub(created.elapsed())),
            in_overlay: self.active_view == ActiveView::Overlay,
            click_through_active,
            pointer_inside,
            has_expanded_backoff,
            next_refresh_secs,
        });
        ctx.request_repaint_after(repaint_delay);
    }
}

impl UsageMonitorApp {
    /// Enable native OS resizing from the edges and corners of the frameless overlay,
    /// plus draw a subtle corner grip in the bottom-right corner.
    fn handle_window_resize(&mut self, ctx: &egui::Context) {
        if self.effective_click_through() {
            return;
        }

        let rect = ctx.screen_rect();
        let edge = 5.0_f32;
        let bottom_corner = 14.0_f32;
        let top_corner = 8.0_f32;

        // Paint a subtle bottom-right resize grip tucked neatly inside the 3px-inset shell
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("resize_grip"),
        ));
        let grip_col = Color32::from_rgba_unmultiplied(148, 163, 184, 95);
        let br = rect.shrink(3.0).right_bottom();
        painter.line_segment(
            [egui::pos2(br.x - 11.0, br.y - 5.0), egui::pos2(br.x - 5.0, br.y - 11.0)],
            Stroke::new(1.1_f32, grip_col),
        );
        painter.line_segment(
            [egui::pos2(br.x - 7.5, br.y - 5.0), egui::pos2(br.x - 5.0, br.y - 7.5)],
            Stroke::new(1.1_f32, grip_col),
        );

        let (hover_pos, primary_pressed) = ctx.input(|i| {
            (
                i.pointer.hover_pos(),
                i.pointer.button_pressed(egui::PointerButton::Primary),
            )
        });

        let Some(pos) = hover_pos else {
            return;
        };

        let left = pos.x <= rect.left() + edge;
        let right = pos.x >= rect.right() - edge;
        let top = pos.y <= rect.top() + edge;
        let bottom = pos.y >= rect.bottom() - edge;

        let in_br = pos.x >= rect.right() - bottom_corner && pos.y >= rect.bottom() - bottom_corner;
        let in_bl = pos.x <= rect.left() + bottom_corner && pos.y >= rect.bottom() - bottom_corner;
        let in_tr = pos.x >= rect.right() - top_corner && pos.y <= rect.top() + top_corner;
        let in_tl = pos.x <= rect.left() + top_corner && pos.y <= rect.top() + top_corner;

        let dir_and_cursor = if in_br || (right && bottom) {
            Some((ResizeDirection::SouthEast, CursorIcon::ResizeNwSe))
        } else if in_bl || (left && bottom) {
            Some((ResizeDirection::SouthWest, CursorIcon::ResizeNeSw))
        } else if in_tr || (right && top) {
            Some((ResizeDirection::NorthEast, CursorIcon::ResizeNeSw))
        } else if in_tl || (left && top) {
            Some((ResizeDirection::NorthWest, CursorIcon::ResizeNwSe))
        } else if right {
            Some((ResizeDirection::East, CursorIcon::ResizeHorizontal))
        } else if left {
            Some((ResizeDirection::West, CursorIcon::ResizeHorizontal))
        } else if bottom {
            Some((ResizeDirection::South, CursorIcon::ResizeVertical))
        } else if top {
            Some((ResizeDirection::North, CursorIcon::ResizeVertical))
        } else {
            None
        };

        if let Some((dir, cursor)) = dir_and_cursor {
            ctx.set_cursor_icon(cursor);
            if primary_pressed {
                if self.config.compact_mode && self.config.compact_auto_fit {
                    self.config.compact_auto_fit = false;
                }
                ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
            }
        }
    }
    fn render_title_bar(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, is_refreshing: bool) {
        let header_height = 24.0;
        let (rect, drag_resp) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), header_height),
            egui::Sense::click_and_drag(),
        );

        if drag_resp.drag_started_by(egui::PointerButton::Primary) {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        // Double-click title bar toggles Compact HUD <-> Expanded mode.
        if drag_resp.double_clicked() {
            self.toggle_compact(ctx);
        }
        // Scroll wheel over title bar smoothly adjusts overlay opacity (debounced disk write).
        if drag_resp.hovered() {
            let scroll_y = ctx.input(|i| i.smooth_scroll_delta.y);
            if scroll_y.abs() > 1.0 {
                let delta = if scroll_y > 0.0 { 0.04 } else { -0.04 };
                self.config.overlay_opacity = (self.config.overlay_opacity + delta).clamp(0.25, 0.98);
                self.opacity_hud_until = Some(Instant::now() + Duration::from_millis(1600));
                self.mark_config_dirty();
            }
        }

        // Right-click context menu on header for fast overlay control.
        let mut ctx_snap: Option<ScreenCorner> = None;
        let mut ctx_toggle_compact = false;
        let mut ctx_toggle_top = false;
        let mut ctx_toggle_ct = false;
        let mut ctx_opacity: Option<f32> = None;
        let mut ctx_refresh = false;
        let mut ctx_copy = false;
        let mut ctx_settings = false;
        let mut ctx_hide = false;
        let mut ctx_quit = false;
        let can_hide = self.can_hide_to_tray();
        let tray_ok = self.tray_available();
        let click_through_active = self.effective_click_through();

        drag_resp.context_menu(|ui| {
            if ui.button("Force Refresh All (F5)").clicked() {
                ctx_refresh = true;
                ui.close_menu();
            }
            if ui.button("Copy Usage Summary (Ctrl+C)").clicked() {
                ctx_copy = true;
                ui.close_menu();
            }
            if ui
                .button(if self.config.compact_mode {
                    "✓ Compact HUD"
                } else {
                    "  Compact HUD"
                })
                .clicked()
            {
                ctx_toggle_compact = true;
                ui.close_menu();
            }
            if ui
                .button(if self.config.always_on_top {
                    "✓ Always on Top"
                } else {
                    "  Always on Top"
                })
                .clicked()
            {
                ctx_toggle_top = true;
                ui.close_menu();
            }
            if ui
                .add_enabled(
                    tray_ok,
                    egui::Button::new(if click_through_active {
                        "✓ Click-Through"
                    } else if tray_ok {
                        "  Click-Through (tray to disable)"
                    } else {
                        "  Click-Through (needs system tray)"
                    }),
                )
                .clicked()
            {
                ctx_toggle_ct = true;
                ui.close_menu();
            }
            ui.separator();
            ui.menu_button("Snap to Corner", |ui| {
                if ui.button("Top-Left").clicked() {
                    ctx_snap = Some(ScreenCorner::TopLeft);
                    ui.close_menu();
                }
                if ui.button("Top-Right").clicked() {
                    ctx_snap = Some(ScreenCorner::TopRight);
                    ui.close_menu();
                }
                if ui.button("Bottom-Left").clicked() {
                    ctx_snap = Some(ScreenCorner::BottomLeft);
                    ui.close_menu();
                }
                if ui.button("Bottom-Right").clicked() {
                    ctx_snap = Some(ScreenCorner::BottomRight);
                    ui.close_menu();
                }
            });
            ui.menu_button("Opacity", |ui| {
                for &(label, val) in &[("45%", 0.45f32), ("65%", 0.65), ("84%", 0.84), ("96%", 0.96)] {
                    if ui.button(label).clicked() {
                        ctx_opacity = Some(val);
                        ui.close_menu();
                    }
                }
            });
            ui.separator();
            if ui.button("Settings & Accounts").clicked() {
                ctx_settings = true;
                ui.close_menu();
            }
            if ui
                .button(if can_hide {
                    "Hide to System Tray"
                } else {
                    "Minimize Window"
                })
                .clicked()
            {
                ctx_hide = true;
                ui.close_menu();
            }
            if !can_hide && ui.button("Quit AI Usage Monitor").clicked() {
                ctx_quit = true;
                ui.close_menu();
            }
        });

        if ctx_refresh {
            let _ = self.poller_tx.send(PollerCommand::ForceRefresh);
        }
        if ctx_copy {
            self.copy_usage_summary(ctx);
        }
        if ctx_toggle_compact {
            self.toggle_compact(ctx);
        }
        if ctx_toggle_top {
            self.config.always_on_top = !self.config.always_on_top;
            self.save_and_broadcast_config(ctx);
        }
        if ctx_toggle_ct {
            self.config.click_through = !self.config.click_through;
            self.save_and_broadcast_config(ctx);
        }
        if let Some(op) = ctx_opacity {
            self.config.overlay_opacity = op;
            self.save_and_broadcast_config(ctx);
        }
        if let Some(corner) = ctx_snap {
            self.snap_to_corner(ctx, corner);
        }
        if ctx_settings {
            self.active_view = ActiveView::Settings;
            self.ensure_non_compact_size();
            self.apply_window_size_for_mode(ctx);
        }
        if ctx_hide {
            if can_hide {
                self.is_visible = false;
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            } else {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
            }
        }
        if ctx_quit {
            self.persist_config();
            self.allow_exit = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }

        let palette = theme_palette(self.config.theme);

        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            ui.horizontal_centered(|ui| {
                // Live glowing status dot (pulses softly when refreshing)
                let dot_color = if click_through_active || is_refreshing {
                    Color32::from_rgb(56, 189, 248)
                } else {
                    Color32::from_rgb(52, 211, 153)
                };
                let (dot_rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                let dc = dot_rect.center();
                let halo_r = if is_refreshing {
                    let t = (ctx.input(|i| i.time) as f32 * 5.0).sin() * 0.5 + 0.5;
                    4.5 + t * 2.2
                } else {
                    5.2
                };
                ui.painter().circle_filled(
                    dc,
                    halo_r,
                    Color32::from_rgba_unmultiplied(dot_color.r(), dot_color.g(), dot_color.b(), 48),
                );
                ui.painter().circle_filled(dc, 3.1, dot_color);

                let title = match self.active_view {
                    ActiveView::Overlay => {
                        if self.config.compact_mode {
                            "AI Limits"
                        } else {
                            "AI Usage Monitor"
                        }
                    }
                    ActiveView::Settings => "Settings",
                    ActiveView::Auth(p) => match p {
                        ProviderId::Antigravity => "Sign in · Antigravity",
                        ProviderId::Claude => "Sign in · Claude",
                        ProviderId::ChatGpt => "Sign in · ChatGPT",
                    },
                };

                ui.label(
                    egui::RichText::new(title)
                        .size(12.5)
                        .strong()
                        .color(palette.text_primary),
                );

                if click_through_active {
                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(56, 189, 248, 40))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(egui::Margin::symmetric(4, 1))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new("PASS")
                                    .size(8.5)
                                    .strong()
                                    .color(Color32::from_rgb(125, 211, 252)),
                            );
                        });
                } else if self.opacity_hud_until.is_some() {
                    let pct = (self.config.overlay_opacity * 100.0).round() as u32;
                    let mut op_buf = StackStr::<16>::new();
                    let _ = write!(op_buf, "Opacity {pct}%");
                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(56, 189, 248, 38))
                        .stroke(Stroke::new(
                            0.7_f32,
                            Color32::from_rgba_unmultiplied(125, 211, 252, 95),
                        ))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(egui::Margin::symmetric(5, 1))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(op_buf.as_str())
                                    .size(9.0)
                                    .monospace()
                                    .strong()
                                    .color(Color32::from_rgb(186, 230, 253)),
                            );
                        });
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;

                    // Hide to tray (or minimize when no system tray host is present)
                    if icons::header_icon_button(
                        ui,
                        icons::HeaderIcon::Minimize,
                        false,
                        if can_hide {
                            "Hide to system tray"
                        } else {
                            "Minimize window"
                        },
                    )
                    .clicked()
                    {
                        if can_hide {
                            self.is_visible = false;
                            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
                        } else {
                            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                        }
                    }

                    // Settings toggle
                    let settings_active = self.active_view == ActiveView::Settings;
                    if icons::header_icon_button(
                        ui,
                        icons::HeaderIcon::Settings,
                        settings_active,
                        "Settings & Accounts",
                    )
                    .clicked()
                    {
                        if settings_active {
                            self.active_view = ActiveView::Overlay;
                            self.apply_window_size_for_mode(ctx);
                        } else {
                            self.active_view = ActiveView::Settings;
                            self.ensure_non_compact_size();
                            self.apply_window_size_for_mode(ctx);
                        }
                    }

                    // Compact / Expanded toggle
                    let compact_tip = if self.config.compact_mode {
                        "Expand dashboard (or double-click header)"
                    } else {
                        "Compact HUD overlay (or double-click header)"
                    };
                    if icons::header_icon_button(
                        ui,
                        icons::HeaderIcon::Compact {
                            is_compact: self.config.compact_mode,
                        },
                        self.config.compact_mode,
                        compact_tip,
                    )
                    .clicked()
                    {
                        self.toggle_compact(ctx);
                    }

                    // Always-on-top pin
                    if icons::header_icon_button(
                        ui,
                        icons::HeaderIcon::Pin,
                        self.config.always_on_top,
                        "Toggle Always-on-Top",
                    )
                    .clicked()
                    {
                        self.config.always_on_top = !self.config.always_on_top;
                        self.save_and_broadcast_config(ctx);
                    }

                    // Force refresh
                    if icons::header_icon_button(
                        ui,
                        icons::HeaderIcon::Refresh {
                            spinning: is_refreshing,
                        },
                        is_refreshing,
                        "Force refresh now (F5)",
                    )
                    .clicked()
                    {
                        let _ = self.poller_tx.send(PollerCommand::ForceRefresh);
                    }
                });
            });
        });
    }
}

pub fn provider_accent_color(provider: ProviderId) -> Color32 {
    match provider {
        ProviderId::Antigravity => Color32::from_rgb(99, 179, 255),
        ProviderId::Claude => Color32::from_rgb(245, 158, 107),
        ProviderId::ChatGpt => Color32::from_rgb(52, 211, 153),
    }
}

pub fn remaining_bar_color(remaining_percent: f64) -> Color32 {
    if remaining_percent <= 15.0 {
        Color32::from_rgb(248, 113, 113) // Rose/Red
    } else if remaining_percent <= 40.0 {
        Color32::from_rgb(251, 191, 36) // Amber
    } else {
        Color32::from_rgb(52, 211, 153) // Emerald
    }
}

#[derive(Clone, Copy)]
struct RepaintSignals {
    is_refreshing: bool,
    reapply_in: Option<Duration>,
    opacity_hud_in: Option<Duration>,
    config_flush_in: Option<Duration>,
    toast_remaining: Option<Duration>,
    in_overlay: bool,
    click_through_active: bool,
    pointer_inside: bool,
    has_expanded_backoff: bool,
    next_refresh_secs: Option<i64>,
}

fn compute_repaint_delay(s: RepaintSignals) -> Duration {
    if s.is_refreshing {
        return Duration::from_millis(50);
    }

    let mut delay = if !s.in_overlay {
        Duration::from_secs(30)
    } else if s.click_through_active {
        Duration::from_secs(15)
    } else if s.pointer_inside
        || s.has_expanded_backoff
        || s.next_refresh_secs.is_none_or(|rem| rem <= 10)
    {
        Duration::from_secs(1)
    } else if s.next_refresh_secs.is_some_and(|rem| rem > 65) {
        Duration::from_secs(15)
    } else {
        Duration::from_secs(5)
    };

    if let Some(d) = s.reapply_in {
        delay = delay.min(d.max(Duration::from_millis(16)));
    }
    if let Some(d) = s.opacity_hud_in {
        delay = delay.min(d.max(Duration::from_millis(50)));
    }
    if let Some(d) = s.config_flush_in {
        delay = delay.min(d.max(Duration::from_millis(50)));
    }
    if let Some(d) = s.toast_remaining {
        delay = delay.min(d.max(Duration::from_millis(100)));
    }
    delay
}

fn apply_dark_theme(ctx: &egui::Context) {
    ctx.options_mut(|opts| {
        opts.theme_preference = egui::ThemePreference::Dark;
    });
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::TRANSPARENT;
    visuals.panel_fill = Color32::TRANSPARENT;
    visuals.popup_shadow = egui::epaint::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(140),
    };
    visuals.menu_corner_radius = CornerRadius::same(8);
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.widgets.noninteractive.fg_stroke.color = Color32::from_rgb(226, 232, 240);
    visuals.widgets.inactive.bg_fill = Color32::from_rgba_unmultiplied(30, 41, 59, 175);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
    visuals.widgets.hovered.bg_fill = Color32::from_rgba_unmultiplied(51, 65, 85, 220);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
    visuals.widgets.active.bg_fill = Color32::from_rgba_unmultiplied(56, 189, 248, 185);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(56, 189, 248, 85);
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::from_rgb(125, 211, 252));
    ctx.set_visuals(visuals);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_repaint_backs_off_when_passive_and_accelerates_when_active() {
        let base = RepaintSignals {
            is_refreshing: false,
            reapply_in: None,
            opacity_hud_in: None,
            config_flush_in: None,
            toast_remaining: None,
            in_overlay: true,
            click_through_active: false,
            pointer_inside: false,
            has_expanded_backoff: false,
            next_refresh_secs: Some(45),
        };
        assert_eq!(compute_repaint_delay(base), Duration::from_secs(5));

        let long_wait = RepaintSignals {
            next_refresh_secs: Some(120),
            ..base
        };
        assert_eq!(compute_repaint_delay(long_wait), Duration::from_secs(15));

        let hovered = RepaintSignals {
            pointer_inside: true,
            ..base
        };
        assert_eq!(compute_repaint_delay(hovered), Duration::from_secs(1));

        let click_through = RepaintSignals {
            click_through_active: true,
            ..base
        };
        assert_eq!(compute_repaint_delay(click_through), Duration::from_secs(15));

        let settings = RepaintSignals {
            in_overlay: false,
            ..base
        };
        assert_eq!(compute_repaint_delay(settings), Duration::from_secs(30));

        let refreshing = RepaintSignals {
            is_refreshing: true,
            ..base
        };
        assert_eq!(compute_repaint_delay(refreshing), Duration::from_millis(50));
    }
}
