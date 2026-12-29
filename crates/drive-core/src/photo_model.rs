//! What goes into the recognition model: words as the numbers of their pieces, and pictures in the
//! size and colours it was trained on. Both apps use this, as a small difference would not cause an
//! error but worse results.

use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
};

use crate::error::CoreError;

/// Width and height of the picture that the model looks at.
pub const PICTURE_SIDE: usize = 224;
/// How many pieces of words the model takes.
pub const WORDS_LEN: usize = 64;

const MAGIC: &[u8; 4] = b"PW01";
const FILLER: i64 = 0;
const END: i64 = 1;
const UNKNOWN: u32 = 3;
/// Stands for a space in a piece.
const SPACE: &str = "\u{2581}";
/// What does not fit is cut off anyway.
const LONGEST_TEXT: usize = 2000;

/// The pieces that the model knows. A text is split into characters, and then the two neighbours that
/// make the piece with the lowest number are joined, until none do.
pub struct WordPieces {
    by_text: HashMap<Box<str>, u32>,
    bytes: [u32; 256],
}

impl WordPieces {
    /// From a file that has a length and a text for each number. Pieces that no text can make, such
    /// as marks for the end, are empty in it.
    pub fn open(file: &[u8]) -> Result<Self, CoreError> {
        let damaged = || CoreError::InvalidManifest("the list of word pieces is damaged".to_string());
        let (magic, rest) = file.split_first_chunk::<4>().ok_or_else(damaged)?;
        let (count, mut rest) = rest.split_first_chunk::<4>().ok_or_else(damaged)?;
        if magic != MAGIC {
            return Err(damaged());
        }
        let count = u32::from_le_bytes(*count);
        let mut by_text = HashMap::with_capacity((count as usize).min(file.len()));
        let mut bytes = [UNKNOWN; 256];
        for number in 0..count {
            let (length, more) = rest.split_first().ok_or_else(damaged)?;
            let (text, more) = more.split_at_checked(usize::from(*length)).ok_or_else(damaged)?;
            rest = more;
            let text = std::str::from_utf8(text).map_err(|_| damaged())?;
            let byte = text.strip_prefix("<0x").and_then(|text| text.strip_suffix('>'));
            if let Some(byte) = byte.and_then(|byte| u8::from_str_radix(byte, 16).ok()) {
                bytes[usize::from(byte)] = number;
            } else if !text.is_empty() {
                by_text.insert(text.into(), number);
            }
        }
        if !rest.is_empty() {
            return Err(damaged());
        }
        Ok(Self { by_text, bytes })
    }

    /// The numbers for some words, filled up to the length that the model takes.
    pub fn numbers(&self, words: &str) -> Vec<i64> {
        let words = words.to_lowercase();
        // Spaces say nothing here, and the model has rarely seen several of them.
        let words = words.split_whitespace().collect::<Vec<_>>().join(SPACE);
        let end = words.floor_char_boundary(LONGEST_TEXT);
        let mut numbers: Vec<i64> = self.split(&words[..end]).into_iter().map(i64::from).collect();
        numbers.truncate(WORDS_LEN - 1);
        numbers.push(END);
        numbers.resize(WORDS_LEN, FILLER);
        numbers
    }

    fn split(&self, text: &str) -> Vec<u32> {
        struct Part {
            start: usize,
            /// Empty once it was joined to the one before.
            end: usize,
            before: Option<usize>,
            after: Option<usize>,
        }
        let mut parts: Vec<Part> = text
            .char_indices()
            .enumerate()
            .map(|(at, (start, letter))| Part {
                start,
                end: start + letter.len_utf8(),
                before: at.checked_sub(1),
                after: Some(at + 1),
            })
            .collect();
        if let Some(last) = parts.last_mut() {
            last.after = None;
        }

        // Pairs that make a piece: the number of the piece, the first of the two, and where it ends.
        let mut pairs = BinaryHeap::new();
        let pair = |parts: &[Part], first: usize| {
            let second = &parts[parts[first].after?];
            let number = self.by_text.get(&text[parts[first].start..second.end])?;
            Some(Reverse((*number, first, parts[first].end, second.end)))
        };
        pairs.extend((0..parts.len()).filter_map(|first| pair(&parts, first)));
        while let Some(Reverse((_, first, middle, end))) = pairs.pop() {
            // One of the two may have been joined to another in the meantime.
            let Some(second) = parts[first].after else { continue };
            if parts[first].end != middle || parts[second].end != end || parts[first].start == middle {
                continue;
            }
            parts[first].end = end;
            parts[first].after = parts[second].after;
            parts[second].start = parts[second].end;
            if let Some(after) = parts[first].after {
                parts[after].before = Some(first);
            }
            pairs.extend(pair(&parts, first));
            if let Some(before) = parts[first].before {
                pairs.extend(pair(&parts, before));
            }
        }

        let mut numbers = Vec::new();
        for part in parts.iter().filter(|part| part.start < part.end) {
            let piece = &text[part.start..part.end];
            match self.by_text.get(piece) {
                Some(number) => numbers.push(*number),
                None => numbers.extend(piece.bytes().map(|byte| self.bytes[usize::from(byte)])),
            }
        }
        numbers
    }
}

/// A picture as the model takes it: squeezed to a square, colours from -1 to 1, all red values first,
/// then green, then blue. `rgba` has four bytes per pixel, row by row, with the right side up. `None`
/// if it does not have that size.
pub fn picture_numbers(rgba: &[u8], width: usize, height: usize) -> Option<Vec<f32>> {
    if width == 0 || height == 0 || rgba.len() != width.checked_mul(height)?.checked_mul(4)? {
        return None;
    }
    let side = PICTURE_SIDE;
    let (across, down) = (shares(width), shares(height));
    let row = width * 4;
    // Which side comes first decides how some values are rounded, so this does it like the tool that
    // prepares pictures for the original model.
    let too_high = height.saturating_sub(side);
    let (small, x_step, y_step) = if too_high > 2 * width.saturating_sub(side) {
        let short = shrink(rgba, row, 4, width, &down);
        (shrink(&short, side * 3, 3, side, &across), 3, side * 3)
    } else {
        let narrow = shrink(rgba, 4, row, height, &across);
        (shrink(&narrow, side * 3, 3, side, &down), side * 3, 3)
    };
    let mut numbers = Vec::with_capacity(side * side * 3);
    for colour in 0..3 {
        for y in 0..side {
            let value = |x| f32::from(small[y * y_step + x * x_step + colour]) / 127.5 - 1.0;
            numbers.extend((0..side).map(value));
        }
    }
    Some(numbers)
}

/// Shrinks each of the `lines` of a picture. Its pixels are `step` bytes apart, and the lines
/// `line_step`. Gives line by line, with three bytes for each pixel.
fn shrink(
    pixels: &[u8],
    step: usize,
    line_step: usize,
    lines: usize,
    shares: &[(usize, Vec<i32>)],
) -> Vec<u8> {
    let mut small = Vec::with_capacity(lines * shares.len() * 3);
    for line in 0..lines {
        for (first, shares) in shares {
            let start = line * line_step + first * step;
            small.extend((0..3).map(|colour| mix(pixels[start + colour..].iter().step_by(step), shares)));
        }
    }
    small
}

/// Shares of a pixel are whole numbers of which this many bits make one. With fractions, some values
/// would be rounded the other way than when the model was trained.
const SHARE_BITS: u32 = 22;

fn mix<'a>(pixels: impl Iterator<Item = &'a u8>, shares: &[i32]) -> u8 {
    let sum: i32 = pixels.zip(shares).map(|(pixel, share)| i32::from(*pixel) * share).sum();
    ((sum + (1 << (SHARE_BITS - 1))) >> SHARE_BITS).clamp(0, 255) as u8
}

/// For each pixel of the small picture, the first one of the large picture that it is made from, and
/// how much of that one and of those after it.
fn shares(length: usize) -> Vec<(usize, Vec<i32>)> {
    let scale = length as f64 / PICTURE_SIDE as f64;
    // Every pixel of a larger picture counts, not only the nearest ones.
    let reach = scale.max(1.0);
    (0..PICTURE_SIDE)
        .map(|at| {
            let middle = (at as f64 + 0.5) * scale;
            let first = (middle - reach + 0.5).max(0.0) as usize;
            let last = ((middle + reach + 0.5) as usize).min(length);
            let share = |pixel: usize| {
                (1.0 - ((pixel as f64 + 0.5 - middle) / reach).abs()).max(0.0)
            };
            let all: f64 = (first..last).map(share).sum();
            let whole = |pixel| (share(pixel) / all * f64::from(1 << SHARE_BITS)).round() as i32;
            (first, (first..last).map(whole).collect())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(pieces: &[&str]) -> Vec<u8> {
        let mut file = [&MAGIC[..], &(pieces.len() as u32).to_le_bytes()].concat();
        for piece in pieces {
            file.push(piece.len() as u8);
            file.extend_from_slice(piece.as_bytes());
        }
        file
    }

    fn numbers(pieces: &WordPieces, words: &str) -> Vec<i64> {
        let mut numbers = pieces.numbers(words);
        assert_eq!(numbers.len(), WORDS_LEN);
        numbers.truncate(numbers.iter().position(|n| *n == END).unwrap());
        numbers
    }

    #[test]
    fn joins_the_piece_with_the_lowest_number_first() {
        let pieces = WordPieces::open(&file(&[
            "", "", "", "", "bc", "ab", "\u{2581}a", "abc", "a", "b", "c", "\u{2581}", "<0xC3>", "<0xA9>",
        ]))
        .unwrap();
        // "bc" comes before "ab", and then there is no "a" + "b" any more, but "a" + "bc".
        assert_eq!(numbers(&pieces, "abc"), [7]);
        assert_eq!(numbers(&pieces, "ABC  a\n"), [7, 6]);
        assert_eq!(numbers(&pieces, "bcb"), [4, 9]);
        // Letters that are no piece become their bytes, and unknown bytes a mark of their own.
        assert_eq!(numbers(&pieces, "aé"), [8, 12, 13]);
        assert_eq!(numbers(&pieces, "z"), [3]);
        assert!(numbers(&pieces, " \t ").is_empty());

        let long = pieces.numbers(&"c ".repeat(5000));
        assert_eq!((long.len(), long[WORDS_LEN - 1]), (WORDS_LEN, END));
    }

    #[test]
    fn a_damaged_list_is_refused() {
        let good = file(&["", "", "", "", "ab"]);
        assert!(WordPieces::open(&good).is_ok());
        for end in 0..good.len() {
            assert!(WordPieces::open(&good[..end]).is_err(), "{end}");
        }
        assert!(WordPieces::open(&[&good[..], b"x"].concat()).is_err());
        assert!(WordPieces::open(&file(&["", "", "", ""])[..8]).is_err());
    }

    #[test]
    fn squeezes_a_picture_without_changing_its_colours() {
        let side = PICTURE_SIDE;
        for (width, height) in [(1, 1), (50, 700), (224, 224), (1000, 3)] {
            let plain = [255u8, 0, 128, 7].repeat(width * height);
            let small = picture_numbers(&plain, width, height).unwrap();
            assert_eq!(small.len(), side * side * 3);
            assert!(small[..side * side].iter().all(|n| (n - 1.0).abs() < 1e-6));
            assert!(small[side * side..2 * side * side].iter().all(|n| (n + 1.0).abs() < 1e-6));
            assert!(small[2 * side * side..].iter().all(|n| (n - 0.003_921_6).abs() < 1e-5));
        }
        // Of the right size already, it stays as it is.
        let exact: Vec<u8> = (0..side * side * 4).map(|i| (i * 31 % 256) as u8).collect();
        let same = picture_numbers(&exact, side, side).unwrap();
        for (at, pixel) in exact.as_chunks::<4>().0.iter().enumerate() {
            assert!((same[at] - (f32::from(pixel[0]) / 127.5 - 1.0)).abs() < 1e-6);
        }
        assert!(picture_numbers(&exact, side, side + 1).is_none());
        assert!(picture_numbers(&[], 0, 0).is_none());
        assert!(picture_numbers(&[], usize::MAX, usize::MAX).is_none());
    }

    /// Compares with what the model's own tools give. `PHOTO_MODEL_REFERENCE` is a folder with
    /// `pieces.bin`, `texts.json` with texts and their numbers, and `pictures.json` with sizes, next to
    /// `picture-N.rgba` and `picture-N.f32`. They are too large to keep with the code, so without them
    /// there is nothing to compare, as on GitHub.
    #[test]
    #[ignore = "needs the reference files"]
    fn gives_the_same_as_the_reference() {
        let Some(dir) = std::env::var_os("PHOTO_MODEL_REFERENCE").map(std::path::PathBuf::from) else {
            println!("skipped: PHOTO_MODEL_REFERENCE is not set");
            return;
        };
        let read = |name: &str| std::fs::read(dir.join(name)).unwrap();
        let pieces = WordPieces::open(&read("pieces.bin")).unwrap();
        let texts: Vec<(String, Vec<i64>)> = serde_json::from_slice(&read("texts.json")).unwrap();
        for (text, expected) in &texts {
            assert_eq!(&pieces.numbers(text), expected, "{text}");
        }
        let pictures: Vec<(usize, usize)> = serde_json::from_slice(&read("pictures.json")).unwrap();
        for (n, (width, height)) in pictures.iter().enumerate() {
            let small = picture_numbers(&read(&format!("picture-{n}.rgba")), *width, *height).unwrap();
            let expected = read(&format!("picture-{n}.f32"));
            let expected = expected.as_chunks::<4>().0.iter().map(|n| f32::from_le_bytes(*n));
            let steps: Vec<f32> = small.iter().zip(expected).map(|(a, b)| (a - b).abs() * 127.5).collect();
            let most = steps.iter().fold(0f32, |most, step| most.max(*step));
            println!("{width}x{height}: at most {most:.4} of 255 steps apart");
            assert!(most < 0.01);
        }
        println!("{} texts and {} pictures", texts.len(), pictures.len());
    }
}
