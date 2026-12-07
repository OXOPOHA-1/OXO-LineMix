// The application mark, drawn procedurally so that the window icon, the tray
// icon and the executable's icon resource all come from one definition and no
// binary assets live in the repository.
//
// This file is also `include!`d by the build script, so it must only use `std`.

// The drawing itself: the author's hand-scribbled "OXO", one bit per pixel,
// row by row, the lowest bit of each byte first (from `assets/oxo-white.png`).
const MARK_WIDTH: usize = 70;
const MARK_HEIGHT: usize = 41;
const MARK: [u8; 359] = [
    0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 15, 0, 0, 0, 0, 0, 0, 0, 152, 7, 0, 0,
    0, 0, 0, 0, 0, 76, 3, 0, 0, 0, 0, 0, 0, 0, 167, 1, 0, 16, 0, 0, 0, 0, 128, 241,
    0, 0, 6, 0, 0, 0, 0, 192, 125, 0, 128, 0, 0, 0, 0, 240, 255, 54, 0, 48, 0, 0, 0, 192,
    255, 254, 57, 0, 4, 0, 0, 0, 124, 224, 252, 28, 128, 1, 0, 0, 128, 253, 255, 124, 12, 168, 255, 0,
    0, 240, 241, 121, 62, 7, 31, 255, 1, 0, 38, 7, 48, 159, 243, 163, 193, 3, 96, 101, 0, 28, 239, 127,
    252, 96, 3, 76, 5, 0, 142, 239, 206, 199, 47, 131, 240, 0, 128, 194, 253, 187, 1, 158, 24, 28, 0, 160,
    225, 223, 37, 0, 46, 2, 3, 0, 72, 248, 191, 8, 0, 75, 192, 0, 0, 19, 254, 47, 3, 192, 26, 16,
    0, 192, 130, 223, 73, 0, 176, 3, 6, 0, 144, 240, 255, 18, 0, 90, 128, 1, 0, 38, 254, 239, 4, 192,
    22, 224, 0, 128, 205, 202, 55, 1, 208, 4, 56, 0, 48, 81, 243, 91, 0, 62, 1, 14, 0, 46, 110, 244,
    31, 192, 71, 128, 3, 192, 133, 157, 221, 7, 124, 0, 192, 1, 238, 176, 34, 221, 199, 7, 0, 224, 255, 12,
    220, 68, 252, 63, 0, 0, 224, 225, 193, 31, 25, 150, 7, 0, 0, 176, 31, 184, 35, 2, 121, 0, 0, 0,
    248, 3, 190, 132, 128, 24, 0, 0, 0, 0, 128, 155, 32, 192, 12, 0, 0, 0, 0, 96, 23, 12, 96, 2,
    0, 0, 0, 0, 172, 6, 1, 32, 1, 0, 0, 0, 0, 127, 64, 0, 176, 0, 0, 0, 0, 192, 15, 16,
    0, 56, 0, 0, 0, 0, 184, 1, 2, 0, 28, 0, 0, 0, 0, 6, 0, 0, 0, 12, 0, 0, 0, 192,
    0, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 128, 1,
];

/// Whether the drawing has ink at a pixel, or within `reach` pixels of it.
fn ink(x: i32, y: i32, reach: i32) -> bool {
    for dy in -reach..=reach {
        for dx in -reach..=reach {
            let (px, py) = (x + dx, y + dy);
            if px >= 0 && py >= 0 && (px as usize) < MARK_WIDTH && (py as usize) < MARK_HEIGHT {
                let index = py as usize * MARK_WIDTH + px as usize;
                if MARK[index / 8] >> (index % 8) & 1 == 1 {
                    return true;
                }
            }
        }
    }
    false
}

/// Render the mark as non-premultiplied RGBA, `size` x `size` pixels: the
/// scribble in white over a shadow of itself, on a dark rounded plate, so
/// that it reads on a light taskbar as well as a dark one. The shadow is
/// grey unless the user has chosen a colour; then it wears that colour.
pub fn render(size: usize) -> Vec<u8> {
    render_tinted(size, DEFAULT_TINT)
}

/// The colour of the mark's shadow when nobody has chosen another.
#[allow(dead_code)]
pub const DEFAULT_TINT: [u8; 3] = [118, 118, 126];

/// [`render`] with the shadow in a colour of the user's choice.
pub fn render_tinted(size: usize, tint: [u8; 3]) -> Vec<u8> {
    const PLATE: [f32; 3] = [0.055, 0.055, 0.062];
    const INK: [f32; 3] = [0.96, 0.96, 0.97];
    let shadow = [tint[0] as f32 / 255.0, tint[1] as f32 / 255.0, tint[2] as f32 / 255.0];

    let pixel = 1.0 / size as f32;
    let corner = 0.23f32;
    // The drawing fills most of the plate's width; this many of its pixels
    // go into one pixel of the icon.
    let step = MARK_WIDTH as f32 / (size as f32 * 0.86);
    let left = MARK_WIDTH as f32 / 2.0 - size as f32 / 2.0 * step;
    let top = MARK_HEIGHT as f32 / 2.0 - size as f32 / 2.0 * step;
    // Shrunk far down, one-pixel lines would fade away; thicken them first.
    let reach = if step > 2.4 { 1 } else { 0 };
    // The shadow sits a little down and to the right.
    let shift = (1.4f32, 1.0f32);
    const SAMPLES: usize = 4;

    let mut out = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let px = (x as f32 + 0.5) * pixel;
            let py = (y as f32 + 0.5) * pixel;
            // Rounded-square plate (signed distance, negative inside).
            let qx = (px - 0.5).abs() - (0.5 - corner);
            let qy = (py - 0.5).abs() - (0.5 - corner);
            let plate = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - corner;
            let alpha = coverage(plate, pixel);
            if alpha <= 0.0 {
                continue;
            }

            // How much of this pixel each copy of the drawing covers.
            let (mut white, mut colour) = (0.0f32, 0.0f32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let mx = left + (x as f32 + (sx as f32 + 0.5) / SAMPLES as f32) * step;
                    let my = top + (y as f32 + (sy as f32 + 0.5) / SAMPLES as f32) * step;
                    if ink(mx.floor() as i32, my.floor() as i32, reach) {
                        white += 1.0;
                    }
                    if ink((mx - shift.0).floor() as i32, (my - shift.1).floor() as i32, reach) {
                        colour += 1.0;
                    }
                }
            }
            let total = (SAMPLES * SAMPLES) as f32;
            // Thin strokes that only graze a pixel should still show.
            let lift = |covered: f32| (covered / total * 1.6).min(1.0);

            let mut color = PLATE;
            // A faint top-to-bottom sheen on the plate.
            let sheen = 0.03 * (1.0 - py);
            for channel in &mut color {
                *channel += sheen;
            }
            color = mix(color, shadow, lift(colour));
            color = mix(color, INK, lift(white));

            let at = (y * size + x) * 4;
            out[at] = to_byte(color[0]);
            out[at + 1] = to_byte(color[1]);
            out[at + 2] = to_byte(color[2]);
            out[at + 3] = to_byte(alpha);
        }
    }
    out
}

/// Anti-aliased coverage of a shape from its signed distance.
fn coverage(distance: f32, pixel: f32) -> f32 {
    (0.5 - distance / pixel).clamp(0.0, 1.0)
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn to_byte(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Encode the mark as a multi-resolution `.ico` file.
#[allow(dead_code)]
pub fn ico() -> Vec<u8> {
    const SIZES: [usize; 7] = [16, 20, 24, 32, 48, 64, 256];
    let images: Vec<Vec<u8>> = SIZES.iter().map(|&size| ico_image(size)).collect();

    let mut file = Vec::new();
    file.extend_from_slice(&[0, 0, 1, 0]);
    file.extend_from_slice(&(SIZES.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * SIZES.len();
    for (&size, image) in SIZES.iter().zip(&images) {
        // A dimension of 0 means 256.
        file.extend_from_slice(&[size as u8, size as u8, 0, 0]);
        file.extend_from_slice(&1u16.to_le_bytes());
        file.extend_from_slice(&32u16.to_le_bytes());
        file.extend_from_slice(&(image.len() as u32).to_le_bytes());
        file.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += image.len();
    }
    for image in images {
        file.extend_from_slice(&image);
    }
    file
}

/// One icon image: a bottom-up 32-bit DIB followed by an (empty) 1-bit mask.
fn ico_image(size: usize) -> Vec<u8> {
    let rgba = render(size);
    let mask_row = size.div_ceil(32) * 4;
    let mut image = Vec::with_capacity(40 + size * size * 4 + mask_row * size);
    image.extend_from_slice(&40u32.to_le_bytes());
    image.extend_from_slice(&(size as i32).to_le_bytes());
    // Height counts the colour and mask bitmaps together.
    image.extend_from_slice(&(size as i32 * 2).to_le_bytes());
    image.extend_from_slice(&1u16.to_le_bytes());
    image.extend_from_slice(&32u16.to_le_bytes());
    image.extend_from_slice(&[0u8; 24]);
    for y in (0..size).rev() {
        for x in 0..size {
            let at = (y * size + x) * 4;
            image.extend_from_slice(&[rgba[at + 2], rgba[at + 1], rgba[at], rgba[at + 3]]);
        }
    }
    image.resize(image.len() + mask_row * size, 0);
    image
}
