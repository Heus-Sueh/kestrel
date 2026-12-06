//! Crisp geometric vector icons painted directly via `egui::Painter`.
//!
//! Avoids missing-glyph tofu boxes (`▯`) across platforms and stays razor-sharp
//! at every DPI and UI font-scale factor.

use egui::{Atom, Color32, CornerRadius, Painter, Pos2, Rect, Stroke, StrokeKind, Vec2, pos2};

/// Semantic icon set for Kestrel's native desktop shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    NewChat,
    TemporaryChat,
    Search,
    Models,
    Providers,
    Settings,
    SidebarToggle,
    Sliders,
    SendArrow,
    StopSquare,
    ChevronLeft,
    ChevronRight,
    ChevronUpDown,
    Edit,
    Trash,
    Close,
}

/// Returns an [`egui::Atom`] that paints `icon` at `size` logical points using `color`.
#[must_use]
pub fn icon_atom(icon: Icon, size: f32, color: Color32) -> Atom<'static> {
    Atom::paint(Vec2::splat(size), move |ui, args| {
        paint_icon(ui.painter(), args.rect, icon, color);
    })
}

/// Paints `icon` centered inside `rect` with clean `1.4 px`-scaled stroke geometry.
pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let sw = (s * 0.105).clamp(1.15, 2.0);
    let stroke = Stroke::new(sw, color);

    let pt = |nx: f32, ny: f32| pos2(c.x + nx * s, c.y + ny * s);

    match icon {
        Icon::NewChat => {
            // Rounded speech bubble outline with a small "+" inside.
            let bubble = Rect::from_center_size(c, Vec2::splat(s * 0.78));
            painter.rect_stroke(bubble, CornerRadius::same(4), stroke, StrokeKind::Inside);
            let arm = s * 0.16;
            painter.line_segment([pos2(c.x - arm, c.y), pos2(c.x + arm, c.y)], stroke);
            painter.line_segment([pos2(c.x, c.y - arm), pos2(c.x, c.y + arm)], stroke);
        }
        Icon::TemporaryChat => {
            // Subtle dashed circle + small clock hands denoting an ephemeral session.
            let r = s * 0.36;
            let segments = 8;
            for i in 0..segments {
                let a0 = (i as f32) * std::f32::consts::TAU / (segments as f32);
                let a1 = a0 + std::f32::consts::TAU / (segments as f32) * 0.55;
                let p0 = pos2(c.x + r * a0.cos(), c.y + r * a0.sin());
                let p1 = pos2(c.x + r * a1.cos(), c.y + r * a1.sin());
                painter.line_segment([p0, p1], stroke);
            }
            painter.line_segment([c, pt(0.0, -0.17)], stroke);
            painter.line_segment([c, pt(0.14, 0.06)], stroke);
        }
        Icon::Search => {
            let lens_c = pt(-0.08, -0.08);
            let r = s * 0.27;
            painter.circle_stroke(lens_c, r, stroke);
            let dir = Vec2::splat(std::f32::consts::FRAC_1_SQRT_2);
            let start = lens_c + dir * r;
            let end = pt(0.36, 0.36);
            painter.line_segment([start, end], stroke);
        }
        Icon::Models => {
            // Clean 2x2 rounded grid (Models Hub).
            let cell = s * 0.31;
            let off = s * 0.20;
            for (dx, dy) in [(-off, -off), (off, -off), (-off, off), (off, off)] {
                let r = Rect::from_center_size(pos2(c.x + dx, c.y + dy), Vec2::splat(cell));
                painter.rect_stroke(r, CornerRadius::same(2), stroke, StrokeKind::Inside);
            }
        }
        Icon::Providers => {
            // Two connected endpoints (local + remote providers).
            let r = s * 0.14;
            let left = pt(-0.24, 0.0);
            let right = pt(0.24, 0.0);
            painter.circle_stroke(left, r, stroke);
            painter.circle_stroke(right, r, stroke);
            painter.line_segment(
                [pos2(left.x + r, left.y), pos2(right.x - r, right.y)],
                stroke,
            );
        }
        Icon::Settings => {
            // Minimal geometric gear: outer ring, inner ring, 6 short cardinal/diagonal ticks.
            let r_outer = s * 0.28;
            let r_tip = s * 0.39;
            painter.circle_stroke(c, r_outer, stroke);
            painter.circle_filled(c, s * 0.08, color);
            for i in 0..6 {
                let angle = (i as f32) * std::f32::consts::TAU / 6.0;
                let p0 = pos2(c.x + r_outer * angle.cos(), c.y + r_outer * angle.sin());
                let p1 = pos2(c.x + r_tip * angle.cos(), c.y + r_tip * angle.sin());
                painter.line_segment([p0, p1], stroke);
            }
        }
        Icon::SidebarToggle => {
            let outer = Rect::from_center_size(c, Vec2::new(s * 0.80, s * 0.68));
            painter.rect_stroke(outer, CornerRadius::same(3), stroke, StrokeKind::Inside);
            let split_x = outer.left() + outer.width() * 0.34;
            painter.line_segment(
                [
                    pos2(split_x, outer.top() + 1.0),
                    pos2(split_x, outer.bottom() - 1.0),
                ],
                stroke,
            );
        }
        Icon::Sliders => {
            // Two horizontal tracks with circular knobs (Params).
            let y1 = c.y - s * 0.18;
            let y2 = c.y + s * 0.18;
            let x0 = c.x - s * 0.34;
            let x1 = c.x + s * 0.34;
            let k1 = c.x - s * 0.10;
            let k2 = c.x + s * 0.12;
            let kr = s * 0.095;
            painter.line_segment([pos2(x0, y1), pos2(k1 - kr, y1)], stroke);
            painter.line_segment([pos2(k1 + kr, y1), pos2(x1, y1)], stroke);
            painter.circle_stroke(pos2(k1, y1), kr, stroke);

            painter.line_segment([pos2(x0, y2), pos2(k2 - kr, y2)], stroke);
            painter.line_segment([pos2(k2 + kr, y2), pos2(x1, y2)], stroke);
            painter.circle_stroke(pos2(k2, y2), kr, stroke);
        }
        Icon::SendArrow => {
            let arrow_stroke = Stroke::new((sw * 1.15).clamp(1.5, 2.2), color);
            let top = pt(0.0, -0.30);
            let bottom = pt(0.0, 0.30);
            painter.line_segment([bottom, top], arrow_stroke);
            painter.line_segment([pt(-0.24, -0.06), top], arrow_stroke);
            painter.line_segment([pt(0.24, -0.06), top], arrow_stroke);
        }
        Icon::StopSquare => {
            let sq = Rect::from_center_size(c, Vec2::splat(s * 0.48));
            painter.rect_filled(sq, CornerRadius::same(2), color);
        }
        Icon::ChevronLeft => {
            let pts: [Pos2; 3] = [pt(0.14, -0.28), pt(-0.14, 0.0), pt(0.14, 0.28)];
            painter.line_segment([pts[0], pts[1]], stroke);
            painter.line_segment([pts[1], pts[2]], stroke);
        }
        Icon::ChevronRight => {
            let pts: [Pos2; 3] = [pt(-0.14, -0.28), pt(0.14, 0.0), pt(-0.14, 0.28)];
            painter.line_segment([pts[0], pts[1]], stroke);
            painter.line_segment([pts[1], pts[2]], stroke);
        }
        Icon::ChevronUpDown => {
            painter.line_segment([pt(-0.18, -0.10), pt(0.0, -0.28)], stroke);
            painter.line_segment([pt(0.18, -0.10), pt(0.0, -0.28)], stroke);
            painter.line_segment([pt(-0.18, 0.10), pt(0.0, 0.28)], stroke);
            painter.line_segment([pt(0.18, 0.10), pt(0.0, 0.28)], stroke);
        }
        Icon::Edit => {
            // Minimal angled pencil line + nib.
            painter.line_segment([pt(-0.28, 0.28), pt(0.24, -0.24)], stroke);
            painter.line_segment([pt(-0.30, 0.30), pt(-0.12, 0.26)], stroke);
            painter.line_segment([pt(0.10, -0.28), pt(0.28, -0.10)], stroke);
        }
        Icon::Trash => {
            // Lid + tapered bin outline.
            painter.line_segment([pt(-0.30, -0.22), pt(0.30, -0.22)], stroke);
            painter.line_segment([pt(-0.12, -0.32), pt(0.12, -0.32)], stroke);
            let body = Rect::from_min_max(pt(-0.22, -0.20), pt(0.22, 0.32));
            painter.rect_stroke(body, CornerRadius::same(2), stroke, StrokeKind::Inside);
        }
        Icon::Close => {
            painter.line_segment([pt(-0.24, -0.24), pt(0.24, 0.24)], stroke);
            painter.line_segment([pt(0.24, -0.24), pt(-0.24, 0.24)], stroke);
        }
    }
}
