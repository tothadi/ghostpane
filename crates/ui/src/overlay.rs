//! What the agent does, drawn over the page in the window (never into the page): its pointer, a
//! ripple where it clicks, and a box around the element it aims at. Drawn with egui, in CSS pixels
//! (egui points), which map 1:1 onto the page because the tab's viewport follows the window.

use egui::epaint::{Mesh, PathShape, PathStroke};
use egui::{Color32, CornerRadius, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};
use ghostpane_core::AgentMarks;
use std::time::Instant;

/// The logo's green.
const ACCENT: Color32 = Color32::from_rgb(0x10, 0xb9, 0x81);
/// A click ripple grows and fades over this many seconds.
const RIPPLE: f32 = 0.6;
/// The target box stays, then fades out until this age (seconds).
const TARGET_HOLD: f32 = 1.4;
const TARGET_END: f32 = 2.0;

/// Shapes for the marks, and whether they are still animating (the window keeps redrawing then).
pub fn shapes(marks: &AgentMarks, now: Instant) -> (Vec<Shape>, bool) {
    let mut shapes = Vec::new();
    let mut animating = false;
    if let Some((at, [x, y, w, h])) = marks.target {
        let age = now.duration_since(at).as_secs_f32();
        if age < TARGET_END {
            animating = true;
            let alpha = if age < TARGET_HOLD { 1.0 } else { 1.0 - (age - TARGET_HOLD) / (TARGET_END - TARGET_HOLD) };
            let rect = Rect::from_min_size(pos2(x, y), vec2(w, h)).expand(3.0);
            shapes.push(Shape::rect_filled(rect, CornerRadius::same(6), ACCENT.gamma_multiply(0.10 * alpha)));
            shapes.push(Shape::rect_stroke(
                rect,
                CornerRadius::same(6),
                Stroke::new(2.0, ACCENT.gamma_multiply(alpha)),
                StrokeKind::Outside,
            ));
        }
    }
    for &(at, x, y) in &marks.clicks {
        let t = now.duration_since(at).as_secs_f32() / RIPPLE;
        if t < 1.0 {
            animating = true;
            let eased = 1.0 - (1.0 - t).powi(3);
            let center = pos2(x as f32, y as f32);
            shapes.push(Shape::circle_stroke(
                center,
                6.0 + 20.0 * eased,
                Stroke::new(2.5, ACCENT.gamma_multiply(1.0 - t)),
            ));
            shapes.push(Shape::circle_filled(center, 4.0, ACCENT.gamma_multiply(1.0 - t)));
        }
    }
    if let Some((x, y)) = marks.pointer {
        shapes.extend(pointer(pos2(x as f32, y as f32)));
    }
    (shapes, animating)
}

/// An arrow pointer with its tip at `tip`: green, with a white outline and a soft shadow, so it reads
/// on light and dark pages and is not mistaken for the user's own cursor.
fn pointer(tip: Pos2) -> Vec<Shape> {
    const OUTLINE: [(f32, f32); 7] =
        [(0.0, 0.0), (0.0, 16.0), (4.3, 12.3), (7.4, 19.2), (10.2, 18.0), (7.2, 11.3), (11.5, 11.5)];
    // The arrow is concave (notch at the tail); five triangles cover it.
    const TRIANGLES: [(u32, u32, u32); 5] = [(0, 1, 2), (0, 2, 5), (0, 5, 6), (2, 3, 4), (2, 4, 5)];
    let at = |dx: f32, dy: f32| OUTLINE.iter().map(|(x, y)| pos2(tip.x + x + dx, tip.y + y + dy)).collect::<Vec<_>>();
    let mut mesh = Mesh::default();
    for p in at(0.0, 0.0) {
        mesh.colored_vertex(p, ACCENT);
    }
    for (a, b, c) in TRIANGLES {
        mesh.add_triangle(a, b, c);
    }
    vec![
        Shape::Path(PathShape::closed_line(at(0.8, 1.2), PathStroke::new(3.0, Color32::from_black_alpha(70)))),
        Shape::mesh(mesh),
        Shape::Path(PathShape::closed_line(at(0.0, 0.0), PathStroke::new(1.4, Color32::WHITE))),
    ]
}

/// Frames around the regions where a pair's pages differed (CSS pixels).
pub fn regions(regions: &[[u32; 4]]) -> Vec<Shape> {
    const DIFFERS: Color32 = Color32::from_rgb(0xe1, 0x1d, 0x48);
    regions
        .iter()
        .map(|&[x, y, w, h]| {
            let rect = Rect::from_min_size(pos2(x as f32, y as f32), vec2(w as f32, h as f32)).expand(2.0);
            Shape::rect_stroke(rect, CornerRadius::same(3), Stroke::new(2.0, DIFFERS), StrokeKind::Outside)
        })
        .collect()
}
