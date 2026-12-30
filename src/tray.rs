use crate::poller::{PollerCommand, SharedRepaintHandle};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "windows")]
use std::sync::atomic::AtomicU32;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use tokio::sync::mpsc::UnboundedSender;

#[cfg(target_os = "windows")]
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
#[cfg(target_os = "windows")]
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

/// Actions emitted by the system tray icon, menu, global hotkey, or single-instance IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    SetVisible(bool),
    ToggleCompact,
    ToggleAlwaysOnTop,
    ToggleClickThrough,
    CopySummary,
    ForceRefresh,
    OpenSettings,
    Quit,
}

/// Current checkmark & hotkey states mirrored onto the system tray thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayCheckState {
    pub visible: bool,
    pub compact: bool,
    pub always_on_top: bool,
    pub click_through: bool,
    pub global_hotkey_enabled: bool,
}

/// Live visual payload sent from the background poller to update the tray icon & tooltip.
#[derive(Debug, Clone)]
pub struct TrayUpdate {
    pub tooltip: String,
    /// Remaining % (0.0..=100.0) for [Antigravity, Claude, ChatGPT]; None if unavailable.
    pub levels: [Option<f64>; 3],
    /// Highlight the icon border when any active quota is at or below the low-quota threshold.
    pub low_alert: bool,
}

/// Sender that delivers `TrayUpdate`s to the dedicated tray thread and wakes its OS message loop
/// immediately so the dynamic icon & tooltip update even while the overlay window is hidden.
#[derive(Clone)]
pub struct TrayUpdateSender {
    #[cfg(target_os = "linux")]
    tx: UnboundedSender<TrayUpdate>,
    #[cfg(not(target_os = "linux"))]
    tx: mpsc::Sender<TrayUpdate>,
    #[cfg(target_os = "windows")]
    thread_id: Arc<AtomicU32>,
}

impl TrayUpdateSender {
    pub fn send(&self, update: TrayUpdate) {
        let _ = self.tx.send(update);
        #[cfg(target_os = "windows")]
        {
            win32_tray::wake_thread(self.thread_id.load(Ordering::Relaxed));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IconSignature {
    bar_ends: [u8; 3],
    color_tiers: [u8; 3],
    low_alert: bool,
}

/// Platform handle for syncing checkmarks, checking tray availability, and receiving actions.
pub struct TrayController {
    #[cfg(target_os = "linux")]
    check_tx: UnboundedSender<TrayCheckState>,
    #[cfg(not(target_os = "linux"))]
    check_tx: mpsc::Sender<TrayCheckState>,
    #[cfg(target_os = "windows")]
    thread_id: Arc<AtomicU32>,
    #[cfg(target_os = "linux")]
    linux_task: Option<LinuxTrayTask>,
    available: Arc<AtomicBool>,
    last_check_state: TrayCheckState,
    pub action_rx: mpsc::Receiver<TrayAction>,
    pub action_tx: mpsc::Sender<TrayAction>,
    pub update_sender: TrayUpdateSender,
}

#[cfg(target_os = "linux")]
pub struct LinuxTrayTask {
    initial_checks: TrayCheckState,
    action_tx: mpsc::Sender<TrayAction>,
    repaint: Arc<SharedRepaintHandle>,
    available: Arc<AtomicBool>,
    check_rx: tokio::sync::mpsc::UnboundedReceiver<TrayCheckState>,
    update_rx: tokio::sync::mpsc::UnboundedReceiver<TrayUpdate>,
}

#[cfg(target_os = "linux")]
impl LinuxTrayTask {
    /// Run the D-Bus StatusNotifierItem loop directly inside an existing Tokio runtime
    /// (shares the background poller thread so zero extra OS threads or reactors are created).
    pub async fn run(self) {
        linux_tray::run(
            self.initial_checks,
            self.action_tx,
            self.repaint,
            self.available,
            self.check_rx,
            self.update_rx,
        )
        .await;
    }

    /// Fallback for preview/demo runs that don't start the background poller runtime.
    pub fn spawn_standalone_thread(self) {
        let _ = std::thread::Builder::new()
            .name("linux-tray".to_string())
            .stack_size(512 * 1024)
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    log::warn!("Could not start async runtime for Linux system tray");
                    return;
                };
                rt.block_on(self.run());
            });
    }
}

impl TrayController {
    #[cfg(target_os = "linux")]
    pub fn take_linux_tray_task(&mut self) -> Option<LinuxTrayTask> {
        self.linux_task.take()
    }
    /// Returns true if a desktop system tray host is currently active and showing our icon.
    /// On Linux this updates dynamically as `org.kde.StatusNotifierWatcher` comes online/offline
    /// (e.g. KDE Plasma, XFCE, Waybar, or GNOME with the AppIndicator extension).
    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    /// Synchronize native checkmarks (and Windows global hotkey registration) whenever state changes.
    /// No-ops immediately (0 OS calls) when unchanged.
    pub fn sync_check_states(&mut self, state: TrayCheckState) {
        if self.last_check_state == state {
            return;
        }
        self.last_check_state = state;
        let _ = self.check_tx.send(state);
        #[cfg(target_os = "windows")]
        {
            win32_tray::wake_thread(self.thread_id.load(Ordering::Relaxed));
        }
    }
}

static TRAY_POLLER_TX: OnceLock<Mutex<Option<UnboundedSender<PollerCommand>>>> = OnceLock::new();

/// Attach the background poller channel so tray "Force Refresh Now" works even while hidden.
pub fn attach_poller_sender(tx: UnboundedSender<PollerCommand>) {
    let slot = TRAY_POLLER_TX.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(tx);
    }
}

/// Trigger a ForceRefresh directly on the background poller (used by tray menu & `--refresh` IPC).
pub fn trigger_poller_refresh() {
    if let Some(slot) = TRAY_POLLER_TX.get()
        && let Ok(guard) = slot.lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(PollerCommand::ForceRefresh);
    }
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn dispatch_tray_action(
    act: TrayAction,
    action_tx: &mpsc::Sender<TrayAction>,
    repaint: &SharedRepaintHandle,
) {
    if act == TrayAction::ForceRefresh {
        trigger_poller_refresh();
    }

    let _ = action_tx.send(act);

    match act {
        TrayAction::SetVisible(true) | TrayAction::OpenSettings => {
            repaint.wake_and_show_window();
        }
        TrayAction::Quit => {
            repaint.wake_for_shutdown();
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(450));
                std::process::exit(0);
            });
        }
        _ => {
            repaint.request_repaint();
        }
    }
}

/// Initialize the cross-platform system tray on a lightweight dedicated event thread so
/// dynamic tray icon, tooltip, checkmarks, and global hotkey (`Ctrl+Alt+U` on Windows)
/// remain 100% live even while the overlay window is hidden.
pub fn init_tray(
    repaint: Arc<SharedRepaintHandle>,
    initial_checks: TrayCheckState,
) -> TrayController {
    let (action_tx, action_rx) = mpsc::channel::<TrayAction>();

    #[cfg(target_os = "windows")]
    {
        let (check_tx, check_rx) = mpsc::channel::<TrayCheckState>();
        let (update_tx, update_rx) = mpsc::channel::<TrayUpdate>();
        let available = Arc::new(AtomicBool::new(true));
        let available_clone = available.clone();
        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_clone = thread_id.clone();
        let action_tx_clone = action_tx.clone();
        let repaint_clone = repaint.clone();

        let _ = std::thread::Builder::new()
            .name("win32-tray".to_string())
            .stack_size(256 * 1024)
            .spawn(move || {
                let my_tid = win32_tray::current_thread_id();
                tid_clone.store(my_tid, Ordering::Release);

                let (menu, ids, check_items) = win32_menu::build_menu(initial_checks);
                let initial_sig = compute_icon_signature(&[None, None, None], false);
                let tray_icon = match render_tray_icon_from_sig(initial_sig) {
                    Ok(icon) => TrayIconBuilder::new()
                        .with_menu(Box::new(menu))
                        .with_tooltip("AI Usage Monitor — Starting…")
                        .with_icon(icon)
                        .build()
                        .ok(),
                    Err(_) => None,
                };
                available_clone.store(tray_icon.is_some(), Ordering::Release);

                win32_menu::spawn_event_forwarders(
                    ids,
                    action_tx_clone.clone(),
                    repaint_clone.clone(),
                );

                let mut hotkey_registered = false;
                if initial_checks.global_hotkey_enabled {
                    hotkey_registered = win32_tray::register_toggle_hotkey();
                }

                let mut last_tooltip = String::new();
                let mut last_sig = Some(initial_sig);

                // Kernel-blocking Win32 message loop: 0.0% idle CPU, instant wake on tray clicks,
                // Ctrl+Alt+U hotkey, or WM_APP_SYNC updates from the poller/UI.
                win32_tray::run_message_loop(
                    || {
                        // Ctrl+Alt+U pressed anywhere in Windows
                        let want_show = !repaint_clone.is_visible();
                        dispatch_tray_action(
                            TrayAction::SetVisible(want_show),
                            &action_tx_clone,
                            &repaint_clone,
                        );
                    },
                    || {
                        // Drain checkmark & hotkey updates
                        let mut latest_check: Option<TrayCheckState> = None;
                        while let Ok(st) = check_rx.try_recv() {
                            latest_check = Some(st);
                        }
                        if let Some(st) = latest_check {
                            check_items.apply(st);
                            if st.global_hotkey_enabled && !hotkey_registered {
                                hotkey_registered = win32_tray::register_toggle_hotkey();
                            } else if !st.global_hotkey_enabled && hotkey_registered {
                                win32_tray::unregister_toggle_hotkey();
                                hotkey_registered = false;
                            }
                        }

                        // Drain live tooltip & dynamic 3-bar icon updates (works even while hidden!)
                        let mut latest_upd: Option<TrayUpdate> = None;
                        while let Ok(upd) = update_rx.try_recv() {
                            latest_upd = Some(upd);
                        }
                        if let (Some(upd), Some(icon)) = (latest_upd, tray_icon.as_ref()) {
                            if upd.tooltip != last_tooltip {
                                let _ = icon.set_tooltip(Some(&upd.tooltip));
                                last_tooltip = upd.tooltip;
                            }
                            let sig = compute_icon_signature(&upd.levels, upd.low_alert);
                            if last_sig != Some(sig)
                                && let Ok(bitmap) = render_tray_icon_from_sig(sig)
                            {
                                let _ = icon.set_icon(Some(bitmap));
                                last_sig = Some(sig);
                            }
                        }
                    },
                );

                if hotkey_registered {
                    win32_tray::unregister_toggle_hotkey();
                }
            });

        let update_sender = TrayUpdateSender {
            tx: update_tx,
            thread_id: thread_id.clone(),
        };

        TrayController {
            check_tx,
            thread_id,
            available,
            last_check_state: initial_checks,
            action_rx,
            action_tx,
            update_sender,
        }
    }

    #[cfg(target_os = "linux")]
    {
        let (check_tx, check_rx) = tokio::sync::mpsc::unbounded_channel::<TrayCheckState>();
        let (update_tx, update_rx) = tokio::sync::mpsc::unbounded_channel::<TrayUpdate>();
        let available = Arc::new(AtomicBool::new(false));

        let linux_task = LinuxTrayTask {
            initial_checks,
            action_tx: action_tx.clone(),
            repaint,
            available: available.clone(),
            check_rx,
            update_rx,
        };

        TrayController {
            check_tx,
            linux_task: Some(linux_task),
            available,
            last_check_state: initial_checks,
            action_rx,
            action_tx,
            update_sender: TrayUpdateSender { tx: update_tx },
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let (check_tx, _check_rx) = mpsc::channel::<TrayCheckState>();
        let (update_tx, _update_rx) = mpsc::channel::<TrayUpdate>();
        let _ = repaint;
        TrayController {
            check_tx,
            available: Arc::new(AtomicBool::new(false)),
            last_check_state: initial_checks,
            action_rx,
            action_tx,
            update_sender: TrayUpdateSender { tx: update_tx },
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_tray {
    use super::{
        compute_icon_signature, dispatch_tray_action, render_rgba_from_sig, IconSignature,
        TrayAction, TrayCheckState, TrayUpdate, ICON_H, ICON_W,
    };
    use crate::poller::SharedRepaintHandle;
    use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
    use ksni::TrayMethods;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use tokio::sync::mpsc::UnboundedReceiver;

    struct LinuxTray {
        checks: TrayCheckState,
        tooltip_title: String,
        tooltip_body: String,
        icon: ksni::Icon,
        action_tx: mpsc::Sender<TrayAction>,
        repaint: Arc<SharedRepaintHandle>,
        available: Arc<AtomicBool>,
        went_offline: Arc<AtomicBool>,
    }

    impl LinuxTray {
        fn new(
            initial_checks: TrayCheckState,
            initial_sig: IconSignature,
            action_tx: mpsc::Sender<TrayAction>,
            repaint: Arc<SharedRepaintHandle>,
            available: Arc<AtomicBool>,
            went_offline: Arc<AtomicBool>,
        ) -> Self {
            Self {
                checks: initial_checks,
                tooltip_title: "AI Usage Monitor".to_string(),
                tooltip_body: "Starting…".to_string(),
                icon: render_ksni_icon_from_sig(initial_sig),
                action_tx,
                repaint,
                available,
                went_offline,
            }
        }

        fn set_tooltip(&mut self, tooltip: &str) {
            let mut lines = tooltip.lines();
            self.tooltip_title = lines.next().unwrap_or("AI Usage Monitor").to_string();
            self.tooltip_body = lines.collect::<Vec<_>>().join("\n");
        }

        fn toggle_visible(&self) {
            let want_show = !self.repaint.is_visible();
            dispatch_tray_action(
                TrayAction::SetVisible(want_show),
                &self.action_tx,
                &self.repaint,
            );
        }
    }

    impl ksni::Tray for LinuxTray {
        fn id(&self) -> String {
            "ai-usage-monitor".to_string()
        }

        fn title(&self) -> String {
            "AI Usage Monitor".to_string()
        }

        fn category(&self) -> ksni::Category {
            ksni::Category::ApplicationStatus
        }

        fn status(&self) -> ksni::Status {
            ksni::Status::Active
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            vec![self.icon.clone()]
        }

        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip {
                icon_name: String::new(),
                icon_pixmap: vec![self.icon.clone()],
                title: self.tooltip_title.clone(),
                description: self.tooltip_body.clone(),
            }
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            self.toggle_visible();
        }

        fn secondary_activate(&mut self, _x: i32, _y: i32) {
            self.toggle_visible();
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            vec![
                CheckmarkItem {
                    label: "Show Overlay".to_string(),
                    checked: self.checks.visible,
                    activate: Box::new(|this: &mut Self| {
                        this.toggle_visible();
                    }),
                    ..Default::default()
                }
                .into(),
                CheckmarkItem {
                    label: "Compact HUD".to_string(),
                    checked: self.checks.compact,
                    activate: Box::new(|this: &mut Self| {
                        dispatch_tray_action(
                            TrayAction::ToggleCompact,
                            &this.action_tx,
                            &this.repaint,
                        );
                    }),
                    ..Default::default()
                }
                .into(),
                CheckmarkItem {
                    label: "Always on Top".to_string(),
                    checked: self.checks.always_on_top,
                    activate: Box::new(|this: &mut Self| {
                        dispatch_tray_action(
                            TrayAction::ToggleAlwaysOnTop,
                            &this.action_tx,
                            &this.repaint,
                        );
                    }),
                    ..Default::default()
                }
                .into(),
                CheckmarkItem {
                    label: "Click-Through".to_string(),
                    checked: self.checks.click_through,
                    activate: Box::new(|this: &mut Self| {
                        dispatch_tray_action(
                            TrayAction::ToggleClickThrough,
                            &this.action_tx,
                            &this.repaint,
                        );
                    }),
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
                StandardItem {
                    label: "Force Refresh Now".to_string(),
                    activate: Box::new(|this: &mut Self| {
                        dispatch_tray_action(
                            TrayAction::ForceRefresh,
                            &this.action_tx,
                            &this.repaint,
                        );
                    }),
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: "Copy Usage Summary".to_string(),
                    activate: Box::new(|this: &mut Self| {
                        dispatch_tray_action(
                            TrayAction::CopySummary,
                            &this.action_tx,
                            &this.repaint,
                        );
                    }),
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: "Settings & Accounts".to_string(),
                    activate: Box::new(|this: &mut Self| {
                        dispatch_tray_action(
                            TrayAction::OpenSettings,
                            &this.action_tx,
                            &this.repaint,
                        );
                    }),
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
                StandardItem {
                    label: "Quit AI Usage Monitor".to_string(),
                    activate: Box::new(|this: &mut Self| {
                        dispatch_tray_action(TrayAction::Quit, &this.action_tx, &this.repaint);
                    }),
                    ..Default::default()
                }
                .into(),
            ]
        }

        fn watcher_online(&self) {
            log::info!("Linux system tray (StatusNotifierWatcher) connected");
            self.available.store(true, Ordering::Release);
            self.repaint.request_repaint();
        }

        fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
            log::info!("Linux system tray host not active ({reason:?}); waiting for one");
            self.went_offline.store(true, Ordering::Release);
            self.available.store(false, Ordering::Release);
            self.repaint.request_repaint();
            // Keep watching D-Bus in case a tray host starts later (e.g. GNOME AppIndicator
            // extension enabled or desktop panel restarted).
            true
        }
    }

    pub fn render_ksni_icon_from_sig(sig: IconSignature) -> ksni::Icon {
        let mut data = render_rgba_from_sig(sig);
        rgba_to_argb_network_order(&mut data);
        ksni::Icon {
            width: ICON_W as i32,
            height: ICON_H as i32,
            data,
        }
    }

    /// Convert RGBA8 pixel bytes `[R, G, B, A]` into big-endian ARGB32 `[A, R, G, B]`
    /// as required by the freedesktop/KDE StatusNotifierItem `IconPixmap` specification.
    pub fn rgba_to_argb_network_order(bytes: &mut [u8]) {
        for px in bytes.chunks_exact_mut(4) {
            px.rotate_right(1);
        }
    }

    pub async fn run(
        initial_checks: TrayCheckState,
        action_tx: mpsc::Sender<TrayAction>,
        repaint: Arc<SharedRepaintHandle>,
        available: Arc<AtomicBool>,
        mut check_rx: UnboundedReceiver<TrayCheckState>,
        mut update_rx: UnboundedReceiver<TrayUpdate>,
    ) {
        let initial_sig = compute_icon_signature(&[None, None, None], false);
        let went_offline = Arc::new(AtomicBool::new(false));
        let tray = LinuxTray::new(
            initial_checks,
            initial_sig,
            action_tx.clone(),
            repaint.clone(),
            available.clone(),
            went_offline.clone(),
        );

        // Try standard SNI registration first; fall back to disabling well-known bus
        // name ownership for sandboxed environments (e.g. Flatpak).
        let handle = match tray.assume_sni_available(true).spawn().await {
            Ok(h) => h,
            Err(first_err) => {
                went_offline.store(false, Ordering::Release);
                let retry_tray = LinuxTray::new(
                    initial_checks,
                    initial_sig,
                    action_tx,
                    repaint.clone(),
                    available.clone(),
                    went_offline.clone(),
                );
                match retry_tray
                    .disable_dbus_name(true)
                    .assume_sni_available(true)
                    .spawn()
                    .await
                {
                    Ok(h) => h,
                    Err(err) => {
                        log::info!(
                            "Linux system tray unavailable ({first_err}; retry: {err})"
                        );
                        available.store(false, Ordering::Release);
                        repaint.request_repaint();
                        return;
                    }
                }
            }
        };

        if !went_offline.load(Ordering::Acquire) {
            log::info!("Linux system tray (StatusNotifierItem) active");
            available.store(true, Ordering::Release);
            repaint.request_repaint();
        }

        let mut last_tooltip = String::new();
        let mut last_sig = Some(initial_sig);

        // Zero-polling async event loop: blocks until a checkmark or usage update arrives.
        loop {
            tokio::select! {
                maybe_check = check_rx.recv() => {
                    let Some(mut latest) = maybe_check else { break; };
                    while let Ok(next) = check_rx.try_recv() {
                        latest = next;
                    }
                    let _ = handle.update(move |t| {
                        t.checks = latest;
                    }).await;
                }
                maybe_upd = update_rx.recv() => {
                    let Some(mut latest) = maybe_upd else { break; };
                    while let Ok(next) = update_rx.try_recv() {
                        latest = next;
                    }
                    let sig = compute_icon_signature(&latest.levels, latest.low_alert);
                    let tooltip_changed = latest.tooltip != last_tooltip;
                    let icon_changed = last_sig != Some(sig);
                    if !tooltip_changed && !icon_changed {
                        continue;
                    }
                    let next_tooltip = if tooltip_changed {
                        last_tooltip = latest.tooltip.clone();
                        Some(latest.tooltip)
                    } else {
                        None
                    };
                    let next_icon = if icon_changed {
                        last_sig = Some(sig);
                        Some(render_ksni_icon_from_sig(sig))
                    } else {
                        None
                    };
                    let _ = handle.update(move |t| {
                        if let Some(tip) = next_tooltip {
                            t.set_tooltip(&tip);
                        }
                        if let Some(icon) = next_icon {
                            t.icon = icon;
                        }
                    }).await;
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod win32_menu {
    use super::{dispatch_tray_action, TrayAction, TrayCheckState};
    use crate::poller::SharedRepaintHandle;
    use std::sync::{mpsc, Arc};
    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

    pub struct CheckItems {
        show_overlay: CheckMenuItem,
        compact_hud: CheckMenuItem,
        always_on_top: CheckMenuItem,
        click_through: CheckMenuItem,
    }

    impl CheckItems {
        pub fn apply(&self, state: TrayCheckState) {
            self.show_overlay.set_checked(state.visible);
            self.compact_hud.set_checked(state.compact);
            self.always_on_top.set_checked(state.always_on_top);
            self.click_through.set_checked(state.click_through);
        }
    }

    pub struct MenuIds {
        show_overlay: MenuId,
        compact_hud: MenuId,
        always_on_top: MenuId,
        click_through: MenuId,
        copy_summary: MenuId,
        force_refresh: MenuId,
        settings: MenuId,
        quit: MenuId,
    }

    pub fn build_menu(initial: TrayCheckState) -> (Menu, MenuIds, CheckItems) {
        let menu = Menu::new();
        let show_overlay = CheckMenuItem::new("Show Overlay", true, initial.visible, None);
        let compact_hud = CheckMenuItem::new("Compact HUD", true, initial.compact, None);
        let always_on_top = CheckMenuItem::new("Always on Top", true, initial.always_on_top, None);
        let click_through = CheckMenuItem::new("Click-Through", true, initial.click_through, None);
        let copy_summary = MenuItem::new("Copy Usage Summary", true, None);
        let force_refresh = MenuItem::new("Force Refresh Now", true, None);
        let settings = MenuItem::new("Settings & Accounts", true, None);
        let quit = MenuItem::new("Quit AI Usage Monitor", true, None);

        let ids = MenuIds {
            show_overlay: show_overlay.id().clone(),
            compact_hud: compact_hud.id().clone(),
            always_on_top: always_on_top.id().clone(),
            click_through: click_through.id().clone(),
            copy_summary: copy_summary.id().clone(),
            force_refresh: force_refresh.id().clone(),
            settings: settings.id().clone(),
            quit: quit.id().clone(),
        };

        let _ = menu.append(&show_overlay);
        let _ = menu.append(&compact_hud);
        let _ = menu.append(&always_on_top);
        let _ = menu.append(&click_through);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&force_refresh);
        let _ = menu.append(&copy_summary);
        let _ = menu.append(&settings);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&quit);

        let items = CheckItems {
            show_overlay,
            compact_hud,
            always_on_top,
            click_through,
        };

        (menu, ids, items)
    }

    /// Register direct zero-thread event callbacks for tray menu & left-click events.
    pub fn spawn_event_forwarders(
        ids: MenuIds,
        action_tx: mpsc::Sender<TrayAction>,
        repaint: Arc<SharedRepaintHandle>,
    ) {
        let menu_tx = action_tx.clone();
        let menu_repaint = repaint.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let action = if event.id == ids.show_overlay {
                Some(TrayAction::SetVisible(!menu_repaint.is_visible()))
            } else if event.id == ids.compact_hud {
                Some(TrayAction::ToggleCompact)
            } else if event.id == ids.always_on_top {
                Some(TrayAction::ToggleAlwaysOnTop)
            } else if event.id == ids.click_through {
                Some(TrayAction::ToggleClickThrough)
            } else if event.id == ids.copy_summary {
                Some(TrayAction::CopySummary)
            } else if event.id == ids.force_refresh {
                Some(TrayAction::ForceRefresh)
            } else if event.id == ids.settings {
                Some(TrayAction::OpenSettings)
            } else if event.id == ids.quit {
                Some(TrayAction::Quit)
            } else {
                None
            };

            if let Some(act) = action {
                dispatch_tray_action(act, &menu_tx, &menu_repaint);
            }
        }));

        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let want_show = !repaint.is_visible();
                dispatch_tray_action(TrayAction::SetVisible(want_show), &action_tx, &repaint);
            }
        }));
    }
}

#[cfg(target_os = "windows")]
mod win32_tray {
    const WM_HOTKEY: u32 = 0x0312;
    const WM_APP_SYNC: u32 = 0x8001;
    const HOTKEY_ID: i32 = 1;
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_NOREPEAT: u32 = 0x4000;
    const VK_U: u32 = 0x55;

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: isize,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: Point,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn PostThreadMessageW(thread_id: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
        fn RegisterHotKey(hwnd: isize, id: i32, fs_modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: isize, id: i32) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    pub fn current_thread_id() -> u32 {
        unsafe { GetCurrentThreadId() }
    }

    pub fn wake_thread(tid: u32) {
        if tid != 0 {
            unsafe {
                PostThreadMessageW(tid, WM_APP_SYNC, 0, 0);
            }
        }
    }

    pub fn register_toggle_hotkey() -> bool {
        unsafe { RegisterHotKey(0, HOTKEY_ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_U) != 0 }
    }

    pub fn unregister_toggle_hotkey() {
        unsafe {
            UnregisterHotKey(0, HOTKEY_ID);
        }
    }

    pub fn run_message_loop(mut on_hotkey: impl FnMut(), mut on_sync: impl FnMut()) {
        // Drain any updates that arrived before GetMessageW started blocking.
        on_sync();
        let mut msg = Msg {
            hwnd: 0,
            message: 0,
            wparam: 0,
            lparam: 0,
            time: 0,
            pt: Point { x: 0, y: 0 },
        };
        loop {
            let ret = unsafe { GetMessageW(&mut msg, 0, 0, 0) };
            if ret <= 0 {
                break;
            }
            if msg.message == WM_HOTKEY && msg.wparam == HOTKEY_ID as usize {
                on_hotkey();
            } else if msg.message == WM_APP_SYNC {
                on_sync();
            } else {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

const ICON_W: usize = 32;
const ICON_H: usize = 32;
const BAR_START: usize = 6;
const BAR_END: usize = 25; // 20 px wide track
const BAR_WIDTH: f64 = (BAR_END - BAR_START + 1) as f64;
const ROW_RANGES: [(usize, usize); 3] = [(7, 10), (14, 17), (21, 24)];

struct TrayBaseTemplates {
    normal: Vec<u8>,
    alert: Vec<u8>,
}

fn base_templates() -> &'static TrayBaseTemplates {
    static TEMPLATES: OnceLock<TrayBaseTemplates> = OnceLock::new();
    TEMPLATES.get_or_init(|| TrayBaseTemplates {
        normal: rasterize_base_tile((94, 114, 148)),
        alert: rasterize_base_tile((248, 113, 113)),
    })
}

/// Precompute the static rounded tile background + empty bar tracks once at startup.
fn rasterize_base_tile(border_rgb: (u8, u8, u8)) -> Vec<u8> {
    let mut rgba = vec![0u8; ICON_W * ICON_H * 4];
    for y in 0..ICON_H {
        for x in 0..ICON_W {
            let idx = (y * ICON_W + x) * 4;
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;

            let dx = (fx - 16.0).abs() - 10.0;
            let dy = (fy - 16.0).abs() - 10.0;
            let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - 5.0;

            if dist <= 0.0 {
                let is_border = dist > -1.5;
                let (r, g, b) = if is_border {
                    border_rgb
                } else {
                    (15u8, 22u8, 36u8)
                };
                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = 255;
            }
        }
    }

    for &(y0, y1) in &ROW_RANGES {
        for y in y0..=y1 {
            for x in BAR_START..=BAR_END {
                let idx = (y * ICON_W + x) * 4;
                rgba[idx] = 40;
                rgba[idx + 1] = 50;
                rgba[idx + 2] = 72;
                rgba[idx + 3] = 255;
            }
        }
    }
    rgba
}

fn compute_icon_signature(levels: &[Option<f64>; 3], low_alert: bool) -> IconSignature {
    let mut bar_ends = [BAR_START as u8; 3];
    let mut color_tiers = [0u8; 3];

    for i in 0..3 {
        if let Some(pct) = levels[i] {
            let clamped = pct.clamp(0.0, 100.0);
            let filled = ((clamped / 100.0) * BAR_WIDTH).round() as usize;
            bar_ends[i] = (BAR_START + filled).min(BAR_END + 1) as u8;
            color_tiers[i] = if clamped <= 15.0 {
                3
            } else if clamped <= 35.0 {
                2
            } else {
                1
            };
        }
    }

    IconSignature {
        bar_ends,
        color_tiers,
        low_alert,
    }
}

/// Fast-path dynamic tray icon rasterizer: clones the cached 4 KB base tile and only paints
/// the active bar pixels (~10x faster than full SDF rasterization).
fn render_rgba_from_sig(sig: IconSignature) -> Vec<u8> {
    let templates = base_templates();
    let mut rgba = if sig.low_alert {
        templates.alert.clone()
    } else {
        templates.normal.clone()
    };

    const PROVIDER_ACCENTS: [(u8, u8, u8); 3] = [
        (99, 179, 255),  // Antigravity
        (245, 158, 107), // Claude
        (52, 211, 153),  // ChatGPT
    ];

    for i in 0..3 {
        let end_x = sig.bar_ends[i] as usize;
        if end_x <= BAR_START {
            continue;
        }
        let rgb = match sig.color_tiers[i] {
            3 => (248, 113, 113),
            2 => (251, 191, 36),
            1 => PROVIDER_ACCENTS[i],
            _ => (71, 85, 105),
        };
        let (y0, y1) = ROW_RANGES[i];
        for y in y0..=y1 {
            for x in BAR_START..end_x {
                let idx = (y * ICON_W + x) * 4;
                rgba[idx] = rgb.0;
                rgba[idx + 1] = rgb.1;
                rgba[idx + 2] = rgb.2;
            }
        }
    }

    rgba
}

/// Render a crisp 64×64 RGBA application icon for the OS window (`_NET_WM_ICON` on X11,
/// taskbar/Alt-Tab icon on Windows) matching the 3-bar rounded glass tile design.
pub fn default_window_icon() -> eframe::egui::IconData {
    const W: usize = 64;
    const H: usize = 64;
    let mut rgba = vec![0u8; W * H * 4];

    for y in 0..H {
        for x in 0..W {
            let idx = (y * W + x) * 4;
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;

            let dx = (fx - 32.0).abs() - 18.0;
            let dy = (fy - 32.0).abs() - 18.0;
            let dist = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - 10.0;

            if dist <= 0.5 {
                let coverage = (0.5 - dist).clamp(0.0, 1.0);
                let (r, g, b) = if dist > -3.0 {
                    (94u8, 114u8, 148u8)
                } else {
                    (15u8, 22u8, 36u8)
                };
                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = (coverage * 255.0).round() as u8;
            }
        }
    }

    const TRACK_START: usize = 13;
    const TRACK_END: usize = 50;
    const BARS: [(usize, usize, usize, (u8, u8, u8)); 3] = [
        (15, 22, 43, (99, 179, 255)),  // Antigravity
        (28, 35, 36, (245, 158, 107)), // Claude
        (41, 48, 47, (52, 211, 153)),  // ChatGPT
    ];

    for &(y0, y1, fill_end, rgb) in &BARS {
        for y in y0..=y1 {
            for x in TRACK_START..=TRACK_END {
                let idx = (y * W + x) * 4;
                let (r, g, b) = if x <= fill_end { rgb } else { (40, 50, 72) };
                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = 255;
            }
        }
    }

    eframe::egui::IconData {
        rgba,
        width: W as u32,
        height: H as u32,
    }
}

#[cfg(target_os = "windows")]
fn render_tray_icon_from_sig(sig: IconSignature) -> Result<Icon, tray_icon::BadIcon> {
    Icon::from_rgba(render_rgba_from_sig(sig), ICON_W as u32, ICON_H as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_window_icon_has_expected_dimensions_and_opaque_bars() {
        let icon = default_window_icon();
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
        // Corner pixel should be transparent outside rounded tile
        assert_eq!(icon.rgba[3], 0);
        // Center pixel on Claude bar should be opaque Claude accent
        let center_idx = (31 * 64 + 20) * 4;
        assert_eq!(
            &icon.rgba[center_idx..center_idx + 4],
            &[245, 158, 107, 255]
        );
    }

    #[test]
    fn icon_signature_deduplicates_sub_pixel_changes() {
        let s1 = compute_icon_signature(&[Some(80.1), Some(50.0), Some(10.0)], true);
        let s2 = compute_icon_signature(&[Some(80.2), Some(50.0), Some(10.0)], true);
        let s3 = compute_icon_signature(&[Some(60.0), Some(50.0), Some(10.0)], true);
        assert_eq!(s1, s2);
        assert_ne!(s1, s3);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rgba_converts_to_big_endian_argb() {
        let mut px = [10u8, 20, 30, 255, 1, 2, 3, 0];
        linux_tray::rgba_to_argb_network_order(&mut px);
        assert_eq!(px, [255, 10, 20, 30, 0, 1, 2, 3]);
    }
}
