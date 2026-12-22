use crate::poller::SharedRepaintHandle;
use std::sync::{mpsc, Arc, OnceLock};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// Actions emitted by the system tray icon, menu, or single-instance wakeup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowOverlay,
    ToggleOverlay,
    ToggleCompact,
    ToggleClickThrough,
    ForceRefresh,
    OpenSettings,
    Quit,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IconSignature {
    bar_ends: [u8; 3],
    color_tiers: [u8; 3],
    low_alert: bool,
}

/// Platform handle keeping the tray icon alive for the lifetime of the app.
pub struct TrayController {
    #[cfg(not(target_os = "linux"))]
    tray_icon: Option<TrayIcon>,
    pub action_rx: mpsc::Receiver<TrayAction>,
    pub action_tx: mpsc::Sender<TrayAction>,
    #[cfg(not(target_os = "linux"))]
    update_rx: mpsc::Receiver<TrayUpdate>,
    #[cfg(not(target_os = "linux"))]
    last_tooltip: String,
    #[cfg(not(target_os = "linux"))]
    last_icon_sig: Option<IconSignature>,
}

impl TrayController {
    /// Apply any pending tray tooltip and dynamic icon updates, skipping redundant OS calls
    /// when the rendered bar pixels or tooltip text have not changed.
    pub fn drain_updates(&mut self) {
        #[cfg(not(target_os = "linux"))]
        {
            let mut latest: Option<TrayUpdate> = None;
            while let Ok(upd) = self.update_rx.try_recv() {
                latest = Some(upd);
            }
            if let (Some(upd), Some(icon)) = (latest, self.tray_icon.as_ref()) {
                if upd.tooltip != self.last_tooltip {
                    let _ = icon.set_tooltip(Some(&upd.tooltip));
                    self.last_tooltip = upd.tooltip;
                }
                let sig = compute_icon_signature(&upd.levels, upd.low_alert);
                if self.last_icon_sig != Some(sig) {
                    if let Ok(bitmap) = render_tray_icon_from_sig(sig) {
                        let _ = icon.set_icon(Some(bitmap));
                        self.last_icon_sig = Some(sig);
                    }
                }
            }
        }
    }
}

struct MenuIds {
    toggle_overlay: MenuId,
    toggle_compact: MenuId,
    toggle_click_through: MenuId,
    force_refresh: MenuId,
    settings: MenuId,
    quit: MenuId,
}

fn build_menu() -> (Menu, MenuIds) {
    let menu = Menu::new();
    let toggle_overlay = MenuItem::new("Show / Hide Overlay", true, None);
    let toggle_compact = MenuItem::new("Toggle Compact HUD", true, None);
    let toggle_click_through = MenuItem::new("Toggle Click-Through", true, None);
    let force_refresh = MenuItem::new("Force Refresh Now", true, None);
    let settings = MenuItem::new("Settings & Accounts", true, None);
    let quit = MenuItem::new("Quit AI Usage Monitor", true, None);

    let ids = MenuIds {
        toggle_overlay: toggle_overlay.id().clone(),
        toggle_compact: toggle_compact.id().clone(),
        toggle_click_through: toggle_click_through.id().clone(),
        force_refresh: force_refresh.id().clone(),
        settings: settings.id().clone(),
        quit: quit.id().clone(),
    };

    let _ = menu.append(&toggle_overlay);
    let _ = menu.append(&toggle_compact);
    let _ = menu.append(&toggle_click_through);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&force_refresh);
    let _ = menu.append(&settings);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&quit);

    (menu, ids)
}

/// Initialize the cross-platform system tray.
/// - On Windows: builds `TrayIcon` on the main thread so winit's Win32 message loop dispatches tray messages.
/// - On Linux: spawns a dedicated GTK thread for AppIndicator / StatusNotifierItem.
pub fn init_tray(
    repaint: Arc<SharedRepaintHandle>,
    update_rx: mpsc::Receiver<TrayUpdate>,
) -> TrayController {
    let (action_tx, action_rx) = mpsc::channel::<TrayAction>();

    #[cfg(not(target_os = "linux"))]
    {
        let (menu, ids) = build_menu();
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

        spawn_event_forwarders(ids, action_tx.clone(), repaint);

        TrayController {
            tray_icon,
            action_rx,
            action_tx,
            update_rx,
            last_tooltip: String::new(),
            last_icon_sig: Some(initial_sig),
        }
    }

    #[cfg(target_os = "linux")]
    {
        let action_tx_clone = action_tx.clone();
        let repaint_clone = repaint.clone();
        std::thread::spawn(move || {
            if gtk::init().is_err() {
                tracing::warn!("Failed to initialize GTK for Linux system tray");
                return;
            }
            let (menu, ids) = build_menu();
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

            // Periodically drain tooltip & dynamic icon updates on the GTK main loop.
            gtk::glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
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
            action_rx,
            action_tx,
        }
    }
}

/// Register direct zero-thread event callbacks for tray menu & left-click events
/// (eliminates 2 idle background OS threads and their stack allocations).
fn spawn_event_forwarders(
    ids: MenuIds,
    action_tx: mpsc::Sender<TrayAction>,
    repaint: Arc<SharedRepaintHandle>,
) {
    let menu_tx = action_tx.clone();
    let menu_repaint = repaint.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let action = if event.id == ids.toggle_overlay {
            Some(TrayAction::ToggleOverlay)
        } else if event.id == ids.toggle_compact {
            Some(TrayAction::ToggleCompact)
        } else if event.id == ids.toggle_click_through {
            Some(TrayAction::ToggleClickThrough)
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
            let _ = menu_tx.send(act);
            menu_repaint.request_repaint();
        }
    }));

    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            let _ = action_tx.send(TrayAction::ToggleOverlay);
            repaint.request_repaint();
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

    // Pre-paint empty track background for all 3 rows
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
                3 // critical red
            } else if clamped <= 35.0 {
                2 // warning amber
            } else {
                1 // provider accent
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
