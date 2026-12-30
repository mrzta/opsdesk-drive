//! QR codes, for what a phone's camera reads off a screen: the key for two-step sign-in, and a link.
//!
//! Bytes at error correction level M, as ISO/IEC 18004 describes them. Nothing leaves the device for it.

use super::DriveError;

/// Error correction codewords in each block at level M, by version.
const EC_PER_BLOCK: [usize; 41] = [
    0, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28, 28, 28, 28, 28, 28,
    28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28,
];
/// Blocks at level M, by version.
const BLOCKS: [usize; 41] = [
    0, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21, 23, 25, 26, 28, 29, 31,
    33, 35, 37, 38, 40, 43, 45, 47, 49,
];
const LARGEST: usize = 40;
/// Level M, as the two bits that the format information starts with.
const LEVEL_M: u32 = 0b00;

/// A QR code without the empty margin around it, which has to be four modules wide.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct QrCode {
    /// Modules each way.
    pub side: u32,
    /// Row by row from the top left: 1 for dark, 0 for light.
    pub modules: Vec<u8>,
}

/// The QR code for `text`. Draw it dark on light, whatever the colours of the app are.
#[uniffi::export]
pub fn qr_code_for(text: String) -> Result<QrCode, DriveError> {
    let grid = encode(text.as_bytes()).ok_or_else(|| DriveError::InvalidArgument {
        message: "this is too long for a QR code".to_string(),
    })?;
    Ok(QrCode { side: grid.side as u32, modules: grid.dark.iter().map(|dark| u8::from(*dark)).collect() })
}

#[derive(Clone)]
struct Grid {
    side: usize,
    dark: Vec<bool>,
    /// Part of a pattern, and so not for data.
    fixed: Vec<bool>,
}

impl Grid {
    fn new(version: usize) -> Self {
        let side = 17 + 4 * version;
        let mut grid = Self { side, dark: vec![false; side * side], fixed: vec![false; side * side] };
        for at in 0..side {
            grid.fix(6, at, at % 2 == 0);
            grid.fix(at, 6, at % 2 == 0);
        }
        // The three corners that say which way is up, with the light line around each.
        for (x, y) in [(3, 3), (side as i32 - 4, 3), (3, side as i32 - 4)] {
            grid.square(x, y, 4, |ring| ring != 2 && ring != 4);
        }
        let centres = alignment_centres(version);
        let last = centres.len().saturating_sub(1);
        for (i, &x) in centres.iter().enumerate() {
            for (j, &y) in centres.iter().enumerate() {
                let in_a_corner = (i == 0 && j == 0) || (i == 0 && j == last) || (i == last && j == 0);
                if !in_a_corner {
                    grid.square(x as i32, y as i32, 2, |ring| ring != 1);
                }
            }
        }
        // Kept free here, and filled in once the mask is chosen.
        grid.write_format(0);
        if version >= 7 {
            let mut rest = version as u32;
            for _ in 0..12 {
                rest = (rest << 1) ^ ((rest >> 11) * 0x1F25);
            }
            let bits = (version as u32) << 12 | rest;
            for at in 0..18 {
                let (a, b) = (side - 11 + at % 3, at / 3);
                let dark = bits >> at & 1 == 1;
                grid.fix(a, b, dark);
                grid.fix(b, a, dark);
            }
        }
        grid
    }

    fn fix(&mut self, x: usize, y: usize, dark: bool) {
        self.dark[y * self.side + x] = dark;
        self.fixed[y * self.side + x] = true;
    }

    /// The rings around a centre, as far as they are inside.
    fn square(&mut self, x: i32, y: i32, reach: i32, dark: impl Fn(i32) -> bool) {
        let inside = 0..self.side as i32;
        for dy in -reach..=reach {
            for dx in -reach..=reach {
                if inside.contains(&(x + dx)) && inside.contains(&(y + dy)) {
                    self.fix((x + dx) as usize, (y + dy) as usize, dark(dx.abs().max(dy.abs())));
                }
            }
        }
    }

    /// The level and the mask, twice, each time with ten bits that correct errors in them.
    fn write_format(&mut self, mask: u32) {
        let data = LEVEL_M << 3 | mask;
        let mut rest = data;
        for _ in 0..10 {
            rest = (rest << 1) ^ ((rest >> 9) * 0x537);
        }
        let bits = (data << 10 | rest) ^ 0x5412;
        let bit = |at: usize| bits >> at & 1 == 1;
        let side = self.side;
        for at in 0..15 {
            let (x, y) = match at {
                0..=5 => (8, at),
                6 => (8, 7),
                7 => (8, 8),
                8 => (7, 8),
                _ => (14 - at, 8),
            };
            self.fix(x, y, bit(at));
            let (x, y) = if at < 8 { (side - 1 - at, 8) } else { (8, side - 15 + at) };
            self.fix(x, y, bit(at));
        }
        self.fix(8, side - 8, true);
    }

    /// Bit by bit in pairs of columns from the bottom right, up and down in turn.
    fn write_data(&mut self, codewords: &[u8]) {
        let mut at = 0;
        let mut right = self.side - 1;
        let mut upward = true;
        loop {
            // The column of the timing pattern is no part of a pair.
            if right == 6 {
                right = 5;
            }
            for step in 0..self.side {
                let y = if upward { self.side - 1 - step } else { step };
                for x in [right, right - 1] {
                    let place = y * self.side + x;
                    if !self.fixed[place] {
                        // What is left over at the end stays light.
                        self.dark[place] = codewords.get(at / 8).is_some_and(|byte| byte >> (7 - at % 8) & 1 == 1);
                        at += 1;
                    }
                }
            }
            upward = !upward;
            if right < 2 {
                break;
            }
            right -= 2;
        }
    }

    fn free(&self) -> usize {
        self.fixed.iter().filter(|fixed| !**fixed).count()
    }

    fn masked(&self, mask: u32) -> Self {
        let mut grid = self.clone();
        for y in 0..self.side {
            for x in 0..self.side {
                let turned = match mask {
                    0 => (x + y) % 2 == 0,
                    1 => y % 2 == 0,
                    2 => x % 3 == 0,
                    3 => (x + y) % 3 == 0,
                    4 => (x / 3 + y / 2) % 2 == 0,
                    5 => x * y % 2 + x * y % 3 == 0,
                    6 => (x * y % 2 + x * y % 3) % 2 == 0,
                    _ => ((x + y) % 2 + x * y % 3) % 2 == 0,
                };
                let place = y * self.side + x;
                grid.dark[place] ^= turned && !self.fixed[place];
            }
        }
        grid.write_format(mask);
        grid
    }

    /// How hard this is to read, by the four rules of the standard. Less is better.
    fn penalty(&self) -> usize {
        let side = self.side;
        let at = |x: usize, y: usize| self.dark[y * side + x];
        let mut penalty = 0;
        // A finder's pattern with four light modules on one side of it.
        const LIKE_A_FINDER: [[bool; 11]; 2] = [
            [true, false, true, true, true, false, true, false, false, false, false],
            [false, false, false, false, true, false, true, true, true, false, true],
        ];
        for line in 0..side {
            for across in [true, false] {
                let module = |along: usize| if across { at(along, line) } else { at(line, along) };
                let mut run = 1;
                for along in 1..=side {
                    if along < side && module(along) == module(along - 1) {
                        run += 1;
                        continue;
                    }
                    if run >= 5 {
                        penalty += run - 2;
                    }
                    run = 1;
                }
                for start in 0..side.saturating_sub(10) {
                    if LIKE_A_FINDER.iter().any(|like| (0..11).all(|i| module(start + i) == like[i])) {
                        penalty += 40;
                    }
                }
            }
        }
        for y in 0..side - 1 {
            for x in 0..side - 1 {
                if at(x, y) == at(x + 1, y) && at(x, y) == at(x, y + 1) && at(x, y) == at(x + 1, y + 1) {
                    penalty += 3;
                }
            }
        }
        // Ten for every full five percent that the dark modules are away from half of all.
        let dark = self.dark.iter().filter(|dark| **dark).count();
        penalty + (dark * 20).abs_diff(side * side * 10) / (side * side) * 10
    }
}

/// Where the small squares are that help with a code seen at an angle, along one edge.
fn alignment_centres(version: usize) -> Vec<usize> {
    if version == 1 {
        return Vec::new();
    }
    let count = version / 7 + 2;
    let last = 4 * version + 10;
    // Evenly from the far edge, an even number of modules apart. Version 32 is the one exception.
    let step = if version == 32 { 26 } else { (last - 6).div_ceil(count - 1).next_multiple_of(2) };
    let mut centres: Vec<usize> = (0..count - 1).map(|back| last - back * step).collect();
    centres.push(6);
    centres.reverse();
    centres
}

/// All codewords of a version, and how many of them carry data.
fn room(version: usize) -> (usize, usize) {
    let all = Grid::new(version).free() / 8;
    (all, all - BLOCKS[version] * EC_PER_BLOCK[version])
}

/// How many bits say how long the text is.
fn length_bits(version: usize) -> usize {
    if version < 10 { 8 } else { 16 }
}

fn encode(text: &[u8]) -> Option<Grid> {
    let needed = |version: usize| 4 + length_bits(version) + 8 * text.len();
    let version = (1..=LARGEST).find(|version| needed(*version) <= 8 * room(*version).1)?;
    let (all, data_len) = room(version);

    let mut bits = Bits::default();
    bits.push(0b0100, 4);
    bits.push(text.len() as u32, length_bits(version));
    for byte in text {
        bits.push(u32::from(*byte), 8);
    }
    bits.push(0, 4.min(8 * data_len - bits.len));
    let mut data = bits.bytes;
    data.extend([0xEC, 0x11].iter().cycle().take(data_len - data.len()));

    // The first blocks are one codeword shorter than the others, if they are not all the same.
    let blocks = BLOCKS[version];
    let (short, long_ones) = (data_len / blocks, data_len % blocks);
    let mut rest = data.as_slice();
    let parts: Vec<(&[u8], Vec<u8>)> = (0..blocks)
        .map(|block| {
            let (part, after) = rest.split_at(short + usize::from(block >= blocks - long_ones));
            rest = after;
            (part, correction(part, EC_PER_BLOCK[version]))
        })
        .collect();
    let mut codewords = Vec::with_capacity(all);
    for at in 0..=short {
        codewords.extend(parts.iter().filter_map(|(part, _)| part.get(at)));
    }
    for at in 0..EC_PER_BLOCK[version] {
        codewords.extend(parts.iter().map(|(_, correction)| correction[at]));
    }

    let mut grid = Grid::new(version);
    grid.write_data(&codewords);
    (0..8).map(|mask| grid.masked(mask)).min_by_key(Grid::penalty)
}

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    len: usize,
}

impl Bits {
    /// The lowest `count` bits of `value`, the highest of them first.
    fn push(&mut self, value: u32, count: usize) {
        for at in (0..count).rev() {
            if self.len % 8 == 0 {
                self.bytes.push(0);
            }
            if value >> at & 1 == 1 {
                *self.bytes.last_mut().expect("just added") |= 0x80 >> (self.len % 8);
            }
            self.len += 1;
        }
    }
}

/// Times two in the field of 256 elements that QR codes count in.
fn doubled(value: u8) -> u8 {
    value << 1 ^ if value & 0x80 == 0 { 0 } else { 0x1D }
}

fn times(a: u8, b: u8) -> u8 {
    (0..8).rev().fold(0, |product, bit| doubled(product) ^ if b >> bit & 1 == 1 { a } else { 0 })
}

/// The `count` Reed-Solomon codewords that go with `data`.
fn correction(data: &[u8], count: usize) -> Vec<u8> {
    // The polynomial with the roots 1, 2, 4, 8 and so on, without its first coefficient, which is 1.
    let mut divisor = vec![0u8; count];
    divisor[count - 1] = 1;
    let mut root = 1;
    for _ in 0..count {
        for at in 0..count {
            divisor[at] = times(divisor[at], root) ^ divisor.get(at + 1).copied().unwrap_or(0);
        }
        root = doubled(root);
    }
    let mut rest = vec![0u8; count];
    for byte in data {
        let factor = byte ^ rest.remove(0);
        rest.push(0);
        for (rest, divisor) in rest.iter_mut().zip(&divisor) {
            *rest ^= times(*divisor, factor);
        }
    }
    rest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(code: &QrCode) -> Vec<String> {
        code.modules
            .chunks(code.side as usize)
            .map(|row| row.iter().map(|dark| if *dark == 1 { '#' } else { '.' }).collect())
            .collect()
    }

    /// Codes for texts of every size were compared, module for module, with those of another program (the
    /// Python package "qrcode"). These three keep it that way.
    #[test]
    fn whole_codes_are_what_another_program_makes_of_the_same_text() {
        let code = qr_code_for("https://example.com/s/abc".to_string()).unwrap();
        let expected = [
            "#######.#####.#...#######",
            "#.....#.###.....#.#.....#",
            "#.###.#.#....##.#.#.###.#",
            "#.###.#...#.##..#.#.###.#",
            "#.###.#.#..#.##.#.#.###.#",
            "#.....#...#.#.#.#.#.....#",
            "#######.#.#.#.#.#.#######",
            ".........#####.##........",
            "#..#######.##...##..#.###",
            ".##.##..##.#.#####.#####.",
            ".#.#..###.##.#.###.###..#",
            "..#.##...##...#..###.####",
            "..#####.....#..##.##....#",
            "##.....##.#..#.##...#..#.",
            "##.##.###.###..##.#.#####",
            "#.#.#...##.#.....###.##.#",
            "#....####...###.#####.##.",
            "........######..#...#.##.",
            "#######.####....#.#.#...#",
            "#.....#.#..###.##...#..##",
            "#.###.#.###.#.#######....",
            "#.###.#.##.#..#.###....##",
            "#.###.#..####.##.#..#####",
            "#.....#..##.#.##...##.###",
            "#######.##.##...#.#..#..#",
        ];
        assert_eq!(rows(&code), expected);
        // An invitation, as the admin's app shows it. The other program makes this with mask pattern 2 and
        // prefers another one itself: which of the eight is used is up to the maker, and a reader takes it
        // from the code.
        let code = qr_code_for("https://drive.example.com/join#ABCD-EFGH-JKLM-NPQR".to_string()).unwrap();
        let expected = [
            "#######..#.###..####...##.#######",
            "#.....#....#.#####..###...#.....#",
            "#.###.#.#..###.#.##.###...#.###.#",
            "#.###.#.##..#.#.#...#...#.#.###.#",
            "#.###.#.###..#.#.##.......#.###.#",
            "#.....#.##...#####..#.#.#.#.....#",
            "#######.#.#.#.#.#.#.#.#.#.#######",
            "........##.##..#..#..#...........",
            "#.#####..##..#.#.#....###.#####..",
            ".###.#.####.....#.###..#..##.##..",
            "#....#######...##.#..##.##..#.##.",
            "...#.#.#.#.##.#.#...####.##.###.#",
            "..#...#...#.#.....##.##.##.#.#...",
            ".##....#......###...##........###",
            "##.#.##.######...###.##..#####.#.",
            "..#....#.#..##..#..########..##..",
            "####..##...##....#.#..##.#.##.#.#",
            "#....#...#.#....#####.##..##.##..",
            "...####..###.#.#.#....#...###.##.",
            "###.##.####..#...##..#..#..#####.",
            "..#..########.#.#....####..#.#...",
            "###.##..#..#.#.#.##...#...#..##.#",
            "#..#####.##...####...#..##....##.",
            "#..#.#...#.##.##...#.#.##.....#.#",
            "#.#.#.###.##..##.#..#.#######....",
            "........##.#..#.#.####..#...#.#..",
            "#######...#######.#.##.##.#.#.##.",
            "#.....#.#.#.#...#...##.##...#####",
            "#.###.#.#..###....#####.######...",
            "#.###.#.#.#.#.####..###..#..##.##",
            "#.###.#.#.##.##.....##..####.##..",
            "#.....#..###.##.#....##.###.###..",
            "#######.##....#..##...####.#..##.",
        ];
        assert_eq!(rows(&code), expected);
        // Many blocks, a version number in the code, and a length of two bytes.
        let long = qr_code_for("0123456789".repeat(100)).unwrap();
        assert_eq!(long.side, 121);
        let sum = blake3::hash(&long.modules).to_hex();
        assert_eq!(sum.as_str(), "f45fa4448f46cd1d1e046d489e3641c0f130d510d01723dd8c56483b5477b572");
    }

    #[test]
    fn the_example_of_the_standard_gets_its_correction_codewords() {
        // "01234567" as version 1-M, from ISO/IEC 18004.
        let data = [0x10, 0x20, 0x0C, 0x56, 0x61, 0x80, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11];
        let expected = [0xA5, 0x24, 0xD4, 0xC1, 0xED, 0x36, 0xC7, 0x87, 0x2C, 0x55];
        assert_eq!(correction(&data, 10), expected);
    }

    #[test]
    fn every_version_has_the_room_the_standard_gives_it() {
        // Data codewords at level M for versions 1 to 10, 20, 30 and 40.
        let known = [(1, 16), (2, 28), (3, 44), (4, 64), (5, 86), (6, 108), (7, 124), (8, 154), (9, 182)];
        for (version, data) in known.into_iter().chain([(10, 216), (20, 669), (30, 1373), (40, 2334)]) {
            assert_eq!(room(version).1, data, "version {version}");
        }
        assert_eq!(room(40).0, 3706);
        assert_eq!(alignment_centres(7), [6, 22, 38]);
        assert_eq!(alignment_centres(32), [6, 34, 60, 86, 112, 138]);
        assert_eq!(alignment_centres(40), [6, 30, 58, 86, 114, 142, 170]);
    }

    #[test]
    fn a_code_grows_with_its_text_and_ends_somewhere() {
        let side = |length: usize| qr_code_for("a".repeat(length)).map(|code| code.side);
        assert_eq!(side(14).unwrap(), 21);
        assert_eq!(side(15).unwrap(), 25);
        // Links and keys stay well below 300 characters.
        assert_eq!(side(300).unwrap(), 69);
        assert_eq!(side(2331).unwrap(), 177);
        assert!(matches!(side(2332), Err(DriveError::InvalidArgument { .. })));
        let code = qr_code_for(String::new()).unwrap();
        assert_eq!(code.modules.len(), 21 * 21);
    }

    #[test]
    fn the_corners_and_the_format_are_where_readers_look_for_them() {
        let code = qr_code_for("otpauth://totp/OpsDesk%20Drive:me@example.com?secret=JBSWY3DPEHPK3PXP".to_string()).unwrap();
        let rows = rows(&code);
        let side = code.side as usize;
        for (x, y) in [(0, 0), (side - 7, 0), (0, side - 7)] {
            let finder: Vec<&str> = rows[y..y + 7].iter().map(|row| &row[x..x + 7]).collect();
            assert_eq!(finder, ["#######", "#.....#", "#.###.#", "#.###.#", "#.###.#", "#.....#", "#######"]);
        }
        assert_eq!(&rows[side - 8][8..9], "#");
        // Both copies of the format say the same.
        let at = |x: usize, y: usize| rows[y].as_bytes()[x] == b'#';
        let first: Vec<bool> = (0..15)
            .map(|bit| match bit {
                0..=5 => at(8, bit),
                6 => at(8, 7),
                7 => at(8, 8),
                8 => at(7, 8),
                _ => at(14 - bit, 8),
            })
            .collect();
        let second: Vec<bool> =
            (0..15).map(|bit| if bit < 8 { at(side - 1 - bit, 8) } else { at(8, side - 15 + bit) }).collect();
        assert_eq!(first, second);
    }

    #[test]
    fn the_format_of_each_mask_is_what_the_standard_lists() {
        let listed = [
            "101010000010010", "101000100100101", "101111001111100", "101101101001011", "100010111111001",
            "100000011001110", "100111110010111", "100101010100000",
        ];
        for (mask, expected) in listed.iter().enumerate() {
            let mut grid = Grid::new(1);
            grid.write_format(mask as u32);
            let side = grid.side;
            // The copy at the right and at the bottom, the highest bit first.
            let bits: String = (0..15)
                .rev()
                .map(|bit| if bit < 8 { (side - 1 - bit, 8) } else { (8, side - 15 + bit) })
                .map(|(x, y)| if grid.dark[y * side + x] { '1' } else { '0' })
                .collect();
            assert_eq!(&bits, expected, "mask {mask}");
        }
        // From version 7 on a code says which version it is.
        let grid = Grid::new(7);
        let version: String = (0..18)
            .rev()
            .map(|bit| if grid.dark[(bit / 3) * grid.side + grid.side - 11 + bit % 3] { '1' } else { '0' })
            .collect();
        assert_eq!(version, "000111110010010100");
    }
}
