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
mod tray;
mod ui;

use crate::instance::InstanceLock;
use crate::models::new_shared_dashboard_state;
use crate::poller::SharedRepaintHandle;
use crate::tray::TrayUpdate;
use crate::ui::UsageMonitorApp;
use egui::{ViewportBuilder, WindowLevel};
use std::sync::{mpsc, Arc};

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // Prevent duplicate tray agents; if already running, wake & focus the existing overlay.
    let instance_listener = match instance::acquire_single_instance() {
        InstanceLock::Primary(listener) => listener,
        InstanceLock::SecondaryNotified => {
            tracing::info!("AI Usage Monitor is already running — focused existing instance");
            return Ok(());
        }
    };

    let cfg = config::load_config();
    let shared_state = new_shared_dashboard_state();
    let repaint_handle = Arc::new(SharedRepaintHandle::new());

    // Channel from background poller -> dynamic system tray icon & tooltip updates
    let (tray_update_tx, tray_update_rx) = mpsc::channel::<TrayUpdate>();

    // Build cross-platform system tray before starting the GUI event loop
    let tray_controller = tray::init_tray(repaint_handle.clone(), tray_update_rx);

    // Run a single lightweight current-thread Tokio runtime (512 KB stack) driving both
    // the background poller and the single-instance wakeup listener concurrently.
    let (poller_tx, feedback_rx) = poller::spawn_background_runtime(
        cfg.clone(),
        shared_state.clone(),
        repaint_handle.clone(),
        tray_update_tx,
        instance_listener,
        tray_controller.action_tx.clone(),
    );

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
        .with_title("AI Usage Monitor")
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

    if let Some([x, y]) = cfg.window_pos {
        viewport = viewport.with_position([x, y]);
    }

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
            )))
        }),
    )
}
