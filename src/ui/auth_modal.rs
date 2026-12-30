use crate::auth::{antigravity as agy_auth, claude as claude_auth};
use crate::models::ProviderId;
use crate::poller::PollerCommand;
use crate::ui::icons;
use crate::ui::{provider_accent_color, theme_palette, ActiveView, UsageMonitorApp};
use eframe::egui::{self, Color32, CornerRadius, Stroke};

pub fn render(
    app: &mut UsageMonitorApp,
    _ctx: &egui::Context,
    ui: &mut egui::Ui,
    provider: ProviderId,
) {
    let accent = provider_accent_color(provider);
    let palette = theme_palette(app.config.theme);

    let avail = ui.available_rect_before_wrap();
    let footer_h = 34.0_f32;
    let body_rect = egui::Rect::from_min_max(
        avail.min,
        egui::pos2(avail.max.x, (avail.max.y - footer_h).max(avail.min.y + 80.0)),
    );
    let footer_rect = egui::Rect::from_min_max(
        egui::pos2(avail.min.x, body_rect.max.y + 4.0),
        avail.max,
    );

    ui.scope_builder(egui::UiBuilder::new().max_rect(body_rect), |ui| {
        ui.set_clip_rect(body_rect);
        egui::ScrollArea::vertical()
            .id_salt("auth_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width((body_rect.width() - 6.0).max(180.0));
                // Provider hero header card
            let hero = egui::Frame::NONE
                .fill(Color32::from_rgba_unmultiplied(
                    palette.card_rgb.0,
                    palette.card_rgb.1,
                    palette.card_rgb.2,
                    155,
                ))
                .corner_radius(CornerRadius::same(10))
                .stroke(Stroke::new(
                    1.0_f32,
                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 85),
                ))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        icons::paint_provider_emblem(ui, provider, 22.0, accent);
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new(format!(
                                    "Connect {}",
                                    provider.display_name()
                                ))
                                .size(13.0)
                                .strong()
                                .color(palette.text_primary),
                            );
                            ui.label(
                                egui::RichText::new("Local-only credentials · never sent to third parties")
                                    .size(9.5)
                                    .color(palette.text_muted),
                            );
                        });
                    });
                });
            icons::paint_top_specular_sheen(ui.painter(), hero.response.rect, 10.0, 26);
            ui.add_space(8.0);
            if let Some((is_err, msg)) = &app.auth_form.status_banner {
                let (fill, col) = if *is_err {
                    (
                        Color32::from_rgba_unmultiplied(127, 29, 29, 190),
                        Color32::from_rgb(254, 202, 202),
                    )
                } else {
                    (
                        Color32::from_rgba_unmultiplied(14, 116, 144, 170),
                        Color32::from_rgb(207, 250, 254),
                    )
                };
                egui::Frame::NONE
                    .fill(fill)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(msg).size(11.0).color(col));
                    });
                ui.add_space(8.0);
            }

            match provider {
                ProviderId::Antigravity => render_antigravity_auth(app, ui, accent),
                ProviderId::Claude => render_claude_auth(app, ui, accent),
                ProviderId::ChatGpt => render_chatgpt_auth(app, ui, accent),
            }
            });
    });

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
            }
            if provider != ProviderId::Antigravity {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Clear saved token").clicked() {
                        let _ = app
                            .poller_tx
                            .send(PollerCommand::ClearCredentials(provider));
                        app.auth_form.status_banner = Some((
                            false,
                            format!("Cleared app-saved {} credentials.", provider.display_name()),
                        ));
                    }
                });
            }
        });
    });
}

fn render_antigravity_auth(app: &mut UsageMonitorApp, ui: &mut egui::Ui, accent: Color32) {
    let found_bin = agy_auth::find_agy_binary(app.config.providers.agy_binary_path.as_deref());

    ui.label(
        egui::RichText::new(
            "Antigravity usage limits are fetched via the official `agy` CLI (`agy usage --json`), \
             which uses your signed-in Google account session.",
        )
        .size(11.5)
        .color(Color32::from_rgb(203, 213, 225)),
    );
    ui.add_space(8.0);

    match found_bin {
        Some(path) => {
            ui.label(
                egui::RichText::new(format!("Detected CLI: {}", path.display()))
                    .size(10.5)
                    .color(Color32::from_rgb(52, 211, 153)),
            );
            ui.add_space(8.0);

            let btn = egui::Button::new(
                egui::RichText::new("Sign in with Google via Browser (`agy login`)")
                    .size(12.0)
                    .strong()
                    .color(Color32::from_rgb(15, 23, 42)),
            )
            .fill(accent)
            .corner_radius(CornerRadius::same(7));

            if ui.add(btn).clicked() {
                let _ = app.poller_tx.send(PollerCommand::StartAntigravityLogin);
            }
        }
        None => {
            ui.label(
                egui::RichText::new("`agy` CLI was not found on your PATH.")
                    .size(11.5)
                    .color(Color32::from_rgb(251, 191, 36)),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(
                    "Install the Antigravity CLI, sign in with `agy login`, or set the binary path in Settings.",
                )
                .size(11.0)
                .color(Color32::from_rgb(148, 163, 184)),
            );
            ui.add_space(8.0);
            if ui.button("Open Antigravity Docs in Browser").clicked() {
                let _ = crate::auth::open_browser("https://antigravity.google/docs/getting-started");
            }
        }
    }
}

fn render_claude_auth(app: &mut UsageMonitorApp, ui: &mut egui::Ui, accent: Color32) {
    ui.label(
        egui::RichText::new(
            "Automatically uses your Claude Code CLI session (~/.claude/.credentials.json) if present. \
             Otherwise, sign in directly through Claude's OAuth PKCE flow in your browser:",
        )
        .size(11.5)
        .color(Color32::from_rgb(203, 213, 225)),
    );
    ui.add_space(8.0);

    let btn = egui::Button::new(
        egui::RichText::new("1. Open Claude OAuth Login in Browser")
            .size(12.0)
            .strong()
            .color(Color32::from_rgb(15, 23, 42)),
    )
    .fill(accent)
    .corner_radius(CornerRadius::same(7));

    if ui.add(btn).clicked() {
        match claude_auth::begin_browser_oauth() {
            Ok(pending) => {
                app.auth_form.claude_pending = Some(pending);
                app.auth_form.status_banner = Some((
                    false,
                    "Browser opened! After approving, copy the `code#state` value shown on screen and paste it below."
                        .to_string(),
                ));
            }
            Err(err) => {
                app.auth_form.status_banner = Some((true, err.to_string()));
            }
        }
    }

    if let Some(pending) = app.auth_form.claude_pending.clone() {
        ui.add_space(10.0);
        ui.label(
            egui::RichText::new("2. Paste the authorization code (`code#state`) from your browser:")
                .size(11.0)
                .color(Color32::from_rgb(226, 232, 240)),
        );
        ui.add_space(4.0);
        ui.add(
            egui::TextEdit::singleline(&mut app.auth_form.claude_code_input)
                .hint_text("Paste code#state here…")
                .desired_width(ui.available_width()),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Complete Claude Sign-In").clicked() {
                let code = app.auth_form.claude_code_input.trim().to_string();
                let _ = app
                    .poller_tx
                    .send(PollerCommand::CompleteClaudeOAuth { pending: pending.clone(), code });
                app.auth_form.status_banner =
                    Some((false, "Exchanging authorization code with Anthropic…".to_string()));
            }
            if ui.small_button("Re-open URL").clicked() {
                let _ = crate::auth::open_browser(&pending.authorize_url);
            }
        });
    }

    render_manual_token_fallback(app, ui, ProviderId::Claude);
}

fn render_chatgpt_auth(app: &mut UsageMonitorApp, ui: &mut egui::Ui, accent: Color32) {
    ui.label(
        egui::RichText::new(
            "Automatically uses your OpenAI Codex CLI session (~/.codex/auth.json) if present. \
             Otherwise, click below to sign in with ChatGPT in your browser (uses an automatic local callback on localhost:1455):",
        )
        .size(11.5)
        .color(Color32::from_rgb(203, 213, 225)),
    );
    ui.add_space(8.0);

    let btn = egui::Button::new(
        egui::RichText::new("Sign in with ChatGPT (Browser OAuth)")
            .size(12.0)
            .strong()
            .color(Color32::from_rgb(15, 23, 42)),
    )
    .fill(accent)
    .corner_radius(CornerRadius::same(7));

    if ui.add(btn).clicked() {
        let _ = app.poller_tx.send(PollerCommand::StartChatGptOAuth);
    }

    render_manual_token_fallback(app, ui, ProviderId::ChatGpt);
}

fn render_manual_token_fallback(
    app: &mut UsageMonitorApp,
    ui: &mut egui::Ui,
    provider: ProviderId,
) {
    ui.add_space(12.0);
    let label = if app.auth_form.show_manual_section {
        "▾ Manual OAuth Access Token"
    } else {
        "▸ Or paste an OAuth Access Token manually"
    };
    if ui.small_button(label).clicked() {
        app.auth_form.show_manual_section = !app.auth_form.show_manual_section;
    }

    if app.auth_form.show_manual_section {
        ui.add_space(4.0);
        ui.add(
            egui::TextEdit::singleline(&mut app.auth_form.manual_token_input)
                .password(true)
                .hint_text("Bearer access token")
                .desired_width(ui.available_width()),
        );
        if provider == ProviderId::ChatGpt {
            ui.add_space(4.0);
            ui.add(
                egui::TextEdit::singleline(&mut app.auth_form.manual_account_id_input)
                    .hint_text("ChatGPT-Account-Id (optional, auto-read from JWT)")
                    .desired_width(ui.available_width()),
            );
        }
        ui.add_space(6.0);
        if ui.button("Save Token").clicked() {
            let token = app.auth_form.manual_token_input.trim().to_string();
            let account_id = if provider == ProviderId::ChatGpt {
                let s = app.auth_form.manual_account_id_input.trim().to_string();
                if s.is_empty() {
                    None
                } else {
                    Some(s)
                }
            } else {
                None
            };
            let _ = app.poller_tx.send(PollerCommand::SaveManualToken {
                provider,
                token,
                account_id,
            });
            app.auth_form.manual_token_input.clear();
        }
    }
}
