use crate::poller::{PollerCommand, SharedRepaintHandle};
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use tokio::sync::mpsc::UnboundedSender;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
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

struct CheckItems {
    show_overlay: CheckMenuItem,
    compact_hud: CheckMenuItem,
    always_on_top: CheckMenuItem,
    click_through: CheckMenuItem,
}

impl CheckItems {
    fn apply(&self, state: TrayCheckState) {
        self.show_overlay.set_checked(state.visible);
        self.compact_hud.set_checked(state.compact);
        self.always_on_top.set_checked(state.always_on_top);
        self.click_through.set_checked(state.click_through);
    }
}

/// Platform handle for syncing checkmarks and receiving tray/hotkey actions.
pub struct TrayController {
    check_tx: mpsc::Sender<TrayCheckState>,
    #[cfg(target_os = "windows")]
    thread_id: Arc<AtomicU32>,
    last_check_state: TrayCheckState,
    pub action_rx: mpsc::Receiver<TrayAction>,
    pub action_tx: mpsc::Sender<TrayAction>,
    pub update_sender: TrayUpdateSender,
}

impl TrayController {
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

struct MenuIds {
    show_overlay: MenuId,
    compact_hud: MenuId,
    always_on_top: MenuId,
    click_through: MenuId,
    copy_summary: MenuId,
    force_refresh: MenuId,
    settings: MenuId,
    quit: MenuId,
}

fn build_menu(initial: TrayCheckState) -> (Menu, MenuIds, CheckItems) {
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
    if let Some(slot) = TRAY_POLLER_TX.get() {
        if let Ok(guard) = slot.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(PollerCommand::ForceRefresh);
            }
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
    let (check_tx, check_rx) = mpsc::channel::<TrayCheckState>();
    let (update_tx, update_rx) = mpsc::channel::<TrayUpdate>();

    #[cfg(target_os = "windows")]
    {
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

                let (menu, ids, check_items) = build_menu(initial_checks);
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

                spawn_event_forwarders(ids, action_tx_clone.clone(), repaint_clone.clone());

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
                        let _ = action_tx_clone.send(TrayAction::SetVisible(want_show));
                        if want_show {
                            repaint_clone.wake_and_show_window();
                        } else {
                            repaint_clone.request_repaint();
                        }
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
                            if last_sig != Some(sig) {
                                if let Ok(bitmap) = render_tray_icon_from_sig(sig) {
                                    let _ = icon.set_icon(Some(bitmap));
                                    last_sig = Some(sig);
                                }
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
            last_check_state: initial_checks,
            action_rx,
            action_tx,
            update_sender,
        }
    }

    #[cfg(target_os = "linux")]
    {
        let action_tx_clone = action_tx.clone();
        let repaint_clone = repaint.clone();
        let _ = std::thread::Builder::new()
            .name("gtk-tray".to_string())
            .spawn(move || {
                if gtk::init().is_err() {
                    tracing::warn!("Failed to initialize GTK for Linux system tray");
                    return;
                }
                let (menu, ids, check_items) = build_menu(initial_checks);
                let initial_sig = compute_icon_signature(&[None, None, None], false);
                let icon = match render_tray_icon_from_sig(initial_sig) {
                    Ok(i) => i,
                    Err(_) => return,
                };
                let tray_icon = match TrayIconBuilder::new()
                    .with_menu(Box::new(menu))
                    .with_tooltip("AI Usage Monitor — Starting…")
                    .with_icon(icon)
                    .build()
                {
                    Ok(t) => t,
                    Err(err) => {
                        tracing::warn!("Failed to build Linux tray icon: {err}");
                        return;
                    }
                };

                spawn_event_forwarders(ids, action_tx_clone, repaint_clone);

                let mut last_tooltip = String::new();
                let mut last_sig = Some(initial_sig);

                gtk::glib::timeout_add_local(std::time::Duration::from_millis(250), move || {
                    let mut latest_check: Option<TrayCheckState> = None;
                    while let Ok(st) = check_rx.try_recv() {
                        latest_check = Some(st);
                    }
                    if let Some(st) = latest_check {
                        check_items.apply(st);
                    }

                    let mut latest: Option<TrayUpdate> = None;
                    while let Ok(upd) = update_rx.try_recv() {
                        latest = Some(upd);
                    }
                    if let Some(upd) = latest {
                        if upd.tooltip != last_tooltip {
                            let _ = tray_icon.set_tooltip(Some(&upd.tooltip));
                            last_tooltip = upd.tooltip;
                        }
                        let sig = compute_icon_signature(&upd.levels, upd.low_alert);
                        if last_sig != Some(sig) {
                            if let Ok(bitmap) = render_tray_icon_from_sig(sig) {
                                let _ = tray_icon.set_icon(Some(bitmap));
                                last_sig = Some(sig);
                            }
                        }
                    }
                    gtk::glib::ControlFlow::Continue
                });

                gtk::main();
            });

        TrayController {
            check_tx,
            last_check_state: initial_checks,
            action_rx,
            action_tx,
            update_sender: TrayUpdateSender { tx: update_tx },
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = (repaint, check_rx, update_rx);
        TrayController {
            check_tx,
            last_check_state: initial_checks,
            action_rx,
            action_tx,
            update_sender: TrayUpdateSender { tx: update_tx },
        }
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

/// Register direct zero-thread event callbacks for tray menu & left-click events.
fn spawn_event_forwarders(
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
            if act == TrayAction::ForceRefresh {
                trigger_poller_refresh();
            }

            let _ = menu_tx.send(act);

            match act {
                TrayAction::SetVisible(true) | TrayAction::OpenSettings => {
                    menu_repaint.wake_and_show_window();
                }
                TrayAction::Quit => {
                    menu_repaint.wake_for_shutdown();
                    std::thread::spawn(|| {
                        std::thread::sleep(std::time::Duration::from_millis(450));
                        std::process::exit(0);
                    });
                }
                _ => {
                    menu_repaint.request_repaint();
                }
            }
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
            let _ = action_tx.send(TrayAction::SetVisible(want_show));
            if want_show {
                repaint.wake_and_show_window();
            } else {
                repaint.request_repaint();
            }
        }
    }));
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

/// Fast-path dynamic tray icon builder: clones the cached 4 KB base tile and only paints
/// the active bar pixels (~10x faster than full SDF rasterization).
fn render_tray_icon_from_sig(sig: IconSignature) -> Result<Icon, tray_icon::BadIcon> {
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

    Icon::from_rgba(rgba, ICON_W as u32, ICON_H as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_signature_deduplicates_sub_pixel_changes() {
        let s1 = compute_icon_signature(&[Some(80.1), Some(50.0), Some(10.0)], true);
        let s2 = compute_icon_signature(&[Some(80.2), Some(50.0), Some(10.0)], true);
        let s3 = compute_icon_signature(&[Some(60.0), Some(50.0), Some(10.0)], true);
        assert_eq!(s1, s2);
        assert_ne!(s1, s3);
    }
}
