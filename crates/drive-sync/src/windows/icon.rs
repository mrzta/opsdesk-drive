//! The OpsDesk Drive icon, drawn here so that it can also show the current state.

use std::path::{Path, PathBuf};

use anyhow::Result;
use windows::Win32::UI::WindowsAndMessaging::{CreateIcon, HICON};

pub type Colour = [u8; 3];

const CLOUD: Colour = [37, 99, 235];

/// Top-down BGRA pixels of a cloud, with a dot in the corner if `badge` is given.
fn draw(size: usize, badge: Option<Colour>) -> Vec<u8> {
    const SAMPLES: usize = 4;
    let circle = |x: f32, y: f32, (cx, cy, r): (f32, f32, f32)| {
        (x - cx).powi(2) + (y - cy).powi(2) <= r * r
    };
    let mut pixels = Vec::with_capacity(size * size * 4);
    for row in 0..size {
        for col in 0..size {
            let (mut sum, mut hits) = ([0u32; 3], 0u32);
            for sample in 0..SAMPLES * SAMPLES {
                let at = |cell: usize, part: usize| {
                    (cell as f32 + (part as f32 + 0.5) / SAMPLES as f32) / size as f32
                };
                let (x, y) = (at(col, sample % SAMPLES), at(row, sample / SAMPLES));
                let cloud = circle(x, y, (0.24, 0.58, 0.20))
                    || circle(x, y, (0.47, 0.42, 0.27))
                    || circle(x, y, (0.76, 0.57, 0.21))
                    || ((0.24..0.76).contains(&x) && (0.5..0.78).contains(&y));
                let colour = match badge {
                    Some(colour) if circle(x, y, (0.74, 0.74, 0.22)) => Some(colour),
                    Some(_) if circle(x, y, (0.74, 0.74, 0.27)) => Some([255, 255, 255]),
                    _ => cloud.then_some(CLOUD),
                };
                if let Some(colour) = colour {
                    hits += 1;
                    (0..3).for_each(|i| sum[i] += u32::from(colour[i]));
                }
            }
            let mean = |i: usize| (sum[i] / hits.max(1)) as u8;
            let alpha = (hits * 255 / (SAMPLES * SAMPLES) as u32) as u8;
            pixels.extend([mean(2), mean(1), mean(0), alpha]);
        }
    }
    pixels
}

pub fn load(badge: Colour) -> Result<HICON> {
    const SIZE: usize = 32;
    let mask = [0u8; SIZE * SIZE / 8];
    let pixels = draw(SIZE, Some(badge));
    let side = SIZE as i32;
    Ok(unsafe { CreateIcon(None, side, side, 1, 32, mask.as_ptr(), pixels.as_ptr()) }?)
}

/// Write the plain icon to `dir` as an `.ico` file for File Explorer.
pub fn save(dir: &Path) -> Result<PathBuf> {
    let sizes = [16usize, 20, 24, 32, 48, 64, 256];
    let mut images = Vec::new();
    let mut file = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut offset = 6 + 16 * sizes.len();
    for size in sizes {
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
    let path = dir.join("drive.ico");
    std::fs::write(&path, file)?;
    Ok(path)
}
