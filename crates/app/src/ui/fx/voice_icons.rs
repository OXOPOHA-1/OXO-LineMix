//! The pictures of the voices. A few strokes each, drawn by the program
//! itself: the icon font of Windows has no ghosts and no gnomes.

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, vec2};
use linemix_engine::fx::VoiceChoice;

/// A movement of the pen in a square of 24 by 24.
enum Pen {
    /// Put down here.
    At(f32, f32),
    /// Straight to here.
    To(f32, f32),
    /// In a curve to the last of the three points, pulled by the first two.
    Curve([f32; 6]),
    /// Back to where it was put down.
    Close,
    /// A circle: its centre and radius.
    Ring(f32, f32, f32),
    /// A filled circle.
    Dot(f32, f32, f32),
}

use Pen::{At, Close, Curve, Dot, Ring, To};

/// The width of a stroke, in the same measure.
const STROKE: f32 = 1.6;
/// Straight pieces a curve is drawn with.
const PIECES: usize = 10;

fn picture(voice: VoiceChoice) -> &'static [Pen] {
    match voice {
        // A microphone.
        VoiceChoice::AsIs => &[
            At(12.0, 3.0),
            Curve([14.0, 3.0, 15.2, 4.4, 15.2, 6.2]),
            To(15.2, 11.3),
            Curve([15.2, 13.1, 14.0, 14.5, 12.0, 14.5]),
            Curve([10.0, 14.5, 8.8, 13.1, 8.8, 11.3]),
            To(8.8, 6.2),
            Curve([8.8, 4.4, 10.0, 3.0, 12.0, 3.0]),
            Close,
            At(5.6, 11.4),
            Curve([5.6, 15.4, 8.4, 17.7, 12.0, 17.7]),
            Curve([15.6, 17.7, 18.4, 15.4, 18.4, 11.4]),
            At(12.0, 17.7),
            To(12.0, 21.2),
        ],
        // Long hair and shoulders.
        VoiceChoice::Woman => &[
            At(6.0, 16.2),
            Curve([4.6, 8.6, 6.2, 2.6, 12.0, 2.6]),
            Curve([17.8, 2.6, 19.4, 8.6, 18.0, 16.2]),
            At(8.4, 9.2),
            Curve([8.4, 12.2, 9.8, 13.9, 12.0, 13.9]),
            Curve([14.2, 13.9, 15.6, 12.2, 15.6, 9.2]),
            At(8.4, 9.2),
            Curve([10.9, 9.2, 12.9, 8.1, 13.5, 6.3]),
            Curve([13.9, 7.8, 14.6, 8.9, 15.6, 9.2]),
            At(4.4, 21.4),
            Curve([4.9, 18.6, 7.8, 17.1, 12.0, 17.1]),
            Curve([16.2, 17.1, 19.1, 18.6, 19.6, 21.4]),
        ],
        // Short hair, shoulders and a collar.
        VoiceChoice::Man => &[
            At(7.8, 8.0),
            Curve([7.6, 4.6, 9.4, 2.8, 12.0, 2.8]),
            Curve([14.6, 2.8, 16.4, 4.6, 16.2, 8.0]),
            Curve([16.0, 11.0, 14.4, 13.0, 12.0, 13.0]),
            Curve([9.6, 13.0, 8.0, 11.0, 7.8, 8.0]),
            Close,
            At(7.9, 7.4),
            Curve([10.2, 7.4, 11.4, 6.8, 12.2, 5.8]),
            Curve([13.2, 6.9, 14.6, 7.4, 16.1, 7.4]),
            At(4.0, 21.4),
            Curve([4.2, 17.9, 6.6, 16.0, 9.6, 15.6]),
            To(12.0, 18.4),
            To(14.4, 15.6),
            Curve([17.4, 16.0, 19.8, 17.9, 20.0, 21.4]),
        ],
        // A round face with a curl on top.
        VoiceChoice::Child => &[
            Ring(12.0, 13.6, 7.3),
            At(12.0, 6.3),
            Curve([10.4, 5.0, 10.6, 2.9, 12.3, 2.7]),
            Curve([13.6, 2.6, 14.0, 4.1, 12.9, 4.5]),
            Dot(9.2, 12.6, 1.1),
            Dot(14.8, 12.6, 1.1),
            At(9.2, 16.0),
            Curve([10.4, 17.7, 13.6, 17.7, 14.8, 16.0]),
        ],
        // A big one beside a small one.
        VoiceChoice::Giant => &[
            Ring(8.8, 5.4, 2.9),
            At(2.6, 21.4),
            To(2.6, 15.2),
            Curve([2.6, 12.2, 5.0, 10.6, 8.8, 10.6]),
            Curve([12.6, 10.6, 15.0, 12.2, 15.0, 15.2]),
            To(15.0, 21.4),
            Ring(19.7, 15.2, 1.4),
            At(17.6, 21.4),
            Curve([17.6, 19.2, 18.3, 18.3, 19.7, 18.3]),
            Curve([21.1, 18.3, 21.8, 19.2, 21.8, 21.4]),
        ],
        // A crown.
        VoiceChoice::Emperor => &[
            At(3.4, 7.6),
            To(8.0, 11.6),
            To(12.0, 5.0),
            To(16.0, 11.6),
            To(20.6, 7.6),
            To(18.8, 17.2),
            To(5.2, 17.2),
            Close,
            At(5.2, 20.6),
            To(18.8, 20.6),
        ],
        // Horns, slanted eyes and teeth.
        VoiceChoice::Monster => &[
            At(5.0, 2.8),
            Curve([5.0, 5.0, 6.2, 6.6, 8.2, 7.2]),
            Curve([10.6, 6.3, 13.4, 6.3, 15.8, 7.2]),
            Curve([17.8, 6.6, 19.0, 5.0, 19.0, 2.8]),
            Curve([20.8, 5.4, 20.6, 8.0, 19.0, 9.8]),
            Curve([20.6, 15.6, 17.6, 21.2, 12.0, 21.2]),
            Curve([6.4, 21.2, 3.4, 15.6, 5.0, 9.8]),
            Curve([3.4, 8.0, 3.2, 5.4, 5.0, 2.8]),
            Close,
            At(7.6, 10.8),
            To(10.4, 12.4),
            At(16.4, 10.8),
            To(13.6, 12.4),
            At(8.0, 16.0),
            To(10.0, 17.6),
            To(12.0, 16.0),
            To(14.0, 17.6),
            To(16.0, 16.0),
        ],
        // A pointed hat, a nose, a moustache and a beard.
        VoiceChoice::Gnome => &[
            At(5.4, 11.2),
            Curve([6.8, 7.0, 9.6, 3.2, 15.8, 1.8]),
            Curve([14.6, 4.8, 17.0, 8.0, 18.6, 11.2]),
            Curve([14.4, 9.8, 9.6, 9.8, 5.4, 11.2]),
            Close,
            Dot(12.0, 13.4, 1.7),
            At(7.8, 17.4),
            Curve([8.6, 15.4, 10.6, 15.0, 12.0, 16.2]),
            Curve([13.4, 15.0, 15.4, 15.4, 16.2, 17.4]),
            At(5.8, 12.4),
            Curve([4.8, 17.4, 8.0, 20.8, 12.0, 22.2]),
            Curve([16.0, 20.8, 19.2, 17.4, 18.2, 12.4]),
        ],
        // Round ears and a stripe down the forehead.
        VoiceChoice::Chipmunk => &[
            At(7.6, 7.9),
            Curve([5.0, 7.9, 3.8, 6.2, 4.4, 4.6]),
            Curve([5.2, 2.6, 8.8, 3.0, 9.4, 6.0]),
            Curve([11.0, 5.5, 13.0, 5.5, 14.6, 6.0]),
            Curve([15.2, 3.0, 18.8, 2.6, 19.6, 4.6]),
            Curve([20.2, 6.2, 19.0, 7.9, 16.4, 7.9]),
            At(5.9, 8.1),
            Curve([3.4, 11.8, 2.6, 17.6, 6.6, 19.6]),
            Curve([9.6, 21.0, 14.4, 21.0, 17.4, 19.6]),
            Curve([21.4, 17.6, 20.6, 11.8, 18.1, 8.1]),
            At(12.0, 5.8),
            To(12.0, 9.0),
            Dot(8.6, 12.0, 1.1),
            Dot(15.4, 12.0, 1.1),
            Dot(12.0, 14.0, 1.2),
            At(9.0, 16.0),
            Curve([9.2, 17.8, 11.6, 17.8, 12.0, 16.0]),
            Curve([12.4, 17.8, 14.8, 17.8, 15.0, 16.0]),
        ],
        // A sheet with eyes.
        VoiceChoice::Ghost => &[
            At(5.0, 21.2),
            To(5.0, 10.4),
            Curve([5.0, 5.8, 8.0, 2.8, 12.0, 2.8]),
            Curve([16.0, 2.8, 19.0, 5.8, 19.0, 10.4]),
            To(19.0, 21.2),
            To(16.7, 19.0),
            To(14.3, 21.2),
            To(12.0, 19.0),
            To(9.7, 21.2),
            To(7.3, 19.0),
            Close,
            Dot(9.4, 10.6, 1.3),
            Dot(14.6, 10.6, 1.3),
        ],
        // A box of a head with an aerial.
        VoiceChoice::Robot => &[
            At(7.6, 7.6),
            To(16.4, 7.6),
            Curve([18.2, 7.6, 19.2, 8.6, 19.2, 10.4]),
            To(19.2, 17.0),
            Curve([19.2, 18.8, 18.2, 19.8, 16.4, 19.8]),
            To(7.6, 19.8),
            Curve([5.8, 19.8, 4.8, 18.8, 4.8, 17.0]),
            To(4.8, 10.4),
            Curve([4.8, 8.6, 5.8, 7.6, 7.6, 7.6]),
            Close,
            At(12.0, 7.6),
            To(12.0, 4.6),
            Dot(12.0, 3.5, 1.4),
            Dot(9.2, 12.4, 1.4),
            Dot(14.8, 12.4, 1.4),
            At(9.2, 16.4),
            To(14.8, 16.4),
            At(2.2, 11.8),
            To(2.2, 15.6),
            At(21.8, 11.8),
            To(21.8, 15.6),
        ],
        // A narrow chin and big slanted eyes.
        VoiceChoice::Alien => &[
            At(12.0, 2.6),
            Curve([17.0, 2.6, 20.0, 5.8, 19.8, 10.0]),
            Curve([19.6, 14.6, 15.4, 19.6, 12.0, 21.6]),
            Curve([8.6, 19.6, 4.4, 14.6, 4.2, 10.0]),
            Curve([4.0, 5.8, 7.0, 2.6, 12.0, 2.6]),
            Close,
            At(7.0, 9.6),
            Curve([9.4, 9.6, 10.8, 11.2, 10.8, 13.6]),
            Curve([8.4, 13.6, 7.0, 12.0, 7.0, 9.6]),
            Close,
            At(17.0, 9.6),
            Curve([14.6, 9.6, 13.2, 11.2, 13.2, 13.6]),
            Curve([15.6, 13.6, 17.0, 12.0, 17.0, 9.6]),
            Close,
            At(10.9, 17.0),
            To(13.1, 17.0),
        ],
        // A walkie-talkie.
        VoiceChoice::Radio => &[
            At(8.6, 7.6),
            To(16.0, 7.6),
            Curve([17.2, 7.6, 17.8, 8.2, 17.8, 9.4]),
            To(17.8, 19.6),
            Curve([17.8, 20.8, 17.2, 21.4, 16.0, 21.4]),
            To(8.0, 21.4),
            Curve([6.8, 21.4, 6.2, 20.8, 6.2, 19.6]),
            To(6.2, 9.4),
            Curve([6.2, 8.2, 6.8, 7.6, 8.0, 7.6]),
            Close,
            At(8.8, 7.6),
            To(8.8, 2.2),
            At(14.8, 7.6),
            To(14.8, 5.4),
            At(9.4, 11.2),
            To(14.6, 11.2),
            At(9.4, 13.8),
            To(14.6, 13.8),
            Dot(12.0, 17.8, 1.4),
        ],
        // A hat and dark glasses.
        VoiceChoice::Anonymous => &[
            At(2.4, 11.2),
            To(21.6, 11.2),
            At(6.0, 11.2),
            To(7.4, 4.8),
            Curve([7.8, 3.0, 9.4, 3.0, 10.4, 3.6]),
            Curve([11.4, 4.2, 12.6, 4.2, 13.6, 3.6]),
            Curve([14.6, 3.0, 16.2, 3.0, 16.6, 4.8]),
            To(18.0, 11.2),
            Ring(7.4, 17.2, 3.2),
            Ring(16.6, 17.2, 3.2),
            At(10.5, 16.4),
            Curve([11.3, 15.8, 12.7, 15.8, 13.5, 16.4]),
        ],
        // Sliders.
        VoiceChoice::Own => &[
            At(5.6, 3.0),
            To(5.6, 12.4),
            Ring(5.6, 14.8, 2.4),
            At(5.6, 17.2),
            To(5.6, 21.0),
            At(12.0, 3.0),
            To(12.0, 5.4),
            Ring(12.0, 7.8, 2.4),
            At(12.0, 10.2),
            To(12.0, 21.0),
            At(18.4, 3.0),
            To(18.4, 10.8),
            Ring(18.4, 13.2, 2.4),
            At(18.4, 15.6),
            To(18.4, 21.0),
        ],
    }
}

/// Draw the picture of `voice` into a square, in `ink`.
pub(super) fn draw(painter: &Painter, square: Rect, voice: VoiceChoice, ink: Color32) {
    let scale = square.width() / 24.0;
    let place = |x: f32, y: f32| square.min + vec2(x, y) * scale;
    let stroke = Stroke::new(STROKE * scale, ink);
    let mut line: Vec<Pos2> = Vec::new();
    let lift = |line: &mut Vec<Pos2>| {
        if line.len() > 1 {
            painter.add(Shape::line(std::mem::take(line), stroke));
        }
        line.clear();
    };
    for pen in picture(voice) {
        match *pen {
            At(x, y) => {
                lift(&mut line);
                line.push(place(x, y));
            }
            To(x, y) => line.push(place(x, y)),
            Curve([ax, ay, bx, by, x, y]) => {
                let Some(&from) = line.last() else { continue };
                let (a, b, to) = (place(ax, ay), place(bx, by), place(x, y));
                line.extend((1..=PIECES).map(|piece| {
                    let t = piece as f32 / PIECES as f32;
                    let s = 1.0 - t;
                    let at = |from: f32, a: f32, b: f32, to: f32| s * s * s * from + 3.0 * s * s * t * a + 3.0 * s * t * t * b + t * t * t * to;
                    Pos2::new(at(from.x, a.x, b.x, to.x), at(from.y, a.y, b.y, to.y))
                }));
            }
            Close => {
                // Back at the start already: once is enough.
                if line.len() > 2 && line[0].distance(line[line.len() - 1]) < 0.01 {
                    line.pop();
                }
                painter.add(Shape::closed_line(std::mem::take(&mut line), stroke));
            }
            Ring(x, y, radius) => {
                painter.circle_stroke(place(x, y), radius * scale, stroke);
            }
            Dot(x, y, radius) => {
                painter.circle_filled(place(x, y), radius * scale, ink);
            }
        }
    }
    lift(&mut line);
}
