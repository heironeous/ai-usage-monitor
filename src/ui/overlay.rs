use crate::history::{UsageHistory, UsageSample, STEADY_DAILY_WEEKLY_BUDGET_PCT};
use crate::models::{
    DashboardState, ProviderId, ProviderSnapshot, ProviderStatus, StackStr, UsageBucket, WindowKind,
};
use crate::poller::PollerCommand;
use crate::status::{IncidentLevel, ProviderHealth};
use crate::telemetry::ProviderTelemetry;
use crate::ui::icons;
use crate::ui::{
    provider_accent_color, remaining_bar_color, theme_palette, ThemePalette, UsageMonitorApp,
};
use chrono::{DateTime, Datelike, Local, Utc};
use eframe::egui::{self, pos2, vec2, Color32, CornerRadius, Rect, Sense, Stroke};
use std::fmt::Write as _;

pub fn render(
    app: &mut UsageMonitorApp,
    snapshot_state: &DashboardState,
    _ctx: &egui::Context,
    ui: &mut egui::Ui,
) {
    let now = Utc::now();
    let now_local = Local::now();
    let today_ord = now_local.date_naive().num_days_from_ce();
    let palette = theme_palette(app.config.theme);
    let low_threshold = app.config.low_quota_threshold_percent as f64;
    let stale_after_secs = (app.config.refresh_interval_secs.saturating_mul(2)).max(150) as i64;
    let show_sparklines = app.config.show_sparklines;
    let mut sign_in_requested: Option<ProviderId> = None;
    let mut refresh_provider_requested: Option<ProviderId> = None;
    let mut toggle_collapse: Option<usize> = None;

    let best_headroom = if app.config.show_best_headroom {
        snapshot_state.best_headroom_provider(now)
    } else {
        None
    };
    let next_refill = snapshot_state.next_refill(now);

    let avail = ui.available_rect_before_wrap();
    let has_rec_bar = best_headroom.is_some() || next_refill.is_some();
    let footer_h = if app.config.compact_mode {
        26.0_f32
    } else if has_rec_bar {
        52.0_f32
    } else {
        32.0_f32
    };
    let body_rect = Rect::from_min_max(
        avail.min,
        pos2(avail.max.x, (avail.max.y - footer_h).max(avail.min.y + 40.0)),
    );
    let footer_rect = Rect::from_min_max(pos2(avail.min.x, body_rect.max.y + 2.0), avail.max);

    ui.scope_builder(egui::UiBuilder::new().max_rect(body_rect), |ui| {
        ui.set_clip_rect(body_rect);
        egui::ScrollArea::vertical()
            .id_salt("overlay_cards_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut shown_any = false;
                for (idx, provider_snap) in snapshot_state.providers.iter().enumerate() {
                    if matches!(provider_snap.status, ProviderStatus::Disabled) {
                        continue;
                    }
                    shown_any = true;
                    let health = if app.config.show_provider_status {
                        snapshot_state.health_for(provider_snap.provider)
                    } else {
                        None
                    };
                    let telemetry = if app.config.show_local_telemetry {
                        Some(snapshot_state.telemetry_for(provider_snap.provider))
                    } else {
                        None
                    };
                    if app.config.compact_mode {
                        render_compact_card(
                            ui,
                            provider_snap,
                            health,
                            telemetry,
                            &snapshot_state.history,
                            now,
                            now_local,
                            today_ord,
                            low_threshold,
                            palette,
                            &mut sign_in_requested,
                        );
                    } else {
                        let collapsed = app.collapsed_providers.get(idx).copied().unwrap_or(false);
                        render_expanded_card(
                            ui,
                            provider_snap,
                            health,
                            telemetry,
                            &snapshot_state.history,
                            now,
                            now_local,
                            today_ord,
                            low_threshold,
                            stale_after_secs,
                            show_sparklines,
                            collapsed,
                            palette,
                            &mut sign_in_requested,
                            &mut refresh_provider_requested,
                            &mut toggle_collapse,
                            idx,
                        );
                    }
                    ui.add_space(if app.config.compact_mode { 5.0 } else { 7.0 });
                }

                if !shown_any {
                    ui.vertical_centered(|ui| {
                        ui.add_space(20.0);
                        ui.label(
                            egui::RichText::new("All providers are disabled in Settings.")
                                .size(12.0)
                                .color(palette.text_muted),
                        );
                    });
                }
            });
    });

    if let Some(idx) = toggle_collapse
        && let Some(slot) = app.collapsed_providers.get_mut(idx) {
            *slot = !*slot;
        }
    if let Some(pid) = sign_in_requested {
        app.open_auth_for(pid);
    }
    if let Some(pid) = refresh_provider_requested {
        let _ = app.poller_tx.send(PollerCommand::RefreshProvider(pid));
    }

    // Pinned footer region (always stays cleanly above the bottom rounded border)
    ui.scope_builder(egui::UiBuilder::new().max_rect(footer_rect), |ui| {
        ui.set_clip_rect(footer_rect);

        // Optional "Best headroom" & "Next refill" recommendation bar in expanded mode
        if !app.config.compact_mode && has_rec_bar {
            ui.horizontal(|ui| {
                if let Some((best_pid, best_rem)) = best_headroom {
                    let accent = provider_accent_color(best_pid);
                    let (dot_rect, _) = ui.allocate_exact_size(vec2(7.0, 7.0), Sense::hover());
                    ui.painter().circle_filled(
                        dot_rect.center(),
                        3.5,
                        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 55),
                    );
                    ui.painter().circle_filled(dot_rect.center(), 2.1, accent);
                    ui.label(
                        egui::RichText::new("Headroom")
                            .size(10.0)
                            .color(palette.text_muted),
                    );
                    let mut hr_buf = StackStr::<20>::new();
                    let _ = write!(hr_buf, "{} · {:.0}%", best_pid.short_label(), best_rem);
                    badge(
                        ui,
                        hr_buf.as_str(),
                        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 36),
                        accent,
                    )
                    .on_hover_ui(|ui| {
                        ui.label(format!(
                            "Most sustainable headroom (reset- and outage-aware): {} ({:.0}% min remaining)",
                            best_pid.display_name(),
                            best_rem
                        ));
                    });
                }

                if let Some(refill) = &next_refill {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let accent = provider_accent_color(refill.provider);
                        let cd = refill.countdown_stack(now);
                        let mut text = StackStr::<28>::new();
                        let _ = write!(
                            text,
                            "{} {} · {}",
                            refill.provider.short_label(),
                            refill.window_short,
                            cd.as_str()
                        );
                        badge(
                            ui,
                            text.as_str(),
                            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 26),
                            Color32::from_rgb(203, 213, 225),
                        )
                        .on_hover_ui(|ui| {
                            let local = refill.resets_at.with_timezone(&Local).format("%H:%M");
                            ui.label(format!(
                                "Soonest quota refill: {} · {} ({:.0}% left)\nResets at {}",
                                refill.provider.display_name(),
                                refill.bucket_label,
                                refill.remaining_percent,
                                local
                            ));
                        });
                        ui.label(
                            egui::RichText::new("Refill")
                                .size(9.5)
                                .color(palette.text_muted),
                        );
                    });
                }
            });
            ui.add_space(3.0);
        }

        // Subtle hairline refresh-cycle progress bar above footer
        draw_refresh_progress_hairline(
            ui,
            snapshot_state.last_refresh,
            snapshot_state.next_refresh_at,
            now,
            snapshot_state.is_refreshing,
            palette,
        );
        ui.add_space(3.0);

        // Bottom status & refresh footer (stack-formatted: zero heap String allocations per frame)
        ui.horizontal(|ui| {
            let mut status_buf = StackStr::<64>::new();
            if app.effective_click_through() {
                let _ = status_buf.write_str("Click-through active · tray to disable");
            } else {
                match snapshot_state.last_refresh {
                    Some(ts) => {
                        let ago = now.signed_duration_since(ts).num_seconds().max(0);
                        if ago < 5 {
                            let _ = status_buf.write_str("Just now");
                        } else if ago < 60 {
                            let _ = write!(status_buf, "{ago}s ago");
                        } else {
                            let _ = write!(status_buf, "{}m ago", ago / 60);
                        }
                    }
                    None => {
                        let _ = status_buf.write_str("Loading…");
                    }
                }
                if let Some(next) = snapshot_state.next_refresh_at {
                    let rem = next.signed_duration_since(now).num_seconds().max(0);
                    if rem >= 60 {
                        let _ = write!(status_buf, " · next {}m {:02}s", rem / 60, rem % 60);
                    } else {
                        let _ = write!(status_buf, " · next {rem}s");
                    }
                }
            }

            ui.label(
                egui::RichText::new(status_buf.as_str())
                    .size(10.0)
                    .color(palette.text_muted),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !app.config.compact_mode {
                    ui.add_space(4.0);
                    let refresh_btn = egui::Button::new(
                        egui::RichText::new(if snapshot_state.is_refreshing {
                            "Refreshing…"
                        } else {
                            "Refresh"
                        })
                        .size(10.0)
                        .color(palette.text_primary),
                    )
                    .fill(Color32::from_rgba_unmultiplied(
                        palette.card_rgb.0,
                        palette.card_rgb.1,
                        palette.card_rgb.2,
                        195,
                    ))
                    .stroke(Stroke::new(
                        0.8_f32,
                        Color32::from_rgba_unmultiplied(
                            palette.border_rgb.0,
                            palette.border_rgb.1,
                            palette.border_rgb.2,
                            70,
                        ),
                    ))
                    .corner_radius(CornerRadius::same(6));

                    if ui
                        .add_enabled(!snapshot_state.is_refreshing, refresh_btn)
                        .clicked()
                    {
                        let _ = app.poller_tx.send(PollerCommand::ForceRefresh);
                    }
                }
            });
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn render_compact_card(
    ui: &mut egui::Ui,
    snap: &ProviderSnapshot,
    health: Option<&ProviderHealth>,
    telemetry: Option<&ProviderTelemetry>,
    history: &UsageHistory,
    now: DateTime<Utc>,
    now_local: DateTime<Local>,
    today_ord: i32,
    low_threshold: f64,
    palette: ThemePalette,
    sign_in_requested: &mut Option<ProviderId>,
) {
    let accent = provider_accent_color(snap.provider);
    let is_low = snap
        .min_remaining_percent()
        .map(|m| m <= low_threshold)
        .unwrap_or(false);
    let is_overage = snap.credits.as_ref().is_some_and(|c| c.is_overage);
    let is_severe_outage = health.is_some_and(|h| h.level.is_severe());
    let border_col = if snap.is_throttled || is_low || is_severe_outage {
        Color32::from_rgba_unmultiplied(248, 113, 113, 185)
    } else if is_overage {
        Color32::from_rgba_unmultiplied(251, 191, 36, 175)
    } else {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 60)
    };
    let card_frame = egui::Frame::NONE
        .fill(Color32::from_rgba_unmultiplied(
            palette.card_rgb.0,
            palette.card_rgb.1,
            palette.card_rgb.2,
            135,
        ))
        .corner_radius(CornerRadius::same(9))
        .stroke(Stroke::new(1.0_f32, border_col))
        .inner_margin(egui::Margin::symmetric(8, 5));

    let resp = card_frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            icons::paint_provider_emblem(ui, snap.provider, 15.0, accent);

            ui.label(
                egui::RichText::new(snap.provider.display_name())
                    .size(11.5)
                    .strong()
                    .color(palette.text_primary),
            );

            if let Some(h) = health
                && h.level.is_incident()
            {
                render_health_indicator(ui, h, true);
            }

            if let Some(tel) = telemetry {
                render_activity_pills(ui, tel, true);
            }

            if snap.is_throttled {
                badge(
                    ui,
                    "THROTTLED",
                    Color32::from_rgba_unmultiplied(239, 68, 68, 72),
                    Color32::from_rgb(254, 202, 202),
                );
            } else if is_low {
                badge(
                    ui,
                    "LOW",
                    Color32::from_rgba_unmultiplied(239, 68, 68, 58),
                    Color32::from_rgb(252, 165, 165),
                );
            }

            if is_overage {
                badge(
                    ui,
                    "OVR",
                    Color32::from_rgba_unmultiplied(245, 158, 11, 58),
                    Color32::from_rgb(253, 224, 71),
                )
                .on_hover_text("Spending paid overage credits");
            }

            if let Some(until) = snap.backoff_until {
                let rem_secs = until.signed_duration_since(now).num_seconds();
                if rem_secs > 0 {
                    let mut buf = StackStr::<20>::new();
                    let _ = write!(buf, "429 {}m", (rem_secs / 60).max(1));
                    badge(
                        ui,
                        buf.as_str(),
                        Color32::from_rgba_unmultiplied(245, 158, 11, 48),
                        Color32::from_rgb(252, 211, 77),
                    );
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                match &snap.status {
                    ProviderStatus::AuthRequired(reason) => {
                        let btn = egui::Button::new(
                            egui::RichText::new("Sign in")
                                .size(9.5)
                                .color(Color32::from_rgb(15, 23, 42))
                                .strong(),
                        )
                        .fill(accent)
                        .corner_radius(CornerRadius::same(5));
                        if ui.add(btn).on_hover_text(reason).clicked() {
                            *sign_in_requested = Some(snap.provider);
                        }
                    }
                    ProviderStatus::Error(err) => {
                        badge(
                            ui,
                            "ERR",
                            Color32::from_rgba_unmultiplied(239, 68, 68, 50),
                            Color32::from_rgb(252, 165, 165),
                        )
                        .on_hover_text(err);
                    }
                    ProviderStatus::Refreshing => {
                        ui.label(
                            egui::RichText::new("…")
                                .size(10.5)
                                .color(palette.text_muted),
                        );
                    }
                    _ => {}
                }
            });
        });

        if !snap.buckets.is_empty() {
            ui.add_space(3.0);
            for bucket in snap.buckets.iter().take(2) {
                render_compact_bucket_row(
                    ui,
                    snap.provider,
                    bucket,
                    history,
                    now,
                    now_local,
                    today_ord,
                    palette,
                );
            }
        }
    });

    icons::paint_tinted_specular_sheen(ui.painter(), resp.response.rect, 9.0, accent, 32);
}

#[allow(clippy::too_many_arguments)]
fn render_compact_bucket_row(
    ui: &mut egui::Ui,
    provider: ProviderId,
    bucket: &UsageBucket,
    history: &UsageHistory,
    now: DateTime<Utc>,
    now_local: DateTime<Local>,
    today_ord: i32,
    palette: ThemePalette,
) {
    let rem = bucket.remaining_percent;
    let bar_col = remaining_bar_color(rem);
    let pace_mark = bucket.time_remaining_percent(now);
    let (win_bg, win_fg) = window_pill_colors(&bucket.window);

    let row_resp = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        window_pill(ui, bucket.window.short_label(), win_bg, win_fg);

        let bar_width = (ui.available_width() - 90.0).max(54.0);
        draw_usage_bar(ui, bar_width, 6.5, rem, pace_mark, bar_col);

        let mut pct_buf = StackStr::<8>::new();
        let _ = write!(pct_buf, "{:>3.0}%", rem);
        ui.label(
            egui::RichText::new(pct_buf.as_str())
                .size(10.5)
                .monospace()
                .strong()
                .color(bar_col),
        );

        let cd_buf = bucket.countdown_stack(now);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(cd_buf.as_str())
                    .size(9.5)
                    .color(palette.text_muted),
            );
        });
    });

    // Lazy tooltip: zero String allocations or forecast computation unless actually hovered.
    row_resp.response.on_hover_ui(|ui| {
        let forecast = history.forecast(provider, bucket, now);
        let weekly_today = history.weekly_burn_today_for_day(provider, bucket, today_ord);
        ui.label(bucket_hover_tooltip(
            bucket,
            now,
            now_local,
            forecast.as_ref(),
            weekly_today,
        ));
    });
}

#[allow(clippy::too_many_arguments)]
fn render_expanded_card(
    ui: &mut egui::Ui,
    snap: &ProviderSnapshot,
    health: Option<&ProviderHealth>,
    telemetry: Option<&ProviderTelemetry>,
    history: &UsageHistory,
    now: DateTime<Utc>,
    now_local: DateTime<Local>,
    today_ord: i32,
    low_threshold: f64,
    stale_after_secs: i64,
    show_sparklines: bool,
    collapsed: bool,
    palette: ThemePalette,
    sign_in_requested: &mut Option<ProviderId>,
    refresh_provider_requested: &mut Option<ProviderId>,
    toggle_collapse: &mut Option<usize>,
    provider_idx: usize,
) {
    let accent = provider_accent_color(snap.provider);
    let is_low = snap
        .min_remaining_percent()
        .map(|m| m <= low_threshold)
        .unwrap_or(false);
    let is_overage = snap.credits.as_ref().is_some_and(|c| c.is_overage);
    let is_severe_outage = health.is_some_and(|h| h.level.is_severe());
    let is_stale = snap
        .last_updated
        .map(|ts| now.signed_duration_since(ts).num_seconds() > stale_after_secs)
        .unwrap_or(false);
    let border_col = if snap.is_throttled || is_low || is_severe_outage {
        Color32::from_rgba_unmultiplied(248, 113, 113, 185)
    } else if is_overage {
        Color32::from_rgba_unmultiplied(251, 191, 36, 175)
    } else {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 72)
    };
    let card_margin = if collapsed {
        egui::Margin::symmetric(10, 7)
    } else {
        egui::Margin::symmetric(11, 9)
    };
    let card_frame = egui::Frame::NONE
        .fill(Color32::from_rgba_unmultiplied(
            palette.card_rgb.0,
            palette.card_rgb.1,
            palette.card_rgb.2,
            154,
        ))
        .corner_radius(CornerRadius::same(11))
        .stroke(Stroke::new(1.0_f32, border_col))
        .inner_margin(card_margin);

    let resp = card_frame.show(ui, |ui| {
        // Card Header (click chevron or provider name to collapse/expand)
        ui.horizontal(|ui| {
            let chev = icons::paint_chevron(ui, collapsed, palette.text_muted)
                .on_hover_text(if collapsed { "Expand provider" } else { "Collapse provider" });
            if chev.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if chev.clicked() {
                *toggle_collapse = Some(provider_idx);
            }

            icons::paint_provider_emblem(ui, snap.provider, 18.0, accent);

            let title_resp = ui.add(
                egui::Label::new(
                    egui::RichText::new(snap.provider.display_name())
                        .size(13.0)
                        .strong()
                        .color(palette.text_primary),
                )
                .sense(Sense::click()),
            );
            if title_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if title_resp.clicked() {
                *toggle_collapse = Some(provider_idx);
            }

            if let Some(plan) = &snap.plan_name {
                badge(
                    ui,
                    plan,
                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 34),
                    accent,
                );
            }

            if let Some(h) = health {
                render_health_indicator(ui, h, false);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if collapsed {
                    // Compact inline summary chips when card is collapsed
                    if snap.buckets.is_empty() {
                        ui.label(
                            egui::RichText::new(match &snap.status {
                                ProviderStatus::AuthRequired(_) => "Sign in",
                                ProviderStatus::Error(_) => "Error",
                                _ => "—",
                            })
                            .size(10.5)
                            .color(palette.text_muted),
                        );
                    } else {
                        for bucket in snap.buckets.iter().take(2).rev() {
                            let rem = bucket.remaining_percent;
                            let col = remaining_bar_color(rem);
                            let mut chip = StackStr::<16>::new();
                            let _ = write!(chip, "{} {:.0}%", bucket.window.short_label(), rem);
                            badge(
                                ui,
                                chip.as_str(),
                                Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 28),
                                col,
                            );
                        }
                    }
                    return;
                }

                if icons::card_refresh_button(ui, snap.provider.refresh_tooltip()).clicked() {
                    *refresh_provider_requested = Some(snap.provider);
                }

                if let Some(source) = &snap.auth_source {
                    badge(
                        ui,
                        source.short_badge(),
                        Color32::from_rgba_unmultiplied(148, 163, 184, 28),
                        palette.text_muted,
                    )
                    .on_hover_ui(|ui| {
                        let mut parts = Vec::new();
                        if let Some(acct) = &snap.account_label {
                            parts.push(acct.clone());
                        }
                        if let Some(ts) = snap.last_updated {
                            parts.push(format!("updated {}", ts.with_timezone(&Local).format("%H:%M:%S")));
                        }
                        if let Some(ms) = snap.poll_latency_ms {
                            parts.push(format!("{ms} ms"));
                        }
                        if parts.is_empty() {
                            ui.label("Connected");
                        } else {
                            ui.label(parts.join(" · "));
                        }
                    });
                }
            });
        });

        if collapsed {
            return;
        }

        // Dedicated wrapping badge sub-row for alerts, live agent activity, backoff, and latency
        // so the header title row never collides with the right-aligned auth/refresh controls.
        let has_backoff = snap
            .backoff_until
            .is_some_and(|until| until.signed_duration_since(now).num_seconds() > 0);
        let has_slow_latency = snap.poll_latency_ms.is_some_and(|ms| ms >= 2500);
        let has_activity = telemetry.is_some_and(|t| t.active_sessions > 0 || t.waiting_sessions > 0);
        if snap.is_throttled
            || is_low
            || is_overage
            || has_backoff
            || has_slow_latency
            || is_stale
            || has_activity
        {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(5.0, 3.0);
                if let Some(tel) = telemetry {
                    render_activity_pills(ui, tel, false);
                }
                if snap.is_throttled {
                    badge(
                        ui,
                        "THROTTLED",
                        Color32::from_rgba_unmultiplied(239, 68, 68, 72),
                        Color32::from_rgb(254, 202, 202),
                    )
                    .on_hover_text(
                        "Provider reports rate limit reached (requests currently blocked)",
                    );
                } else if is_low {
                    badge(
                        ui,
                        "LOW",
                        Color32::from_rgba_unmultiplied(239, 68, 68, 60),
                        Color32::from_rgb(252, 165, 165),
                    );
                }
                if is_overage {
                    badge(
                        ui,
                        "OVERAGE",
                        Color32::from_rgba_unmultiplied(245, 158, 11, 58),
                        Color32::from_rgb(253, 224, 71),
                    )
                    .on_hover_text(
                        "Spending paid extra-usage credits beyond included subscription quota",
                    );
                }
                if let Some(until) = snap.backoff_until {
                    let rem_secs = until.signed_duration_since(now).num_seconds();
                    if rem_secs > 0 {
                        let mut buf = StackStr::<20>::new();
                        let _ = write!(buf, "Retry {}m {:02}s", rem_secs / 60, rem_secs % 60);
                        badge(
                            ui,
                            buf.as_str(),
                            Color32::from_rgba_unmultiplied(245, 158, 11, 48),
                            Color32::from_rgb(252, 211, 77),
                        )
                        .on_hover_text(
                            "Backing off scheduled polls after HTTP 429 (click Refresh to retry now)",
                        );
                    }
                }
                if let Some(ms) = snap.poll_latency_ms
                    && ms >= 2500
                {
                    let mut lat_buf = StackStr::<12>::new();
                    let _ = write!(lat_buf, "{:.1}s", ms as f64 / 1000.0);
                    badge(
                        ui,
                        lat_buf.as_str(),
                        Color32::from_rgba_unmultiplied(245, 158, 11, 36),
                        Color32::from_rgb(252, 211, 77),
                    )
                    .on_hover_ui(|ui| {
                        ui.label(format!("Slow provider response ({ms} ms)"));
                    });
                }
                if is_stale {
                    badge(
                        ui,
                        "stale",
                        Color32::from_rgba_unmultiplied(245, 158, 11, 45),
                        Color32::from_rgb(252, 211, 77),
                    );
                }
            });
        }

        ui.add_space(6.0);

        // Card Body
        match &snap.status {
            ProviderStatus::AuthRequired(reason) => {
                ui.label(
                    egui::RichText::new(reason)
                        .size(11.0)
                        .color(palette.text_muted),
                );
                ui.add_space(7.0);
                let btn = egui::Button::new(
                    egui::RichText::new(format!("Sign in to {} →", snap.provider.display_name()))
                        .size(11.5)
                        .strong()
                        .color(Color32::from_rgb(12, 18, 30)),
                )
                .fill(accent)
                .corner_radius(CornerRadius::same(7));
                if ui.add(btn).clicked() {
                    *sign_in_requested = Some(snap.provider);
                }
            }
            ProviderStatus::Refreshing if snap.buckets.is_empty() => {
                ui.label(
                    egui::RichText::new("Detecting session & loading limits…")
                        .size(11.0)
                        .color(palette.text_muted),
                );
            }
            ProviderStatus::Error(err) if snap.buckets.is_empty() => {
                ui.label(
                    egui::RichText::new(err)
                        .size(11.0)
                        .color(Color32::from_rgb(252, 165, 165)),
                );
                ui.add_space(4.0);
                if ui.small_button("Authenticate / Configure").clicked() {
                    *sign_in_requested = Some(snap.provider);
                }
            }
            _ => {
                if snap.buckets.is_empty() {
                    ui.label(
                        egui::RichText::new("Connected — no active quota buckets reported.")
                            .size(11.0)
                            .color(palette.text_muted),
                    );
                } else {
                    for (idx, bucket) in snap.buckets.iter().enumerate() {
                        if idx > 0 {
                            ui.add_space(6.0);
                        }
                        render_expanded_bucket(
                            ui,
                            snap.provider,
                            bucket,
                            history,
                            now,
                            now_local,
                            today_ord,
                            show_sparklines,
                            palette,
                        );
                    }
                }

                if let Some(credits) = &snap.credits {
                    ui.add_space(6.0);
                    let mut cred_lbl = StackStr::<36>::new();
                    let _ = write!(cred_lbl, "{}:", credits.label);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(cred_lbl.as_str())
                                .size(10.5)
                                .color(palette.text_muted),
                        );
                        ui.label(
                            egui::RichText::new(&credits.detail)
                                .size(10.5)
                                .strong()
                                .color(if credits.is_overage {
                                    Color32::from_rgb(253, 224, 71)
                                } else {
                                    palette.text_primary
                                }),
                        );
                    });
                    if let Some(used_pct) = credits.used_percent {
                        ui.add_space(2.0);
                        let overage_col = if used_pct >= 80.0 {
                            Color32::from_rgb(248, 113, 113)
                        } else {
                            Color32::from_rgb(251, 191, 36)
                        };
                        let w = ui.available_width();
                        draw_usage_bar(ui, w, 5.0, used_pct.clamp(0.0, 100.0), None, overage_col)
                            .on_hover_ui(|ui| {
                                ui.label(format!("{:.0}% of extra-usage budget spent", used_pct));
                            });
                    }
                }

                if let Some(rc) = &snap.reset_credits
                    && rc.available_count > 0
                {
                    ui.add_space(4.0);
                    let summary = rc.summary_stack(now);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Reset credits:")
                                .size(10.0)
                                .color(palette.text_muted),
                        );
                        ui.label(
                            egui::RichText::new(summary.as_str())
                                .size(10.0)
                                .strong()
                                .color(Color32::from_rgb(125, 211, 252)),
                        );
                    });
                }

                if let Some(tel) = telemetry
                    && (tel.today_total_tokens() > 0 || tel.active_context_percent.is_some())
                {
                    ui.add_space(5.0);
                    render_telemetry_strip(ui, tel, palette);
                }

                if let Some(err) = &snap.last_error {
                    ui.add_space(5.0);
                    ui.label(
                        egui::RichText::new(format!("⚠ {err}"))
                            .size(10.0)
                            .color(Color32::from_rgb(251, 191, 36)),
                    );
                }
            }
        }
    });

    // Subtle accent-tinted glass specular top rim on each card
    icons::paint_tinted_specular_sheen(ui.painter(), resp.response.rect, 11.0, accent, 38);
}

#[allow(clippy::too_many_arguments)]
fn render_expanded_bucket(
    ui: &mut egui::Ui,
    provider: ProviderId,
    bucket: &UsageBucket,
    history: &UsageHistory,
    now: DateTime<Utc>,
    now_local: DateTime<Local>,
    today_ord: i32,
    show_sparklines: bool,
    palette: ThemePalette,
) {
    let rem = bucket.remaining_percent;
    let bar_col = remaining_bar_color(rem);
    let is_critical = rem <= 15.0;
    let samples = history.samples_for(provider, &bucket.label);
    let forecast = if show_sparklines {
        history.forecast(provider, bucket, now)
    } else {
        None
    };
    let (win_bg, win_fg) = window_pill_colors(&bucket.window);

    ui.horizontal(|ui| {
        window_pill(ui, bucket.window.short_label(), win_bg, win_fg);
        ui.label(
            egui::RichText::new(&bucket.label)
                .size(11.5)
                .color(palette.text_primary),
        );

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut pct_buf = StackStr::<8>::new();
            let _ = write!(pct_buf, "{:.0}%", rem);
            if is_critical {
                egui::Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(248, 113, 113, 38))
                    .stroke(Stroke::new(
                        0.8_f32,
                        Color32::from_rgba_unmultiplied(248, 113, 113, 115),
                    ))
                    .corner_radius(CornerRadius::same(5))
                    .inner_margin(egui::Margin::symmetric(5, 0))
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(pct_buf.as_str())
                                .size(11.5)
                                .monospace()
                                .strong()
                                .color(Color32::from_rgb(254, 202, 202)),
                        );
                    });
            } else {
                ui.label(
                    egui::RichText::new(pct_buf.as_str())
                        .size(12.0)
                        .monospace()
                        .strong()
                        .color(bar_col),
                );
            }
            if show_sparklines && samples.len() >= 2 {
                let sample_count = samples.len();
                draw_sparkline(ui, 46.0, 14.0, samples, bar_col).on_hover_ui(|ui| {
                    ui.label(format!("Recent trend ({sample_count} samples)"));
                });
            }
        });
    });

    ui.add_space(3.0);
    let full_w = ui.available_width();
    let pace_mark = bucket.time_remaining_percent(now);
    let bar_resp = draw_usage_bar(ui, full_w, 8.0, rem, pace_mark, bar_col);
    let weekly_today = history.weekly_burn_today_for_day(provider, bucket, today_ord);
    bar_resp.on_hover_ui(|ui| {
        let fc = forecast
            .clone()
            .or_else(|| history.forecast(provider, bucket, now));
        ui.label(bucket_hover_tooltip(
            bucket,
            now,
            now_local,
            fc.as_ref(),
            weekly_today,
        ));
    });
    ui.add_space(2.5);

    ui.horizontal(|ui| {
        let reset_buf = bucket.reset_line_stack(now, now_local);
        ui.label(
            egui::RichText::new(reset_buf.as_str())
                .size(10.0)
                .color(palette.text_muted),
        );

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(burned) = weekly_today {
                let over_steady = burned > STEADY_DAILY_WEEKLY_BUDGET_PCT;
                let (bg, fg) = if over_steady {
                    (
                        Color32::from_rgba_unmultiplied(245, 158, 11, 34),
                        Color32::from_rgb(252, 211, 77),
                    )
                } else {
                    (
                        Color32::from_rgba_unmultiplied(167, 139, 250, 28),
                        Color32::from_rgb(196, 181, 253),
                    )
                };
                let mut buf = StackStr::<16>::new();
                let _ = write!(buf, "Today -{:.0}%", burned);
                badge(ui, buf.as_str(), bg, fg).on_hover_ui(|ui| {
                    ui.label(format!(
                        "Burned {:.1}% of weekly budget today (steady pace: {:.1}%/day)",
                        burned, STEADY_DAILY_WEEKLY_BUDGET_PCT
                    ));
                });
            } else if let Some(fc) = &forecast {
                let (bg, fg) = if fc.is_warning() {
                    (
                        Color32::from_rgba_unmultiplied(245, 158, 11, 34),
                        Color32::from_rgb(252, 211, 77),
                    )
                } else {
                    (
                        Color32::from_rgba_unmultiplied(56, 189, 248, 26),
                        Color32::from_rgb(125, 211, 252),
                    )
                };
                let badge_buf = fc.compact_badge_stack();
                badge(ui, badge_buf.as_str(), bg, fg).on_hover_ui(|ui| {
                    ui.label(fc.short_text());
                });
            } else {
                let mut used_buf = StackStr::<16>::new();
                let _ = write!(used_buf, "{:.0}% used", bucket.used_percent);
                ui.label(
                    egui::RichText::new(used_buf.as_str())
                        .size(9.5)
                        .color(Color32::from_rgb(100, 116, 139)),
                );
            }
        });
    });
}

/// Signature glass HUD progress gauge with recessed track, subtle quarter dividers,
/// glossy top highlight, luminous fill tip, and high-contrast pacing tick.
fn draw_usage_bar(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    remaining_percent: f64,
    pacing_time_remaining_percent: Option<f64>,
    fill_color: Color32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let radius = CornerRadius::same((height / 2.0).round() as u8);
    let painter = ui.painter();

    // Recessed dark glass track with subtle rim
    painter.rect(
        rect,
        radius,
        Color32::from_rgba_unmultiplied(8, 12, 22, 215),
        Stroke::new(0.6_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 20)),
        egui::StrokeKind::Inside,
    );

    // Subtle 25% / 50% / 75% spatial reference hairlines inside track
    let tick_col = Color32::from_rgba_unmultiplied(255, 255, 255, 16);
    for q in [0.25_f32, 0.50, 0.75] {
        let qx = rect.left() + rect.width() * q;
        painter.line_segment(
            [pos2(qx, rect.top() + 1.5), pos2(qx, rect.bottom() - 1.5)],
            Stroke::new(0.75_f32, tick_col),
        );
    }

    // Remaining capacity fill with glossy top sheen & bright tip
    let frac = (remaining_percent / 100.0).clamp(0.0, 1.0) as f32;
    if frac > 0.005 {
        let fill_w = (rect.width() * frac).max(height).min(rect.width());
        let filled = Rect::from_min_size(rect.min, vec2(fill_w, rect.height()));
        painter.rect_filled(filled, radius, fill_color);

        // Top-half translucent specular highlight for layered glass depth
        let sheen = Rect::from_min_size(
            pos2(filled.left() + 1.0, filled.top() + 0.5),
            vec2((filled.width() - 2.0).max(0.0), (filled.height() * 0.44).max(1.0)),
        );
        if sheen.width() > 2.0 {
            painter.rect_filled(
                sheen,
                CornerRadius::same((sheen.height() / 2.0).round() as u8),
                Color32::from_rgba_unmultiplied(255, 255, 255, 52),
            );
        }

        // Subtle luminous end-cap accent when partially filled
        if frac > 0.04 && frac < 0.98 {
            let tip_c = pos2(filled.right() - height * 0.45, filled.center().y);
            painter.circle_filled(
                tip_c,
                (height * 0.28).max(1.4),
                Color32::from_rgba_unmultiplied(255, 255, 255, 110),
            );
        }
    }

    // High-contrast steady-burn pacing tick (dark casing + bright white hairline)
    if let Some(time_rem) = pacing_time_remaining_percent {
        let t_frac = (time_rem / 100.0).clamp(0.02, 0.98) as f32;
        let x = rect.left() + rect.width() * t_frac;
        painter.line_segment(
            [pos2(x, rect.top() - 1.2), pos2(x, rect.bottom() + 1.2)],
            Stroke::new(3.0_f32, Color32::from_rgba_unmultiplied(8, 12, 22, 185)),
        );
        painter.line_segment(
            [pos2(x, rect.top() - 1.0), pos2(x, rect.bottom() + 1.0)],
            Stroke::new(1.4_f32, Color32::from_rgba_unmultiplied(248, 250, 252, 225)),
        );
    }

    resp
}

/// Draw a sleek filled-area sparkline in ONE batched GPU mesh (instead of N polygon allocations).
fn draw_sparkline(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    samples: &[UsageSample],
    stroke_color: Color32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let n = samples.len();
    if n < 2 {
        return resp;
    }
    let painter = ui.painter();
    let step_x = rect.width() / (n - 1) as f32;
    let stroke = Stroke::new(
        1.35_f32,
        Color32::from_rgba_unmultiplied(stroke_color.r(), stroke_color.g(), stroke_color.b(), 215),
    );
    let area_fill =
        Color32::from_rgba_unmultiplied(stroke_color.r(), stroke_color.g(), stroke_color.b(), 34);

    // Single pre-allocated triangle strip mesh for the area fill + single batched polyline stroke
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(n * 2);
    mesh.indices.reserve((n - 1) * 6);
    let mut line_pts = Vec::with_capacity(n);

    for (i, s) in samples.iter().enumerate() {
        let x = rect.left() + step_x * (i as f32);
        let frac = (s.remaining_percent / 100.0).clamp(0.0, 1.0);
        let top_pt = pos2(x, rect.bottom() - (rect.height() - 2.0) * frac - 1.0);
        let bot_pt = pos2(x, rect.bottom());

        mesh.vertices.push(egui::epaint::Vertex {
            pos: top_pt,
            uv: egui::epaint::WHITE_UV,
            color: area_fill,
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: bot_pt,
            uv: egui::epaint::WHITE_UV,
            color: Color32::TRANSPARENT,
        });

        if i > 0 {
            let base = ((i - 1) * 2) as u32;
            mesh.indices
                .extend_from_slice(&[base, base + 2, base + 1, base + 1, base + 2, base + 3]);
        }

        line_pts.push(top_pt);
    }

    let last = line_pts.last().copied();
    painter.add(egui::Shape::mesh(mesh));
    painter.add(egui::Shape::line(line_pts, stroke));

    if let Some(last) = last {
        painter.circle_filled(
            last,
            3.2,
            Color32::from_rgba_unmultiplied(stroke_color.r(), stroke_color.g(), stroke_color.b(), 65),
        );
        painter.circle_filled(last, 1.7, stroke_color);
    }
    resp
}

/// Razor-thin auto-refresh countdown hairline above the footer.
fn draw_refresh_progress_hairline(
    ui: &mut egui::Ui,
    last_refresh: Option<DateTime<Utc>>,
    next_refresh: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    is_refreshing: bool,
    palette: ThemePalette,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.5), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(1),
        Color32::from_rgba_unmultiplied(
            palette.border_rgb.0,
            palette.border_rgb.1,
            palette.border_rgb.2,
            28,
        ),
    );

    if is_refreshing {
        let t = ((ui.ctx().input(|i| i.time) as f32 * 0.9) % 1.0).clamp(0.0, 1.0);
        let seg_w = (rect.width() * 0.28).max(24.0);
        let x0 = rect.left() + (rect.width() - seg_w) * t;
        let seg = Rect::from_min_size(pos2(x0, rect.top()), vec2(seg_w, rect.height()));
        painter.rect_filled(
            seg,
            CornerRadius::same(1),
            Color32::from_rgba_unmultiplied(56, 189, 248, 190),
        );
        return;
    }

    if let (Some(start), Some(end)) = (last_refresh, next_refresh) {
        let total = end.signed_duration_since(start).num_milliseconds().max(1) as f32;
        let elapsed = now.signed_duration_since(start).num_milliseconds().max(0) as f32;
        let frac = (elapsed / total).clamp(0.0, 1.0);
        let fill = Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height()));
        painter.rect_filled(
            fill,
            CornerRadius::same(1),
            Color32::from_rgba_unmultiplied(125, 211, 252, 115),
        );
    }
}

fn window_pill_colors(window: &WindowKind) -> (Color32, Color32) {
    match window {
        WindowKind::Hourly => (
            Color32::from_rgba_unmultiplied(251, 191, 36, 30),
            Color32::from_rgb(252, 211, 77),
        ),
        WindowKind::FiveHour => (
            Color32::from_rgba_unmultiplied(56, 189, 248, 28),
            Color32::from_rgb(125, 211, 252),
        ),
        WindowKind::Weekly => (
            Color32::from_rgba_unmultiplied(167, 139, 250, 30),
            Color32::from_rgb(196, 181, 253),
        ),
        WindowKind::Daily | WindowKind::Monthly | WindowKind::Custom(_) => (
            Color32::from_rgba_unmultiplied(148, 163, 184, 28),
            Color32::from_rgb(203, 213, 225),
        ),
    }
}

fn window_pill(ui: &mut egui::Ui, label: &str, fill: Color32, text_color: Color32) {
    egui::Frame::NONE
        .fill(fill)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(4, 1))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(label)
                    .size(9.0)
                    .monospace()
                    .strong()
                    .color(text_color),
            );
        });
}

fn bucket_hover_tooltip(
    bucket: &UsageBucket,
    now: DateTime<Utc>,
    now_local: DateTime<Local>,
    forecast: Option<&crate::history::BurnForecast>,
    weekly_burn_today: Option<f64>,
) -> String {
    let mut lines = vec![format!(
        "{} — {:.1}% left ({:.1}% used)",
        bucket.label, bucket.remaining_percent, bucket.used_percent
    )];
    let countdown = bucket.countdown_text(now);
    match bucket.reset_local_text_at(now_local) {
        Some(local_str) if !bucket.window_inactive => {
            lines.push(format!("Resets in {countdown} ({local_str})"));
        }
        Some(local_str) => lines.push(local_str),
        None => lines.push(format!("Reset: {countdown}")),
    }
    if let Some(pace) = bucket.pacing_summary(now) {
        lines.push(pace);
    }
    if let Some(burned) = weekly_burn_today {
        lines.push(format!(
            "Burned {:.1}% of weekly budget today (steady: {:.1}%/day)",
            burned, STEADY_DAILY_WEEKLY_BUDGET_PCT
        ));
    }
    if let Some(fc) = forecast {
        lines.push(fc.short_text());
    }
    lines.join("\n")
}

fn badge(ui: &mut egui::Ui, text: &str, fill: Color32, text_color: Color32) -> egui::Response {
    egui::Frame::NONE
        .fill(fill)
        .corner_radius(CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(9.5).strong().color(text_color));
        })
        .response
}

fn render_health_indicator(ui: &mut egui::Ui, health: &ProviderHealth, compact: bool) {
    let (dot_col, bg_col, fg_col) = match health.level {
        IncidentLevel::Operational => (
            Color32::from_rgb(52, 211, 153),
            Color32::TRANSPARENT,
            Color32::from_rgb(52, 211, 153),
        ),
        IncidentLevel::Maintenance => (
            Color32::from_rgb(96, 165, 250),
            Color32::from_rgba_unmultiplied(59, 130, 246, 42),
            Color32::from_rgb(147, 197, 253),
        ),
        IncidentLevel::Degraded => (
            Color32::from_rgb(251, 191, 36),
            Color32::from_rgba_unmultiplied(245, 158, 11, 48),
            Color32::from_rgb(253, 224, 71),
        ),
        IncidentLevel::PartialOutage | IncidentLevel::MajorOutage => (
            Color32::from_rgb(248, 113, 113),
            Color32::from_rgba_unmultiplied(239, 68, 68, 62),
            Color32::from_rgb(254, 202, 202),
        ),
    };

    let resp = if !health.level.is_incident() || compact {
        let (rect, resp) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::click());
        let c = rect.center();
        ui.painter().circle_filled(
            c,
            3.8,
            Color32::from_rgba_unmultiplied(dot_col.r(), dot_col.g(), dot_col.b(), 55),
        );
        ui.painter().circle_filled(c, 2.2, dot_col);
        resp
    } else {
        let resp = badge(ui, health.level.short_label(), bg_col, fg_col);
        ui.interact(resp.rect, ui.id().with(&health.status_url), Sense::click())
    };

    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if resp.clicked() {
        let _ = crate::auth::open_browser(&health.status_url);
    }
    resp.on_hover_ui(|ui| {
        let checked = health.checked_at.with_timezone(&Local).format("%H:%M");
        ui.label(format!(
            "{}\nChecked {} · click to open status page",
            health.description, checked
        ));
    });
}

fn render_activity_pills(ui: &mut egui::Ui, tel: &ProviderTelemetry, compact: bool) {
    if tel.active_sessions > 0 {
        let active = tel.active_sessions;
        let mut buf = StackStr::<16>::new();
        if compact {
            let _ = write!(buf, "{active} run");
        } else {
            let _ = write!(buf, "{active} active");
        }
        badge(
            ui,
            buf.as_str(),
            Color32::from_rgba_unmultiplied(16, 185, 129, 44),
            Color32::from_rgb(110, 231, 183),
        )
        .on_hover_ui(|ui| {
            ui.label(format!("{active} local CLI session(s) actively running"));
        });
    }
    if tel.waiting_sessions > 0 {
        let waiting = tel.waiting_sessions;
        let mut buf = StackStr::<16>::new();
        if compact {
            let _ = write!(buf, "{waiting} wait");
        } else {
            let _ = write!(buf, "{waiting} waiting");
        }
        badge(
            ui,
            buf.as_str(),
            Color32::from_rgba_unmultiplied(245, 158, 11, 48),
            Color32::from_rgb(253, 224, 71),
        )
        .on_hover_ui(|ui| {
            ui.label(format!(
                "{waiting} local CLI session(s) awaiting your input or tool approval"
            ));
        });
    }
}

fn render_telemetry_strip(
    ui: &mut egui::Ui,
    tel: &ProviderTelemetry,
    palette: ThemePalette,
) {
    let total = tel.today_total_tokens();
    let row = egui::Frame::NONE
        .fill(Color32::from_rgba_unmultiplied(15, 23, 42, 95))
        .corner_radius(CornerRadius::same(6))
        .stroke(Stroke::new(
            0.7_f32,
            Color32::from_rgba_unmultiplied(
                palette.border_rgb.0,
                palette.border_rgb.1,
                palette.border_rgb.2,
                34,
            ),
        ))
        .inner_margin(egui::Margin::symmetric(7, 3))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if total > 0 {
                    let tok = ProviderTelemetry::format_tokens_stack(total);
                    let mut tok_buf = StackStr::<24>::new();
                    let _ = write!(tok_buf, "{} tok", tok.as_str());
                    ui.label(
                        egui::RichText::new(tok_buf.as_str())
                            .size(9.5)
                            .monospace()
                            .color(palette.text_primary),
                    );
                    if tel.today_api_equiv_usd >= 0.01 {
                        let mut usd_buf = StackStr::<16>::new();
                        let _ = write!(usd_buf, "~${:.2}", tel.today_api_equiv_usd);
                        ui.label(
                            egui::RichText::new(usd_buf.as_str())
                                .size(9.5)
                                .monospace()
                                .color(Color32::from_rgb(125, 211, 252)),
                        );
                    }
                }
                if let Some(hit) = tel.cache_hit_ratio {
                    let col = if hit < 70.0 {
                        Color32::from_rgb(251, 191, 36)
                    } else {
                        Color32::from_rgb(52, 211, 153)
                    };
                    let mut cache_buf = StackStr::<16>::new();
                    let _ = write!(cache_buf, "Cache {:.0}%", hit);
                    ui.label(
                        egui::RichText::new(cache_buf.as_str())
                            .size(9.5)
                            .monospace()
                            .strong()
                            .color(col),
                    );
                }
                if let Some(ctx_pct) = tel.active_context_percent {
                    let col = if ctx_pct >= 85.0 {
                        Color32::from_rgb(248, 113, 113)
                    } else if ctx_pct >= 70.0 {
                        Color32::from_rgb(251, 191, 36)
                    } else {
                        palette.text_muted
                    };
                    let mut ctx_buf = StackStr::<16>::new();
                    let _ = write!(ctx_buf, "Ctx {:.0}%", ctx_pct);
                    ui.label(
                        egui::RichText::new(ctx_buf.as_str())
                            .size(9.5)
                            .monospace()
                            .strong()
                            .color(col),
                    );
                }
            });
        });

    row.response.on_hover_ui(|ui| {
        let mut lines = Vec::new();
        lines.push("Today's local CLI telemetry:".to_string());
        if total > 0 {
            lines.push(format!(
                "Input: {} · Cached read: {} · Output: {}",
                ProviderTelemetry::format_tokens(tel.today_input_tokens),
                ProviderTelemetry::format_tokens(tel.today_cache_read_tokens),
                ProviderTelemetry::format_tokens(tel.today_output_tokens),
            ));
            if tel.today_cache_create_tokens > 0 {
                lines.push(format!(
                    "Cache write: {}",
                    ProviderTelemetry::format_tokens(tel.today_cache_create_tokens)
                ));
            }
            if tel.today_reasoning_tokens > 0 {
                lines.push(format!(
                    "Reasoning: {}",
                    ProviderTelemetry::format_tokens(tel.today_reasoning_tokens)
                ));
            }
            lines.push(format!(
                "Estimated API-equivalent value today: ~${:.2}",
                tel.today_api_equiv_usd
            ));
        }
        if let Some(hit) = tel.cache_hit_ratio {
            lines.push(format!(
                "Prompt cache hit rate: {:.1}%{}",
                hit,
                if hit < 70.0 {
                    " (low — context churn burns quota faster)"
                } else {
                    ""
                }
            ));
        }
        if let Some(ctx_pct) = tel.active_context_percent {
            let model_str = tel
                .active_model
                .as_deref()
                .map(|m| format!(" ({m})"))
                .unwrap_or_default();
            lines.push(format!("Latest session context fill: {:.0}%{model_str}", ctx_pct));
        }
        ui.label(lines.join("\n"));
    });
}
