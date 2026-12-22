use crate::config::OverlayTheme;
use crate::models::{read_dashboard_snapshot, ProviderId, ProviderStatus};
use crate::poller::PollerCommand;
use crate::ui::icons;
use crate::ui::{
    provider_accent_color, theme_palette, ActiveView, ScreenCorner, ThemePalette, UsageMonitorApp,
};
use egui::{Color32, CornerRadius, Stroke};

pub fn render(app: &mut UsageMonitorApp, ctx: &egui::Context, ui: &mut egui::Ui) {
    let mut changed = false;
    let mut open_auth: Option<ProviderId> = None;
    let mut snap_target: Option<ScreenCorner> = None;
    let palette = theme_palette(app.config.theme);

    let avail = ui.available_rect_before_wrap();
    let footer_h = 34.0_f32;
    let body_rect = egui::Rect::from_min_max(
        avail.min,
        egui::pos2(avail.max.x, (avail.max.y - footer_h).max(avail.min.y + 60.0)),
    );
    let footer_rect = egui::Rect::from_min_max(
        egui::pos2(avail.min.x, body_rect.max.y + 4.0),
        avail.max,
    );

    ui.scope_builder(egui::UiBuilder::new().max_rect(body_rect), |ui| {
        ui.set_clip_rect(body_rect);
        egui::ScrollArea::vertical()
            .id_salt("settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width((body_rect.width() - 10.0).max(180.0));
                section_card(ui, palette, "Polling & Refresh", |ui| {
                ui.horizontal(|ui| {
                    ui.label("Interval (sec):");
                    if ui
                        .add(
                            egui::Slider::new(&mut app.config.refresh_interval_secs, 15..=3600)
                                .logarithmic(true),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                });

                ui.horizontal(|ui| {
                    for &(label, secs) in &[
                        ("30s", 30u64),
                        ("1m", 60),
                        ("2m", 120),
                        ("5m", 300),
                    ] {
                        let selected = app.config.refresh_interval_secs == secs;
                        if ui.selectable_label(selected, label).clicked() {
                            app.config.refresh_interval_secs = secs;
                            changed = true;
                        }
                    }
                });
            });

            ui.add_space(7.0);
            section_card(ui, palette, "Overlay Appearance & Position", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Theme:");
                    for theme in OverlayTheme::ALL {
                        let selected = app.config.theme == theme;
                        if ui.selectable_label(selected, theme.display_name()).clicked() {
                            app.config.theme = theme;
                            changed = true;
                        }
                    }
                });

                ui.horizontal(|ui| {
                    ui.label("Opacity:");
                    if ui
                        .add(
                            egui::Slider::new(&mut app.config.overlay_opacity, 0.25..=0.98)
                                .fixed_decimals(2),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                });

                ui.horizontal_wrapped(|ui| {
                    ui.label("Snap to corner:");
                    if ui.small_button("↖ TL").clicked() {
                        snap_target = Some(ScreenCorner::TopLeft);
                    }
                    if ui.small_button("↗ TR").clicked() {
                        snap_target = Some(ScreenCorner::TopRight);
                    }
                    if ui.small_button("↙ BL").clicked() {
                        snap_target = Some(ScreenCorner::BottomLeft);
                    }
                    if ui.small_button("↘ BR").clicked() {
                        snap_target = Some(ScreenCorner::BottomRight);
                    }
                });

                ui.add_space(3.0);
                if ui
                    .checkbox(&mut app.config.always_on_top, "Always on top of other windows")
                    .changed()
                {
                    changed = true;
                }

                if ui
                    .checkbox(
                        &mut app.config.compact_auto_fit,
                        "Auto-fit Compact HUD height to show all providers",
                    )
                    .changed()
                {
                    changed = true;
                }

                if ui
                    .checkbox(
                        &mut app.config.show_sparklines,
                        "Show usage sparklines & burn-rate ETA",
                    )
                    .changed()
                {
                    changed = true;
                }

                if ui
                    .checkbox(
                        &mut app.config.show_best_headroom,
                        "Show best-headroom recommendation",
                    )
                    .changed()
                {
                    changed = true;
                }

                if ui
                    .checkbox(
                        &mut app.config.click_through,
                        "Click-through overlay (disable via system tray)",
                    )
                    .changed()
                {
                    changed = true;
                }
            });

            ui.add_space(7.0);
            section_card(ui, palette, "Alerts & System", |ui| {
                ui.horizontal(|ui| {
                    ui.label("Low quota threshold (%):");
                    if ui
                        .add(egui::Slider::new(
                            &mut app.config.low_quota_threshold_percent,
                            5..=50,
                        ))
                        .changed()
                    {
                        changed = true;
                    }
                });

                if ui
                    .checkbox(
                        &mut app.config.notify_on_low_quota,
                        "Desktop alert when a quota drops below threshold",
                    )
                    .changed()
                {
                    changed = true;
                }

                if ui
                    .checkbox(
                        &mut app.config.notify_on_reset,
                        "Desktop alert when a low/exhausted quota resets",
                    )
                    .changed()
                {
                    changed = true;
                }

                let mut startup_enabled = app.config.start_on_login;
                if ui
                    .checkbox(&mut startup_enabled, "Launch automatically on system startup")
                    .changed()
                {
                    match crate::autostart::set_start_on_login(startup_enabled) {
                        Ok(()) => {
                            app.config.start_on_login = startup_enabled;
                            changed = true;
                            app.push_toast(
                                false,
                                if startup_enabled {
                                    "Enabled launch on startup".to_string()
                                } else {
                                    "Disabled launch on startup".to_string()
                                },
                            );
                        }
                        Err(err) => {
                            app.push_toast(true, format!("Startup setting failed: {err}"));
                        }
                    }
                }

                if ui
                    .checkbox(
                        &mut app.config.demo_mode,
                        "Show demo preview data for unauthenticated providers",
                    )
                    .changed()
                {
                    changed = true;
                }
            });

            ui.add_space(7.0);
            section_heading(ui, "Subscriptions & Authentication", palette);

            let snapshot = read_dashboard_snapshot(&app.state);

            for provider in ProviderId::ALL {
                let enabled = match provider {
                    ProviderId::Antigravity => &mut app.config.providers.antigravity_enabled,
                    ProviderId::Claude => &mut app.config.providers.claude_enabled,
                    ProviderId::ChatGpt => &mut app.config.providers.chatgpt_enabled,
                };

                let accent = provider_accent_color(provider);
                let snap = snapshot.get(provider);
                let status_label = match &snap.status {
                    ProviderStatus::Connected => {
                        let badge = snap
                            .auth_source
                            .as_ref()
                            .map(|a| a.short_badge())
                            .unwrap_or("OK");
                        (format!("Connected ({badge})"), Color32::from_rgb(52, 211, 153))
                    }
                    ProviderStatus::AuthRequired(_) => {
                        ("Not signed in".to_string(), Color32::from_rgb(251, 191, 36))
                    }
                    ProviderStatus::Error(_) => {
                        ("Error".to_string(), Color32::from_rgb(248, 113, 113))
                    }
                    ProviderStatus::Disabled => {
                        ("Disabled".to_string(), Color32::from_rgb(100, 116, 139))
                    }
                    _ => ("Checking…".to_string(), palette.text_muted),
                };

                egui::Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(
                        palette.card_rgb.0,
                        palette.card_rgb.1,
                        palette.card_rgb.2,
                        140,
                    ))
                    .corner_radius(CornerRadius::same(9))
                    .stroke(Stroke::new(
                        0.9_f32,
                        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 60),
                    ))
                    .inner_margin(egui::Margin::symmetric(9, 7))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            icons::paint_provider_emblem(ui, provider, 16.0, accent);
                            if ui.checkbox(enabled, provider.display_name()).changed() {
                                changed = true;
                            }

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Sign in / Auth").clicked() {
                                    open_auth = Some(provider);
                                }
                                ui.label(
                                    egui::RichText::new(status_label.0)
                                        .size(10.0)
                                        .color(status_label.1),
                                );
                            });
                        });

                        if provider == ProviderId::Antigravity {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("agy path (optional):")
                                        .size(10.0)
                                        .color(palette.text_muted),
                                );
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut app.agy_path_draft)
                                        .hint_text("auto-detect from PATH")
                                        .desired_width(140.0),
                                );
                                if resp.lost_focus() {
                                    let trimmed = app.agy_path_draft.trim().to_string();
                                    let next = if trimmed.is_empty() {
                                        None
                                    } else {
                                        Some(trimmed)
                                    };
                                    if app.config.providers.agy_binary_path != next {
                                        app.config.providers.agy_binary_path = next;
                                        changed = true;
                                    }
                                }
                            });
                        }
                    });
                ui.add_space(5.0);
            }

            ui.add_space(6.0);
            let cfg_dir = crate::config::app_config_dir();
            ui.horizontal(|ui| {
                if ui.small_button("Open Config Folder").clicked() {
                    let _ = std::fs::create_dir_all(&cfg_dir);
                    let _ = open::that(&cfg_dir);
                }
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!("{}", cfg_dir.display()))
                            .size(9.5)
                            .color(Color32::from_rgb(100, 116, 139)),
                    )
                    .truncate(),
                );
            });
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(
                        "Tips: Right-click header for quick menu · Double-click header for Compact HUD · Scroll header for opacity.",
                    )
                    .size(9.5)
                    .color(Color32::from_rgb(100, 116, 139)),
                )
                .wrap(),
            );
            ui.add_space(4.0);
            });
    });

    if let Some(corner) = snap_target {
        app.snap_to_corner(ctx, corner);
    }

    if changed {
        app.save_and_broadcast_config(ctx);
    }

    if let Some(p) = open_auth {
        app.open_auth_for(p);
    }

    // Hairline divider & pinned bottom navigation bar (always visible inside window bounds)
    ui.painter().line_segment(
        [
            egui::pos2(footer_rect.left(), footer_rect.top()),
            egui::pos2(footer_rect.right(), footer_rect.top()),
        ],
        Stroke::new(
            0.75_f32,
            Color32::from_rgba_unmultiplied(
                palette.border_rgb.0,
                palette.border_rgb.1,
                palette.border_rgb.2,
                38,
            ),
        ),
    );

    let inner_footer = egui::Rect::from_min_max(
        egui::pos2(footer_rect.left(), footer_rect.top() + 5.0),
        footer_rect.max,
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(inner_footer), |ui| {
        ui.horizontal_centered(|ui| {
            if ui.button("← Back").clicked() {
                app.active_view = ActiveView::Overlay;
                app.apply_window_size_for_mode(ctx);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let quit_btn = egui::Button::new(
                    egui::RichText::new("Quit App")
                        .size(11.0)
                        .strong()
                        .color(Color32::from_rgb(254, 202, 202)),
                )
                .fill(Color32::from_rgba_unmultiplied(153, 27, 27, 195))
                .stroke(Stroke::new(
                    0.8_f32,
                    Color32::from_rgba_unmultiplied(248, 113, 113, 120),
                ))
                .corner_radius(CornerRadius::same(6));

                if ui.add(quit_btn).clicked() {
                    let _ = crate::config::save_config(&app.config);
                    app.allow_exit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }

                if ui.button("Refresh").clicked() {
                    let _ = app.poller_tx.send(PollerCommand::ForceRefresh);
                }
            });
        });
    });
}

fn section_card(
    ui: &mut egui::Ui,
    palette: ThemePalette,
    title: &str,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let resp = egui::Frame::NONE
        .fill(Color32::from_rgba_unmultiplied(
            palette.card_rgb.0,
            palette.card_rgb.1,
            palette.card_rgb.2,
            135,
        ))
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(
            0.85_f32,
            Color32::from_rgba_unmultiplied(
                palette.border_rgb.0,
                palette.border_rgb.1,
                palette.border_rgb.2,
                50,
            ),
        ))
        .inner_margin(egui::Margin::same(9))
        .show(ui, |ui| {
            section_heading(ui, title, palette);
            add_contents(ui);
        });
    icons::paint_top_specular_sheen(ui.painter(), resp.response.rect, 10.0, 22);
}

fn section_heading(ui: &mut egui::Ui, text: &str, palette: ThemePalette) {
    ui.label(
        egui::RichText::new(text)
            .size(11.0)
            .strong()
            .color(palette.text_muted),
    );
    ui.add_space(4.0);
}
