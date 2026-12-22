use crate::models::ProviderId;
use egui::{pos2, vec2, Color32, CornerRadius, Pos2, Rect, Response, Sense, Stroke, Ui};
use std::f32::consts::TAU;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderIcon {
    Refresh { spinning: bool },
    Pin,
    Compact { is_compact: bool },
    Settings,
    Minimize,
}

/// Draw a sleek vector icon button for the overlay title bar.
pub fn header_icon_button(
    ui: &mut Ui,
    icon: HeaderIcon,
    active: bool,
    tooltip: &str,
) -> Response {
    let size = vec2(22.0, 20.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let hovered = resp.hovered();

    let (bg, fg, border) = if active {
        (
            Color32::from_rgba_unmultiplied(56, 189, 248, if hovered { 75 } else { 52 }),
            Color32::from_rgb(125, 211, 252),
            Color32::from_rgba_unmultiplied(56, 189, 248, 120),
        )
    } else if hovered {
        (
            Color32::from_rgba_unmultiplied(148, 163, 184, 48),
            Color32::from_rgb(241, 245, 249),
            Color32::from_rgba_unmultiplied(148, 163, 184, 75),
        )
    } else {
        (
            Color32::from_rgba_unmultiplied(148, 163, 184, 18),
            Color32::from_rgb(186, 198, 216),
            Color32::TRANSPARENT,
        )
    };

    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(6),
        bg,
        Stroke::new(0.8_f32, border),
        egui::StrokeKind::Inside,
    );

    let c = rect.center();
    let stroke = Stroke::new(1.35_f32, fg);

    match icon {
        HeaderIcon::Refresh { spinning } => {
            let phase = if spinning {
                (ui.ctx().input(|i| i.time) as f32 * 4.5) % TAU
            } else {
                0.0
            };
            draw_arc(painter, c, 4.4, phase + 0.35, phase + TAU - 0.65, 14, stroke);
            // Small arrowhead at the leading tip of the arc
            let tip_angle = phase + TAU - 0.65;
            let tip = pos2(c.x + 4.4 * tip_angle.cos(), c.y + 4.4 * tip_angle.sin());
            let back1 = tip_angle - 2.3;
            let back2 = tip_angle - 0.85;
            painter.line_segment(
                [tip, pos2(tip.x + 2.7 * back1.cos(), tip.y + 2.7 * back1.sin())],
                stroke,
            );
            painter.line_segment(
                [tip, pos2(tip.x + 2.7 * back2.cos(), tip.y + 2.7 * back2.sin())],
                stroke,
            );
        }
        HeaderIcon::Pin => {
            // Minimalist vertical pushpin
            painter.line_segment([pos2(c.x - 3.2, c.y - 4.0), pos2(c.x + 3.2, c.y - 4.0)], stroke);
            painter.line_segment([pos2(c.x - 2.0, c.y - 4.0), pos2(c.x - 2.6, c.y + 0.5)], stroke);
            painter.line_segment([pos2(c.x + 2.0, c.y - 4.0), pos2(c.x + 2.6, c.y + 0.5)], stroke);
            painter.line_segment([pos2(c.x - 3.8, c.y + 0.5), pos2(c.x + 3.8, c.y + 0.5)], stroke);
            painter.line_segment([pos2(c.x, c.y + 0.5), pos2(c.x, c.y + 4.8)], stroke);
        }
        HeaderIcon::Compact { is_compact } => {
            if is_compact {
                // Expand icon: outward corners
                let box_r = Rect::from_center_size(c, vec2(9.0, 8.0));
                painter.rect_stroke(box_r, CornerRadius::same(2), stroke, egui::StrokeKind::Middle);
                painter.line_segment(
                    [pos2(c.x - 2.0, c.y), pos2(c.x + 2.0, c.y)],
                    Stroke::new(1.2_f32, fg),
                );
                painter.line_segment(
                    [pos2(c.x, c.y - 2.0), pos2(c.x, c.y + 2.0)],
                    Stroke::new(1.2_f32, fg),
                );
            } else {
                // Compact icon: stacked slim bars
                painter.line_segment([pos2(c.x - 4.5, c.y - 3.0), pos2(c.x + 4.5, c.y - 3.0)], stroke);
                painter.line_segment([pos2(c.x - 4.5, c.y), pos2(c.x + 4.5, c.y)], stroke);
                painter.line_segment([pos2(c.x - 4.5, c.y + 3.0), pos2(c.x + 4.5, c.y + 3.0)], stroke);
            }
        }
        HeaderIcon::Settings => {
            // Minimalist 3-slider settings glyph (renders ultra crisp at small sizes)
            for &(dy, knob_x) in &[(-3.2_f32, -1.6_f32), (0.0, 2.0), (3.2, -0.5)] {
                painter.line_segment(
                    [pos2(c.x - 4.5, c.y + dy), pos2(c.x + 4.5, c.y + dy)],
                    Stroke::new(1.1_f32, fg),
                );
                painter.circle_filled(pos2(c.x + knob_x, c.y + dy), 1.6, fg);
            }
        }
        HeaderIcon::Minimize => {
            painter.line_segment(
                [pos2(c.x - 4.0, c.y + 1.5), pos2(c.x + 4.0, c.y + 1.5)],
                Stroke::new(1.5_f32, fg),
            );
        }
    }

    resp.on_hover_text(tooltip)
}

/// Paint a distinctive, crisp vector emblem badge for each AI subscription provider.
pub fn paint_provider_emblem(ui: &mut Ui, provider: ProviderId, size: f32, accent: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let painter = ui.painter();
    let c = rect.center();
    let r = size * 0.5;

    // Soft ambient radial glow + tinted circular backdrop with subtle luminous rim
    painter.circle_filled(
        c,
        r * 1.42,
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 16),
    );
    painter.circle_filled(
        c,
        r,
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 40),
    );
    painter.circle_stroke(
        c,
        r - 0.4,
        Stroke::new(
            0.9_f32,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 120),
        ),
    );

    let s = size * 0.30;
    match provider {
        ProviderId::Antigravity => {
            // Crisp 4-point sparkle rendered as one single 8-vertex GPU mesh (zero convex_polygon Vecs)
            let rx = s * 0.38;
            let ry = s * 1.18;
            let mut mesh = egui::Mesh::default();
            mesh.vertices.reserve(8);
            mesh.indices.reserve(12);
            let coords = [
                pos2(c.x, c.y - ry),
                pos2(c.x + rx, c.y),
                pos2(c.x, c.y + ry),
                pos2(c.x - rx, c.y),
                pos2(c.x - ry, c.y),
                pos2(c.x, c.y - rx),
                pos2(c.x + ry, c.y),
                pos2(c.x, c.y + rx),
            ];
            for pos in coords {
                mesh.vertices.push(egui::epaint::Vertex {
                    pos,
                    uv: egui::epaint::WHITE_UV,
                    color: accent,
                });
            }
            mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7]);
            painter.add(egui::Shape::mesh(mesh));
        }
        ProviderId::Claude => {
            // Symmetrical 8-spoke starburst (Claude motif)
            let spoke_stroke = Stroke::new((size * 0.085).max(1.1), accent);
            for i in 0..8 {
                let angle = (i as f32) * (TAU / 8.0) + 0.2;
                let len = if i % 2 == 0 { s * 1.05 } else { s * 0.78 };
                let p0 = pos2(c.x + 0.8 * angle.cos(), c.y + 0.8 * angle.sin());
                let p1 = pos2(c.x + len * angle.cos(), c.y + len * angle.sin());
                painter.line_segment([p0, p1], spoke_stroke);
            }
            painter.circle_filled(c, (size * 0.08).max(1.1), accent);
        }
        ProviderId::ChatGpt => {
            // Geometric 6-vertex hexagon ring with inner aperture (OpenAI motif)
            let hex_stroke = Stroke::new((size * 0.085).max(1.15), accent);
            let outer = s * 1.05;
            let mut prev = None;
            let mut first = None;
            for i in 0..6 {
                let a = (i as f32) * (TAU / 6.0) - TAU / 12.0;
                let pt = pos2(c.x + outer * a.cos(), c.y + outer * a.sin());
                if first.is_none() {
                    first = Some(pt);
                }
                if let Some(p0) = prev {
                    painter.line_segment([p0, pt], hex_stroke);
                }
                prev = Some(pt);
            }
            if let (Some(p0), Some(p1)) = (prev, first) {
                painter.line_segment([p0, p1], hex_stroke);
            }
            painter.circle_stroke(c, s * 0.42, Stroke::new(1.0_f32, accent));
        }
    }
}

/// Paint a crisp 1px top specular highlight strictly inside the flat segment of a rounded glass card.
pub fn paint_top_specular_sheen(painter: &egui::Painter, rect: Rect, corner_radius: f32, alpha: u8) {
    paint_tinted_specular_sheen(painter, rect, corner_radius, Color32::WHITE, alpha);
}

/// Paint a crisp 1px top specular highlight subtly tinted toward a provider accent color.
pub fn paint_tinted_specular_sheen(
    painter: &egui::Painter,
    rect: Rect,
    corner_radius: f32,
    tint: Color32,
    alpha: u8,
) {
    let inset = corner_radius + 1.5;
    if rect.width() <= inset * 2.0 + 4.0 {
        return;
    }
    let mix = |c: u8| ((255u16 * 2 + c as u16) / 3) as u8;
    let sheen_col = Color32::from_rgba_unmultiplied(mix(tint.r()), mix(tint.g()), mix(tint.b()), alpha);
    painter.line_segment(
        [
            pos2(rect.left() + inset, rect.top() + 1.2),
            pos2(rect.right() - inset, rect.top() + 1.2),
        ],
        Stroke::new(1.0_f32, sheen_col),
    );
}

/// Draw a tiny vector chevron (`▾` when expanded, `▸` when collapsed) for collapsible provider cards.
pub fn paint_chevron(ui: &mut Ui, collapsed: bool, color: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(10.0, 12.0), Sense::click());
    let c = rect.center();
    let fg = if resp.hovered() {
        Color32::from_rgb(241, 245, 249)
    } else {
        color
    };
    let stroke = Stroke::new(1.3_f32, fg);
    let painter = ui.painter();
    if collapsed {
        painter.line_segment([pos2(c.x - 1.5, c.y - 3.0), pos2(c.x + 2.0, c.y)], stroke);
        painter.line_segment([pos2(c.x + 2.0, c.y), pos2(c.x - 1.5, c.y + 3.0)], stroke);
    } else {
        painter.line_segment([pos2(c.x - 3.0, c.y - 1.5), pos2(c.x, c.y + 2.0)], stroke);
        painter.line_segment([pos2(c.x, c.y + 2.0), pos2(c.x + 3.0, c.y - 1.5)], stroke);
    }
    resp
}

/// Draw a tiny crisp vector refresh button for an individual provider card header.
pub fn card_refresh_button(ui: &mut Ui, tooltip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(18.0, 17.0), Sense::click());
    let hovered = resp.hovered();
    let bg = if hovered {
        Color32::from_rgba_unmultiplied(148, 163, 184, 52)
    } else {
        Color32::from_rgba_unmultiplied(148, 163, 184, 20)
    };
    let fg = if hovered {
        Color32::from_rgb(241, 245, 249)
    } else {
        Color32::from_rgb(160, 174, 192)
    };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(5), bg);

    let c = rect.center();
    let stroke = Stroke::new(1.15_f32, fg);
    draw_arc(painter, c, 3.6, 0.4, TAU - 0.65, 12, stroke);
    let tip_angle = TAU - 0.65;
    let tip = pos2(c.x + 3.6 * tip_angle.cos(), c.y + 3.6 * tip_angle.sin());
    let back1 = tip_angle - 2.3;
    let back2 = tip_angle - 0.85;
    painter.line_segment(
        [tip, pos2(tip.x + 2.2 * back1.cos(), tip.y + 2.2 * back1.sin())],
        stroke,
    );
    painter.line_segment(
        [tip, pos2(tip.x + 2.2 * back2.cos(), tip.y + 2.2 * back2.sin())],
        stroke,
    );

    resp.on_hover_text(tooltip)
}

fn draw_arc(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    start_angle: f32,
    end_angle: f32,
    steps: usize,
    stroke: Stroke,
) {
    let mut prev: Option<Pos2> = None;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let a = start_angle + (end_angle - start_angle) * t;
        let pt = pos2(center.x + radius * a.cos(), center.y + radius * a.sin());
        if let Some(p0) = prev {
            painter.line_segment([p0, pt], stroke);
        }
        prev = Some(pt);
    }
}
