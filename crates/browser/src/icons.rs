//! Line icons drawn as shapes, so they do not depend on any font having a glyph.

use eframe::egui::{self, Color32, Pos2, Rect, Response, Sense, Shape, Stroke, pos2, vec2};

#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    Back,
    Forward,
    Reload,
    Stop,
    Plus,
    Close,
    Star,
    StarFilled,
    Search,
    Lock,
    Warning,
    Settings,
}

/// Draw `icon` centred in `rect`, on a 16 by 16 grid.
pub fn paint(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let origin = rect.center() - vec2(8.0, 8.0);
    let p = |x: f32, y: f32| pos2(origin.x + x, origin.y + y);
    let stroke = Stroke::new(1.5, color);
    let line = |points: &[(f32, f32)]| {
        painter.add(Shape::line(points.iter().map(|&(x, y)| p(x, y)).collect(), stroke));
    };
    let arc = |cx: f32, cy: f32, r: f32, from: f32, to: f32| {
        let points: Vec<Pos2> = (0..=24)
            .map(|i| {
                let a = (from + (to - from) * i as f32 / 24.0).to_radians();
                p(cx + r * a.cos(), cy + r * a.sin())
            })
            .collect();
        painter.add(Shape::line(points, stroke));
    };
    match icon {
        Icon::Back => {
            line(&[(13.0, 8.0), (3.0, 8.0)]);
            line(&[(7.5, 3.5), (3.0, 8.0), (7.5, 12.5)]);
        }
        Icon::Forward => {
            line(&[(3.0, 8.0), (13.0, 8.0)]);
            line(&[(8.5, 3.5), (13.0, 8.0), (8.5, 12.5)]);
        }
        Icon::Reload => {
            arc(8.0, 8.0, 5.0, 20.0, 320.0);
            line(&[(12.2, 1.8), (12.0, 5.0), (8.8, 5.0)]);
        }
        Icon::Stop | Icon::Close => {
            let m = if icon == Icon::Close { 5.0 } else { 4.0 };
            line(&[(m, m), (16.0 - m, 16.0 - m)]);
            line(&[(16.0 - m, m), (m, 16.0 - m)]);
        }
        Icon::Plus => {
            line(&[(8.0, 3.5), (8.0, 12.5)]);
            line(&[(3.5, 8.0), (12.5, 8.0)]);
        }
        Icon::Star | Icon::StarFilled => {
            let points: Vec<Pos2> = (0..10)
                .map(|i| {
                    let a = (-90.0 + 36.0 * i as f32).to_radians();
                    let r = if i % 2 == 0 { 6.5 } else { 2.9 };
                    p(8.0 + r * a.cos(), 8.6 + r * a.sin())
                })
                .collect();
            if icon == Icon::StarFilled {
                // A star is not convex: fill it as triangles from the centre.
                for i in 0..10 {
                    painter.add(Shape::convex_polygon(vec![p(8.0, 8.6), points[i], points[(i + 1) % 10]], color, Stroke::NONE));
                }
            }
            painter.add(Shape::closed_line(points, stroke));
        }
        Icon::Search => {
            arc(7.0, 7.0, 4.2, 0.0, 360.0);
            line(&[(10.2, 10.2), (13.5, 13.5)]);
        }
        Icon::Lock => {
            line(&[(4.0, 7.5), (12.0, 7.5), (12.0, 13.5), (4.0, 13.5), (4.0, 7.5)]);
            arc(8.0, 5.5, 2.7, 180.0, 360.0);
            line(&[(5.3, 5.5), (5.3, 7.5)]);
            line(&[(10.7, 5.5), (10.7, 7.5)]);
        }
        Icon::Warning => {
            line(&[(8.0, 2.5), (14.0, 13.0), (2.0, 13.0), (8.0, 2.5)]);
            line(&[(8.0, 6.5), (8.0, 9.5)]);
            line(&[(8.0, 11.0), (8.0, 11.6)]);
        }
        Icon::Settings => {
            arc(8.0, 8.0, 2.2, 0.0, 360.0);
            arc(8.0, 8.0, 4.8, 0.0, 360.0);
            for i in 0..8 {
                let (s, c) = (i as f32 * 45.0).to_radians().sin_cos();
                line(&[(8.0 + c * 4.8, 8.0 + s * 4.8), (8.0 + c * 6.8, 8.0 + s * 6.8)]);
            }
        }
    }
}

/// A square button showing `icon`, with a soft highlight under the pointer.
pub fn button(ui: &mut egui::Ui, icon: Icon, size: f32, enabled: bool, tip: &str) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(vec2(size, size), sense);
    let visuals = ui.visuals();
    let color = if enabled { visuals.text_color() } else { visuals.weak_text_color().gamma_multiply(0.5) };
    if enabled && response.hovered() {
        let fill = if response.is_pointer_button_down_on() { visuals.widgets.active.bg_fill } else { visuals.widgets.hovered.bg_fill };
        ui.painter().rect_filled(rect, 6.0, fill);
    }
    paint(ui.painter(), rect, icon, color);
    let response = response.on_hover_text(tip);
    if enabled { response.on_hover_cursor(egui::CursorIcon::PointingHand) } else { response }
}
