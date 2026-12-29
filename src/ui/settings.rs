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
                    ui.spacing_mut().item_spacing = egui::vec2(5.0, 5.0);
                    ui.label("Theme:");
                    for theme in OverlayTheme::ALL {
                        let selected = app.config.theme == theme;
                        if theme_swatch_chip(ui, theme, selected).clicked() {
                            app.config.theme = theme;
                            changed = true;
                        }
                    }
                });

                ui.add_space(4.0);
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

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label("Snap to corner:");
                        ui.label(
                            egui::RichText::new("Click any screen quadrant")
                                .size(9.5)
                                .color(palette.text_muted),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(corner) = corner_picker_widget(ui, palette) {
                            snap_target = Some(corner);
                        }
                    });
                });

                ui.add_space(3.0);
                if ui
                    .checkbox(&mut app.config.always_on_top, "Always on top of other windows")
                    .changed()
                {
                    changed = true;
                }
                if app.is_wayland {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(
                                "Running on pure Wayland without XWayland — use your window menu (Alt+Space → Always on Top).",
                            )
                            .size(9.5)
                            .color(palette.text_muted),
                        )
                        .wrap(),
                    );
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
                        &mut app.config.show_provider_status,
                        "Show live provider incident / status indicator",
                    )
                    .changed()
                {
                    changed = true;
                }

                if ui
                    .checkbox(
                        &mut app.config.show_local_telemetry,
                        "Show local CLI telemetry (tokens, cache %, context, active agents)",
                    )
                    .changed()
                {
                    changed = true;
                }

                if ui
                    .checkbox(
                        &mut app.config.hover_brighten,
                        "Auto-brighten overlay when hovered",
                    )
                    .changed()
                {
                    changed = true;
                }

                let tray_ok = app.tray_available();
                if ui
                    .add_enabled(
                        tray_ok,
                        egui::Checkbox::new(
                            &mut app.config.click_through,
                            if tray_ok {
                                "Click-through overlay (disable via system tray)"
                            } else {
                                "Click-through overlay (requires an active system tray)"
                            },
                        ),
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

                #[cfg(target_os = "windows")]
                if ui
                    .checkbox(
                        &mut app.config.global_hotkey_enabled,
                        "Global shortcut (Ctrl+Alt+U) to show/hide overlay",
                    )
                    .changed()
                {
                    changed = true;
                }

                #[cfg(target_os = "linux")]
                {
                    ui.add_space(2.0);
                    let (tray_status, tray_color) = if app.tray_available() {
                        (
                            "System tray agent: Active (StatusNotifierItem)",
                            Color32::from_rgb(52, 211, 153),
                        )
                    } else {
                        (
                            "System tray agent: No tray host detected (on GNOME, install AppIndicator extension)",
                            palette.text_muted,
                        )
                    };
                    ui.add(
                        egui::Label::new(egui::RichText::new(tray_status).size(9.5).color(tray_color))
                            .wrap(),
                    );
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
                            if ui
                                .checkbox(
                                    &mut app.config.providers.include_agy_partner_pool,
                                    "Include 3rd-party / partner quota pool",
                                )
                                .changed()
                            {
                                changed = true;
                            }
                            ui.add_space(2.0);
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
            #[cfg(target_os = "windows")]
            let shortcuts_hint = "Shortcuts: Ctrl+Alt+U toggle overlay · F5 refresh · Ctrl+C copy summary · Right-click header for quick menu · CLI: --toggle / --refresh.";
            #[cfg(not(target_os = "windows"))]
            let shortcuts_hint = "Shortcuts: F5 refresh · Ctrl+C copy summary · Right-click header for quick menu · CLI: --toggle / --refresh.";
            ui.add(
                egui::Label::new(
                    egui::RichText::new(shortcuts_hint)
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
                    app.persist_config();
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

/// Clickable theme chip with a painted dual-tone color swatch preview.
fn theme_swatch_chip(ui: &mut egui::Ui, theme: OverlayTheme, selected: bool) -> egui::Response {
    let p = theme_palette(theme);
    let label = theme.display_name();
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        egui::FontId::proportional(10.5),
        if selected {
            Color32::from_rgb(241, 245, 249)
        } else {
            Color32::from_rgb(186, 198, 216)
        },
    );
    let desired = egui::vec2(galley.size().x + 24.0, 21.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let bg = if selected {
        Color32::from_rgba_unmultiplied(56, 189, 248, 52)
    } else if resp.hovered() {
        Color32::from_rgba_unmultiplied(148, 163, 184, 38)
    } else {
        Color32::from_rgba_unmultiplied(15, 23, 42, 130)
    };
    let border = if selected {
        Color32::from_rgb(125, 211, 252)
    } else if resp.hovered() {
        Color32::from_rgba_unmultiplied(148, 163, 184, 110)
    } else {
        Color32::from_rgba_unmultiplied(148, 163, 184, 48)
    };

    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(6),
        bg,
        Stroke::new(if selected { 1.1_f32 } else { 0.8_f32 }, border),
        egui::StrokeKind::Inside,
    );

    // 10x10 dual-tone theme swatch preview
    let swatch_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 10.5, rect.center().y),
        egui::vec2(10.0, 10.0),
    );
    painter.rect(
        swatch_rect,
        CornerRadius::same(3),
        Color32::from_rgb(p.bg_rgb.0, p.bg_rgb.1, p.bg_rgb.2),
        Stroke::new(1.0_f32, Color32::from_rgb(p.border_rgb.0, p.border_rgb.1, p.border_rgb.2)),
        egui::StrokeKind::Inside,
    );
    painter.circle_filled(
        swatch_rect.center(),
        2.0,
        Color32::from_rgb(p.border_rgb.0, p.border_rgb.1, p.border_rgb.2),
    );

    let text_pos = egui::pos2(
        swatch_rect.right() + 5.0,
        rect.center().y - galley.size().y * 0.5,
    );
    painter.galley(text_pos, galley, Color32::WHITE);
    resp
}

/// Interactive 2x2 mini-monitor screen corner picker widget.
fn corner_picker_widget(ui: &mut egui::Ui, palette: ThemePalette) -> Option<ScreenCorner> {
    let monitor_size = egui::vec2(72.0, 44.0);
    let (rect, _) = ui.allocate_exact_size(monitor_size, egui::Sense::hover());
    let painter = ui.painter();

    // Outer mini-monitor bezel
    painter.rect(
        rect,
        CornerRadius::same(6),
        Color32::from_rgba_unmultiplied(8, 12, 22, 200),
        Stroke::new(
            1.0_f32,
            Color32::from_rgba_unmultiplied(
                palette.border_rgb.0,
                palette.border_rgb.1,
                palette.border_rgb.2,
                85,
            ),
        ),
        egui::StrokeKind::Inside,
    );

    let inner = rect.shrink(4.0);
    let gap = 3.0_f32;
    let qw = (inner.width() - gap) * 0.5;
    let qh = (inner.height() - gap) * 0.5;

    let quadrants = [
        (
            ScreenCorner::TopLeft,
            "Snap to Top-Left",
            egui::Rect::from_min_size(inner.min, egui::vec2(qw, qh)),
        ),
        (
            ScreenCorner::TopRight,
            "Snap to Top-Right",
            egui::Rect::from_min_size(egui::pos2(inner.min.x + qw + gap, inner.min.y), egui::vec2(qw, qh)),
        ),
        (
            ScreenCorner::BottomLeft,
            "Snap to Bottom-Left",
            egui::Rect::from_min_size(egui::pos2(inner.min.x, inner.min.y + qh + gap), egui::vec2(qw, qh)),
        ),
        (
            ScreenCorner::BottomRight,
            "Snap to Bottom-Right",
            egui::Rect::from_min_size(
                egui::pos2(inner.min.x + qw + gap, inner.min.y + qh + gap),
                egui::vec2(qw, qh),
            ),
        ),
    ];

    let mut chosen = None;
    for (idx, (corner, tip, qrect)) in quadrants.into_iter().enumerate() {
        let id = ui.id().with(("corner_pick", idx));
        let qresp = ui.interact(qrect, id, egui::Sense::click()).on_hover_text(tip);
        let hovered = qresp.hovered();
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let (fill, stroke) = if hovered {
            (
                Color32::from_rgba_unmultiplied(56, 189, 248, 95),
                Color32::from_rgb(125, 211, 252),
            )
        } else {
            (
                Color32::from_rgba_unmultiplied(148, 163, 184, 30),
                Color32::from_rgba_unmultiplied(148, 163, 184, 65),
            )
        };
        painter.rect(
            qrect,
            CornerRadius::same(3),
            fill,
            Stroke::new(0.8_f32, stroke),
            egui::StrokeKind::Inside,
        );

        // Mini corner anchor dot inside each quadrant
        let dot_pos = match corner {
            ScreenCorner::TopLeft => egui::pos2(qrect.left() + 4.5, qrect.top() + 4.5),
            ScreenCorner::TopRight => egui::pos2(qrect.right() - 4.5, qrect.top() + 4.5),
            ScreenCorner::BottomLeft => egui::pos2(qrect.left() + 4.5, qrect.bottom() - 4.5),
            ScreenCorner::BottomRight => egui::pos2(qrect.right() - 4.5, qrect.bottom() - 4.5),
        };
        painter.circle_filled(
            dot_pos,
            1.6,
            if hovered {
                Color32::WHITE
            } else {
                Color32::from_rgba_unmultiplied(203, 213, 225, 165)
            },
        );

        if qresp.clicked() {
            chosen = Some(corner);
        }
    }

    chosen
}
