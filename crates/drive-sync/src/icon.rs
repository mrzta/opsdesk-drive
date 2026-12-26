//! The OpsDesk Drive icon: a cloud with a keyhole. Drawn here so that every size is sharp and the
//! icon by the clock can also show the current state.

pub type Colour = [u8; 3];

const TOP: [f32; 3] = [56.0, 189.0, 248.0];
const BOTTOM: [f32; 3] = [67.0, 56.0, 202.0];
const KEYHOLE: [f32; 3] = [255.0; 3];
const SIZES: [usize; 8] = [16, 20, 24, 32, 48, 64, 128, 256];

fn circle(x: f32, y: f32, (cx, cy, r): (f32, f32, f32)) -> bool {
    (x - cx) * (x - cx) + (y - cy) * (y - cy) <= r * r
}

fn in_cloud(x: f32, y: f32) -> bool {
    circle(x, y, (0.23, 0.61, 0.21))
        || circle(x, y, (0.47, 0.42, 0.29))
        || circle(x, y, (0.755, 0.585, 0.235))
        || ((0.23..0.755).contains(&x) && (0.5..0.82).contains(&y))
}

/// Larger in small icons, where it would otherwise blur away.
fn in_keyhole(x: f32, y: f32, size: usize) -> bool {
    let scale = if size <= 24 { 1.3 } else { 1.0 };
    let (x, y) = ((x - 0.48) / scale, (y - 0.55) / scale);
    circle(x, y, (0.0, -0.055, 0.085))
        || ((0.0..0.165).contains(&y) && x.abs() <= 0.035 + y * 0.22)
}

/// The colour at a point, both from 0 to 1, or `None` where the icon is transparent.
fn colour_at(x: f32, y: f32, size: usize, badge: Option<Colour>) -> Option<[f32; 3]> {
    if let Some(badge) = badge {
        if circle(x, y, (0.76, 0.76, 0.22)) {
            return Some(badge.map(f32::from));
        }
        // A gap, so that the badge stands out on light and dark taskbars alike.
        if circle(x, y, (0.76, 0.76, 0.28)) {
            return None;
        }
    }
    if !in_cloud(x, y) {
        return None;
    }
    // With a badge there is no room for more detail.
    if badge.is_none() && in_keyhole(x, y, size) {
        return Some(KEYHOLE);
    }
    let down = ((x * 0.35 + y - 0.2) / 0.95).clamp(0.0, 1.0);
    Some([0, 1, 2].map(|i| TOP[i] + (BOTTOM[i] - TOP[i]) * down))
}

/// Top-down BGRA pixels, with a dot in the corner if `badge` is given.
pub fn draw(size: usize, badge: Option<Colour>) -> Vec<u8> {
    const SAMPLES: usize = 8;
    let mut pixels = Vec::with_capacity(size * size * 4);
    for row in 0..size {
        for col in 0..size {
            let (mut sum, mut hits) = ([0.0f32; 3], 0usize);
            for sample in 0..SAMPLES * SAMPLES {
                let at = |cell: usize, part: usize| {
                    (cell as f32 + (part as f32 + 0.5) / SAMPLES as f32) / size as f32
                };
                let (x, y) = (at(col, sample % SAMPLES), at(row, sample / SAMPLES));
                if let Some(colour) = colour_at(x, y, size, badge) {
                    hits += 1;
                    (0..3).for_each(|i| sum[i] += colour[i]);
                }
            }
            let mean = |i: usize| (sum[i] / hits.max(1) as f32) as u8;
            let alpha = (hits * 255 / (SAMPLES * SAMPLES)) as u8;
            pixels.extend([mean(2), mean(1), mean(0), alpha]);
        }
    }
    pixels
}

/// The plain icon in every size Windows asks for, as an `.ico` file.
pub fn ico() -> Vec<u8> {
    let mut images = Vec::new();
    let mut file = vec![0, 0, 1, 0, SIZES.len() as u8, 0];
    let mut offset = 6 + 16 * SIZES.len();
    for size in SIZES {
        let mask_len = size.div_ceil(32) * 4 * size;
        let len = 40 + size * size * 4 + mask_len;
        // 256 is written as 0.
        file.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        file.extend((len as u32).to_le_bytes());
        file.extend((offset as u32).to_le_bytes());
        offset += len;

        images.extend(40u32.to_le_bytes());
        images.extend((size as i32).to_le_bytes());
        // Twice the height, for the picture and its mask.
        images.extend((size as i32 * 2).to_le_bytes());
        images.extend([1, 0, 32, 0]);
        images.extend([0; 24]);
        for row in draw(size, None).chunks_exact(size * 4).rev() {
            images.extend(row);
        }
        images.extend(std::iter::repeat_n(0, mask_len));
    }
    file.extend(images);
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    /// After changing the drawing: `UPDATE_ICON=1 cargo test -p drive-sync icon`
    #[test]
    fn the_app_uses_this_icon() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../windows/OpsDeskDrive/Assets/OpsDeskDrive.ico"
        );
        if std::env::var_os("UPDATE_ICON").is_some() {
            std::fs::write(path, ico()).unwrap();
        }
        assert!(std::fs::read(path).unwrap() == ico(), "the app's icon is out of date");
    }
}
