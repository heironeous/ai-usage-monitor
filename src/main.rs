#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod auth;
mod autostart;
mod config;
mod history;
mod instance;
mod models;
mod notify;
mod poller;
mod providers;
mod status;
mod telemetry;
mod tray;
mod ui;

use crate::instance::{InstanceLock, IpcCommand};
use crate::models::{mutate_dashboard_state, new_shared_dashboard_state, ProviderId};
use crate::poller::SharedRepaintHandle;
use crate::tray::TrayCheckState;
use crate::ui::UsageMonitorApp;
use chrono::{Duration as ChronoDuration, Utc};
use egui::{ViewportBuilder, WindowLevel};
use std::path::PathBuf;
use std::sync::{mpsc, Arc};

struct CliArgs {
    demo: bool,
    compact: bool,
    toggle: bool,
    refresh: bool,
    screenshot: Option<PathBuf>,
}

fn parse_cli_args() -> CliArgs {
    let mut args = std::env::args().skip(1);
    let mut out = CliArgs {
        demo: false,
        compact: false,
        toggle: false,
        refresh: false,
        screenshot: None,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--demo" => out.demo = true,
            "--compact" => out.compact = true,
            "--toggle" => out.toggle = true,
            "--refresh" => out.refresh = true,
            "--screenshot" => {
                if let Some(p) = args.next() {
                    out.screenshot = Some(PathBuf::from(p));
                }
            }
            _ => {}
        }
    }
    out
}

fn main() -> eframe::Result<()> {
    let max_level = std::env::var("RUST_LOG")
        .ok()
        .and_then(|v| v.trim().parse::<tracing::metadata::LevelFilter>().ok())
        .unwrap_or(tracing::metadata::LevelFilter::INFO);
    tracing_subscriber::fmt().with_max_level(max_level).init();

    let cli = parse_cli_args();
    let is_preview = cli.demo || cli.screenshot.is_some();

    // Prevent duplicate tray agents in normal mode; preview/screenshot runs stay isolated.
    let ipc_cmd = if cli.toggle {
        IpcCommand::Toggle
    } else if cli.refresh {
        IpcCommand::Refresh
    } else {
        IpcCommand::Show
    };

    let instance_listener = if is_preview {
        None
    } else {
        match instance::acquire_or_notify(ipc_cmd) {
            InstanceLock::Primary(listener) => Some(listener),
            InstanceLock::Unavailable => None,
            InstanceLock::SecondaryNotified => {
                tracing::info!("Forwarded {ipc_cmd:?} to running AI Usage Monitor instance");
                return Ok(());
            }
        }
    };

    let mut cfg = if is_preview {
        config::AppConfig {
            demo_mode: true,
            overlay_opacity: 0.92,
            window_size: [396.0, 945.0],
            compact_size: [316.0, 330.0],
            ..Default::default()
        }
    } else {
        config::load_config()
    };

    if cli.compact {
        cfg.compact_mode = true;
    }

    let shared_state = new_shared_dashboard_state();
    let repaint_handle = Arc::new(SharedRepaintHandle::new());

    // Build cross-platform system tray on its own message thread so icon, tooltip, checkmarks,
    // and global hotkey stay live even while the overlay window is hidden.
    let initial_checks = TrayCheckState {
        visible: true,
        compact: cfg.compact_mode,
        always_on_top: cfg.always_on_top,
        click_through: cfg.click_through,
        global_hotkey_enabled: cfg.global_hotkey_enabled,
    };
    let tray_controller = tray::init_tray(repaint_handle.clone(), initial_checks);

    let (poller_tx, feedback_rx) = if is_preview {
        // Hydrate purely in-memory realistic demo data without touching disk or real accounts.
        let now = Utc::now();
        mutate_dashboard_state(&shared_state, |guard| {
            for pid in ProviderId::ALL {
                *guard.get_mut(pid) = providers::demo_snapshot(pid);
            }
            guard.history = providers::demo_history();
            guard.health = status::demo_health(now);
            guard.telemetry = telemetry::demo_telemetry();
            guard.is_refreshing = false;
            guard.last_refresh = Some(now - ChronoDuration::seconds(14));
            guard.next_refresh_at = Some(now + ChronoDuration::seconds(46));
        });
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (_fb_tx, fb_rx) = mpsc::channel();
        (tx, fb_rx)
    } else {
        let (tx, fb_rx) = poller::spawn_background_runtime(
            cfg.clone(),
            shared_state.clone(),
            repaint_handle.clone(),
            tray_controller.update_sender.clone(),
            instance_listener,
            tray_controller.action_tx.clone(),
        );
        tray::attach_poller_sender(tx.clone());
        (tx, fb_rx)
    };

    let initial_size = if cfg.compact_mode {
        [
            cfg.compact_size[0].clamp(250.0, 560.0),
            cfg.compact_size[1].clamp(180.0, 720.0),
        ]
    } else {
        [
            cfg.window_size[0].clamp(300.0, 720.0),
            cfg.window_size[1].clamp(300.0, 960.0),
        ]
    };

    let mut viewport = ViewportBuilder::default()
        .with_app_id("ai-usage-monitor")
        .with_title("AI Usage Monitor")
        .with_icon(Arc::new(tray::default_window_icon()))
        .with_inner_size(initial_size)
        .with_min_inner_size([250.0, 140.0])
        .with_resizable(true)
        .with_transparent(true)
        .with_decorations(false)
        .with_taskbar(false)
        .with_window_level(if cfg.always_on_top {
            WindowLevel::AlwaysOnTop
        } else {
            WindowLevel::Normal
        });

    if !is_preview
        && let Some([x, y]) = cfg.window_pos {
            viewport = viewport.with_position([x, y]);
        }

    let screenshot_path = cli.screenshot;

    #[cfg(target_os = "linux")]
    {
        use std::cell::RefCell;
        use std::rc::Rc;

        let init_state = Rc::new(RefCell::new(Some((
            cfg,
            shared_state,
            poller_tx,
            feedback_rx,
            tray_controller,
            repaint_handle,
            screenshot_path,
            is_preview,
        ))));

        let run_with_options = |native_options: eframe::NativeOptions| -> eframe::Result<()> {
            let init_slot = Rc::clone(&init_state);
            eframe::run_native(
                "AI Usage Monitor",
                native_options,
                Box::new(move |cc| {
                    let (
                        cfg,
                        shared_state,
                        poller_tx,
                        feedback_rx,
                        tray_controller,
                        repaint_handle,
                        screenshot_path,
                        is_preview,
                    ) = init_slot
                        .borrow_mut()
                        .take()
                        .expect("app creator invoked once");
                    Ok(Box::new(UsageMonitorApp::new(
                        cc,
                        cfg,
                        shared_state,
                        poller_tx,
                        feedback_rx,
                        tray_controller,
                        repaint_handle,
                        screenshot_path,
                        is_preview,
                    )))
                }),
            )
        };

        let forced_backend = std::env::var("WINIT_UNIX_BACKEND")
            .ok()
            .map(|v| v.trim().to_ascii_lowercase());
        let has_display = std::env::var("DISPLAY")
            .ok()
            .is_some_and(|v| !v.is_empty());
        let has_wayland = std::env::var("WAYLAND_DISPLAY")
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var("WAYLAND_SOCKET").ok())
            .is_some_and(|v| !v.is_empty());

        // On Wayland desktops (such as Fedora Workstation / GNOME), Wayland's xdg-shell does not
        // support Always-on-Top, programmatic positioning, or hiding to tray. Prefer X11/XWayland
        // whenever DISPLAY is available (unless WINIT_UNIX_BACKEND=wayland) and fall back cleanly
        // to Wayland if X11 cannot connect.
        let prefer_x11 = match forced_backend.as_deref() {
            Some("wayland") => false,
            Some("x11") => true,
            _ => has_display,
        };

        if prefer_x11 {
            // Work around an egui-winit 0.31 bug: ViewportBuilder::with_app_id calls
            // WindowAttributesExtWayland::with_name(app_id, ""), which shares winit's
            // platform_specific.name with X11 and sets WM_CLASS to ("", "ai-usage-monitor").
            // GNOME Shell then matches the empty instance name "" against any .desktop file
            // with an empty `StartupWMClass=` (such as org.remmina.Remmina.desktop).
            // Leaving app_id unset on X11 lets winit set WM_CLASS from argv[0] to
            // ("ai-usage-monitor", "ai-usage-monitor") before mapping the window.
            let mut x11_viewport = viewport.clone();
            x11_viewport.app_id = None;
            let x11_options = eframe::NativeOptions {
                viewport: x11_viewport,
                event_loop_builder: Some(Box::new(|builder| {
                    use winit::platform::x11::EventLoopBuilderExtX11;
                    builder.with_x11();
                })),
                ..Default::default()
            };
            match run_with_options(x11_options) {
                Ok(()) => return Ok(()),
                Err(err)
                    if init_state.borrow().is_some()
                        && has_wayland
                        && forced_backend.as_deref() != Some("x11") =>
                {
                    tracing::warn!(
                        "X11/XWayland backend unavailable ({err}); falling back to Wayland"
                    );
                }
                Err(err) => return Err(err),
            }
        }

        let native_options = eframe::NativeOptions {
            viewport,
            ..Default::default()
        };
        run_with_options(native_options)
    }

    #[cfg(not(target_os = "linux"))]
    {
        let native_options = eframe::NativeOptions {
            viewport,
            ..Default::default()
        };

        eframe::run_native(
            "AI Usage Monitor",
            native_options,
            Box::new(move |cc| {
                Ok(Box::new(UsageMonitorApp::new(
                    cc,
                    cfg,
                    shared_state,
                    poller_tx,
                    feedback_rx,
                    tray_controller,
                    repaint_handle,
                    screenshot_path,
                    is_preview,
                )))
            }),
        )
    }
}
