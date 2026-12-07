//! The OXOPOHA cat: a line drawing in a circle, drawn as vectors so it is
//! sharp at any size. Its points are in an 80 × 80 box.

use egui::epaint::{CubicBezierShape, PathStroke, QuadraticBezierShape};
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke};

/// Draw the cat into `rect` (a square) in `color`.
pub fn draw(painter: &Painter, rect: Rect, color: Color32) {
    let scale = rect.width() / 80.0;
    let at = |x: f32, y: f32| rect.min + egui::vec2(x, y) * scale;
    let stroke = |width: f32| Stroke::new(width * scale, color);

    // The circle round it.
    painter.circle_stroke(at(40.0, 40.0), 36.5 * scale, stroke(3.8));

    // Head and ears: one line of straight parts and gentle curves.
    let mut head = vec![at(15.8, 37.1)];
    quadratic(&mut head, at(16.2, 34.3), at(17.8, 32.0));
    head.push(at(16.9, 20.1));
    quadratic(&mut head, at(16.8, 18.9), at(18.0, 19.6));
    head.push(at(29.3, 26.6));
    quadratic(&mut head, at(40.2, 23.5), at(50.8, 26.6));
    head.push(at(62.1, 19.6));
    quadratic(&mut head, at(63.3, 18.8), at(63.1, 20.3));
    head.push(at(62.1, 32.0));
    quadratic(&mut head, at(63.8, 34.2), at(64.1, 36.5));
    painter.add(Shape::line(head, PathStroke::new(2.6 * scale, color)));

    // The eyes, half closed, and the nose: filled.
    let mut left = vec![at(18.6, 39.6)];
    cubic(&mut left, at(23.5, 35.6), at(30.2, 36.5), at(33.3, 42.1));
    cubic(&mut left, at(28.2, 40.0), at(23.4, 39.5), at(19.1, 40.1));
    painter.add(Shape::convex_polygon(left, color, Stroke::NONE));
    let mut right = vec![at(46.8, 41.7)];
    cubic(&mut right, at(50.4, 36.2), at(56.5, 34.9), at(61.3, 38.0));
    quadratic(&mut right, at(62.1, 38.6), at(61.1, 38.7));
    cubic(&mut right, at(55.8, 38.6), at(51.7, 39.7), at(46.8, 41.7));
    painter.add(Shape::convex_polygon(right, color, Stroke::NONE));
    let mut nose = vec![at(36.4, 46.0)];
    quadratic(&mut nose, at(40.1, 44.4), at(43.6, 45.8));
    quadratic(&mut nose, at(44.6, 46.3), at(43.8, 47.5));
    nose.push(at(41.2, 50.0));
    quadratic(&mut nose, at(40.2, 51.0), at(39.1, 50.0));
    nose.push(at(36.3, 47.6));
    quadratic(&mut nose, at(35.2, 46.4), at(36.4, 46.0));
    painter.add(Shape::convex_polygon(nose, color, Stroke::NONE));

    // The mouth.
    painter.line_segment([at(40.1, 49.6), at(40.1, 52.4)], stroke(2.55));
    let mut mouth = vec![at(25.8, 51.6)];
    cubic(&mut mouth, at(29.1, 56.1), at(35.6, 57.0), at(40.1, 52.4));
    cubic(&mut mouth, at(44.1, 56.1), at(50.9, 55.6), at(54.5, 50.3));
    painter.add(Shape::line(mouth, PathStroke::new(2.55 * scale, color)));

    // The whiskers.
    for (from, to) in [((20.9, 46.9), (13.5, 45.3)), ((21.0, 50.0), (14.9, 51.2)), ((59.0, 45.9), (66.0, 43.7)), ((59.6, 49.0), (65.4, 49.6))] {
        painter.line_segment([at(from.0, from.1), at(to.0, to.1)], stroke(1.65));
    }
}

/// Add a quadratic curve from the last point through `control` to `end`.
fn quadratic(points: &mut Vec<Pos2>, control: Pos2, end: Pos2) {
    let start = *points.last().unwrap_or(&control);
    let curve = QuadraticBezierShape::from_points_stroke([start, control, end], false, Color32::TRANSPARENT, Stroke::NONE);
    points.extend(curve.flatten(Some(0.1)).into_iter().skip(1));
}

/// Add a cubic curve from the last point to `end`.
fn cubic(points: &mut Vec<Pos2>, first: Pos2, second: Pos2, end: Pos2) {
    let start = *points.last().unwrap_or(&first);
    let curve = CubicBezierShape::from_points_stroke([start, first, second, end], false, Color32::TRANSPARENT, Stroke::NONE);
    points.extend(curve.flatten(Some(0.1)).into_iter().skip(1));
}

