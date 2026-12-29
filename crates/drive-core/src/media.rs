//! What a file is, from its name, and when a photo was taken, from the photo.

use std::io::{self, Cursor, Read, Seek, SeekFrom};

use crate::chunker::CHUNK_SIZE;

/// The kind of a file, for showing and opening it.
pub fn mime_type_of(name: &str) -> &'static str {
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    match extension.to_ascii_lowercase().as_str() {
        "txt" | "log" | "rs" | "toml" | "sql" | "ini" => "text/plain",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "avif" => "image/avif",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "3gp" => "video/3gpp",
        "avi" => "video/x-msvideo",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => UNKNOWN_MIME_TYPE,
    }
}

pub const UNKNOWN_MIME_TYPE: &str = "application/octet-stream";

/// When a photo was taken, from the details that cameras put near the start of JPEG and HEIC files.
/// In seconds since 1970 on the clock of the place where it was taken: photos rarely say which
/// time zone that was.
pub fn photo_taken_at(start_of_file: &[u8]) -> Option<i64> {
    photo_facts(&mut Cursor::new(start_of_file)).ok()?.taken_at
}

/// When a photo or video was taken, from what is in it or else from its name. None for other files.
/// Fails only if it cannot be read.
pub fn taken_at(file: &mut (impl Read + Seek), name: &str, mime_type: &str) -> io::Result<Option<i64>> {
    let named = date_in_name(name);
    if mime_type.starts_with("image/") {
        return Ok(photo_facts(file)?.taken_at.or(named));
    }
    if !mime_type.starts_with("video/") {
        return Ok(None);
    }
    Ok(match (video_recorded_at(file)?, named) {
        // The video says it in UTC, and the name on the clock of the place, which gives the right day.
        (Some(utc), Some(named)) if named % DAY != 0 && (utc - named).abs() <= FARTHEST_ZONE => Some(named),
        (recorded, named) => recorded.or(named),
    })
}

const DAY: i64 = 86_400;
const FARTHEST_ZONE: i64 = 14 * 3600;

/// Whether a date can be that of a photo: from 1900 to 2199. Others are mistakes, and could end an app.
pub fn is_likely_date(seconds: i64) -> bool {
    (-2_208_988_800..7_258_118_400).contains(&seconds)
}

/// The date in a name such as IMG_20261227_181500.jpg, PXL_20261227_181500123.mp4,
/// Screenshot_2026-12-27-18-15-00.png or IMG-20261227-WA0001.jpg, on the clock of the device.
pub fn date_in_name(name: &str) -> Option<i64> {
    let bytes = name.as_bytes();
    let digits = |from: usize, len: usize| -> Option<i64> {
        let part = bytes.get(from..from + len)?;
        part.iter().try_fold(0i64, |sum, b| b.is_ascii_digit().then(|| sum * 10 + i64::from(b - b'0')))
    };
    let digit_at = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
    let gap = |at: usize| usize::from(bytes.get(at).is_some_and(|b| b"-_. ".contains(b)));
    (0..bytes.len()).find_map(|start| {
        if start > 0 && digit_at(start - 1) {
            return None;
        }
        let year = digits(start, 4).filter(|year| (1900..2100).contains(year))?;
        let between = gap(start + 4);
        let month_at = start + 4 + between;
        let month = digits(month_at, 2).filter(|month| (1..=12).contains(month))?;
        // Either between all of them or between none.
        if between == 1 && bytes.get(month_at + 2) != bytes.get(start + 4) {
            return None;
        }
        let day_at = month_at + 2 + between;
        let day = digits(day_at, 2).filter(|day| (1..=days_in(year, month)).contains(day))?;
        let end = day_at + 2;
        let midnight = days_since_1970(year, month, day) * 86_400;
        // Longer numbers are something else, unless the time follows at once.
        let time = |at: usize| {
            let hour = digits(at, 2).filter(|hour| *hour < 24)?;
            let at = at + 2 + gap(at + 2);
            let minute = digits(at, 2).filter(|minute| *minute < 60)?;
            let at = at + 2 + gap(at + 2);
            let second = digits(at, 2).filter(|second| *second < 60)?;
            Some(hour * 3600 + minute * 60 + second)
        };
        match digit_at(end) {
            true => time(end).map(|time| midnight + time),
            false => Some(midnight + time(end + gap(end)).unwrap_or(0)),
        }
    })
}

fn days_in(year: i64, month: i64) -> i64 {
    let (next_year, next) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    days_since_1970(next_year, next, 1) - days_since_1970(year, month, 1)
}

/// When an MP4 or QuickTime video was recorded, in seconds since 1970 in UTC. Reads only the few
/// places where that is, which may be at the end of the file.
pub fn video_recorded_at(video: &mut (impl Read + Seek)) -> io::Result<Option<i64>> {
    let end = video.seek(SeekFrom::End(0))?;
    let Some((at, size)) = find_box(video, 0, end, *b"moov")? else { return Ok(None) };
    let Some((at, size)) = find_box(video, at, at + size, *b"mvhd")? else { return Ok(None) };
    let head = read_part(video, at, size.min(12))?;
    let since_1904 = || {
        let date = head.get(4..)?;
        match head[0] {
            1 => date.first_chunk().map(|date| u64::from_be_bytes(*date)),
            _ => date.first_chunk().map(|date| u32::from_be_bytes(*date).into()),
        }
    };
    // Many programs write nothing here, which would be 1904.
    Ok(since_1904()
        .and_then(|seconds| i64::try_from(seconds).ok()?.checked_sub(SECONDS_FROM_1904_TO_1970))
        .filter(|seconds| *seconds > 0 && is_likely_date(*seconds)))
}

fn read_part(file: &mut (impl Read + Seek), at: u64, size: u64) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(at))?;
    let mut part = Vec::new();
    file.take(size).read_to_end(&mut part)?;
    Ok(part)
}

const SECONDS_FROM_1904_TO_1970: i64 = 2_082_844_800;
/// A real video has far fewer parts on its outside.
const MOST_BOXES: usize = 1000;

/// Where the contents of a box start and how long they are, among the boxes in a part of a file.
fn find_box(
    file: &mut (impl Read + Seek),
    mut at: u64,
    end: u64,
    wanted: [u8; 4],
) -> io::Result<Option<(u64, u64)>> {
    for _ in 0..MOST_BOXES {
        if at.saturating_add(8) > end {
            break;
        }
        let head = read_part(file, at, 16)?;
        let Some(short) = head.first_chunk::<8>() else { break };
        let (size, header) = match u32::from_be_bytes([short[0], short[1], short[2], short[3]]) {
            // Up to the end.
            0 => (end - at, 8),
            1 => match head[8..].first_chunk() {
                Some(long) => (u64::from_be_bytes(*long), 16),
                None => break,
            },
            size => (size.into(), 8),
        };
        let next = at.saturating_add(size);
        if size < header || next > end {
            break;
        }
        if short[4..] == wanted {
            return Ok(Some((at + header, size - header)));
        }
        at = next;
    }
    Ok(None)
}

/// The details in a HEIC or AVIF file, which has a list of its parts and where they are.
fn heif_details(file: &mut (impl Read + Seek)) -> io::Result<Option<Vec<u8>>> {
    let whole = file.seek(SeekFrom::End(0))?;
    let Some((meta, size)) = find_box(file, 0, whole, *b"meta")? else { return Ok(None) };
    // After a version.
    let (parts, end) = (meta + 4, meta + size);
    let Some((at, size)) = find_box(file, parts, end, *b"iinf")? else { return Ok(None) };
    let names = read_part(file, at, size.min(LONGEST_LIST))?;
    let Some(id) = heif_item(&names, b"Exif") else { return Ok(None) };
    let Some((at, size)) = find_box(file, parts, end, *b"iloc")? else { return Ok(None) };
    let places = read_part(file, at, size.min(LONGEST_LIST))?;
    let Some((in_list, at, size)) = heif_place(&places, id) else { return Ok(None) };
    let from = match in_list {
        false => 0,
        true => match find_box(file, parts, end, *b"idat")? {
            Some((at, _)) => at,
            None => return Ok(None),
        },
    };
    let at = from.saturating_add(at);
    // Behind the end, there is nothing to look for.
    if at >= whole {
        return Ok(None);
    }
    read_part(file, at, size.min(LONGEST_LIST)).map(Some)
}

const LONGEST_LIST: u64 = 1024 * 1024;

/// Reads numbers of different lengths one after the other.
struct Numbers<'a>(&'a [u8]);

impl Numbers<'_> {
    fn next(&mut self, bytes: usize) -> Option<u64> {
        let (number, rest) = self.0.split_at_checked(bytes)?;
        self.0 = rest;
        Some(number.iter().fold(0, |sum, byte| sum << 8 | u64::from(*byte)))
    }
}

/// The number of the first part of this kind, from the list of parts.
fn heif_item(list: &[u8], kind: &[u8; 4]) -> Option<u64> {
    let mut list = Numbers(list);
    let version = list.next(1)?;
    list.next(3)?;
    list.next(if version == 0 { 2 } else { 4 })?;
    loop {
        let size = usize::try_from(list.next(4)?).ok()?.checked_sub(4)?;
        let (entry, rest) = list.0.split_at_checked(size)?;
        list.0 = rest;
        let mut entry = Numbers(entry.strip_prefix(b"infe")?);
        let version = entry.next(1)?;
        entry.next(3)?;
        let id = entry.next(if version == 3 { 4 } else { 2 })?;
        entry.next(2)?;
        if version >= 2 && entry.0.starts_with(kind) {
            return Some(id);
        }
    }
}

/// Where the part with this number is: whether it is in the list's own data, its start and its length.
fn heif_place(list: &[u8], wanted: u64) -> Option<(bool, u64, u64)> {
    let mut list = Numbers(list);
    let version = list.next(1)?;
    list.next(3)?;
    let sizes = list.next(2)?;
    let size = |shift: u32| (sizes >> shift & 15) as usize;
    let (start, length, base, index) = (size(12), size(8), size(4), size(0));
    let wide = if version < 2 { 2 } else { 4 };
    // Such places take no room in the list, so there could be billions of them.
    if start + length == 0 {
        return None;
    }
    for _ in 0..list.next(wide)? {
        let id = list.next(wide)?;
        let method = if version == 0 { 0 } else { list.next(2)? & 15 };
        list.next(2)?;
        let from = list.next(base)?;
        let mut found = None;
        for _ in 0..list.next(2)? {
            if version > 0 {
                list.next(index)?;
            }
            let (at, size) = (list.next(start)?, list.next(length)?);
            // Details are never in several pieces.
            found = found.or(Some((from.checked_add(at)?, size)));
        }
        if id == wanted {
            return found.filter(|_| method < 2).map(|(at, size)| (method == 1, at, size));
        }
    }
    None
}

/// What a photo says about itself.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PhotoFacts {
    pub taken_at: Option<i64>,
    /// Such as `Samsung SM-S942B`.
    pub camera: Option<String>,
    /// Seconds that the light came in.
    pub exposure: Option<f64>,
    pub aperture: Option<f64>,
    pub iso: Option<u32>,
    pub focal_length: Option<f64>,
    /// North and east of the middle, in degrees.
    pub place: Option<(f64, f64)>,
}

/// Reads them from a JPEG, HEIC or similar file, of which it fetches the start and little more. Fails
/// only if the file cannot be read.
pub fn photo_facts(photo: &mut (impl Read + Seek)) -> io::Result<PhotoFacts> {
    let start = read_part(photo, 0, CHUNK_SIZE as u64)?;
    if start.get(4..8) == Some(b"ftyp")
        && let Some(details) = heif_details(photo)?
        && let Some(tiff) = find_tiff(&details)
    {
        return Ok(facts(&tiff));
    }
    Ok(find_tiff(&start).map(|tiff| facts(&tiff)).unwrap_or_default())
}

/// The first mark that really has details behind it. The word is also in the list of parts of a HEIC file.
/// In such a file, the details may come without it, after four bytes.
fn find_tiff(bytes: &[u8]) -> Option<Tiff<'_>> {
    bytes
        .windows(EXIF_MARK.len())
        .enumerate()
        .filter(|(_, part)| *part == EXIF_MARK)
        .find_map(|(at, _)| Tiff::new(&bytes[at + EXIF_MARK.len()..]))
        .or_else(|| Tiff::new(bytes.get(4..)?))
}

fn facts(tiff: &Tiff) -> PhotoFacts {
    let Some(first) = tiff.u32(4) else { return PhotoFacts::default() };
    let list = |tag| tiff.u32(tiff.entry(first, tag)?.checked_add(8)?);
    let details = list(EXIF_DETAILS);
    let taken = |tag| details.and_then(|list| tiff.date(list, tag));
    let maker = tiff.text(first, 0x010f);
    let model = tiff.text(first, 0x0110);
    // Many models start with the name of their maker.
    let camera = match (maker, model) {
        (Some(maker), Some(model)) if !model.to_lowercase().starts_with(&maker.to_lowercase()) => {
            Some(format!("{maker} {model}"))
        }
        (maker, model) => model.or(maker),
    };
    let number = |tag| {
        details.and_then(|list| tiff.ratios::<1>(list, tag)).map(|[n]| n).filter(|n| *n > 0.0)
    };
    PhotoFacts {
        taken_at: taken(DATE_TAKEN)
            .or_else(|| taken(DATE_DIGITISED))
            .or_else(|| tiff.date(first, DATE_CHANGED)),
        camera,
        exposure: number(0x829a),
        aperture: number(0x829d),
        iso: details.and_then(|list| tiff.short(list, 0x8827)).map(u32::from).filter(|iso| *iso > 0),
        focal_length: number(0x920a),
        place: list(0x8825).and_then(|gps| tiff.place(gps)),
    }
}

const EXIF_MARK: &[u8] = b"Exif\0\0";
const EXIF_DETAILS: u16 = 0x8769;
const DATE_TAKEN: u16 = 0x9003;
const DATE_DIGITISED: u16 = 0x9004;
const DATE_CHANGED: u16 = 0x0132;

/// The list of numbered entries that Exif details are in. Positions count from its start.
struct Tiff<'a> {
    bytes: &'a [u8],
    little_endian: bool,
}

impl<'a> Tiff<'a> {
    fn new(bytes: &'a [u8]) -> Option<Self> {
        let little_endian = match bytes.get(..4)? {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        Some(Self { bytes, little_endian })
    }

    fn part<const N: usize>(&self, at: u32) -> Option<[u8; N]> {
        self.bytes.get(at as usize..)?.first_chunk().copied()
    }

    fn u16(&self, at: u32) -> Option<u16> {
        let bytes = self.part(at)?;
        Some(if self.little_endian { u16::from_le_bytes(bytes) } else { u16::from_be_bytes(bytes) })
    }

    fn u32(&self, at: u32) -> Option<u32> {
        let bytes = self.part(at)?;
        Some(if self.little_endian { u32::from_le_bytes(bytes) } else { u32::from_be_bytes(bytes) })
    }

    /// Where the entry with this number is, in the list at `list`.
    fn entry(&self, list: u32, tag: u16) -> Option<u32> {
        let count = u32::from(self.u16(list)?);
        (0..count)
            .map(|i| list.checked_add(2 + i * 12))
            .find(|at| at.is_some_and(|at| self.u16(at) == Some(tag)))?
    }

    /// The first number of an entry with short ones.
    fn short(&self, list: u32, tag: u16) -> Option<u16> {
        self.u16(self.entry(list, tag)?.checked_add(8)?)
    }

    /// An entry of words. Up to four bytes are in the entry itself.
    fn text(&self, list: u32, tag: u16) -> Option<String> {
        let entry = self.entry(list, tag)?;
        let length = self.u32(entry.checked_add(4)?)?.min(200);
        let at = entry.checked_add(8)?;
        let at = if length <= 4 { at } else { self.u32(at)? } as usize;
        let bytes = self.bytes.get(at..at.checked_add(length as usize)?)?;
        let text = String::from_utf8_lossy(bytes.split(|b| *b == 0).next()?);
        let text: String = text.trim().chars().filter(|c| !c.is_control()).collect();
        (!text.is_empty()).then_some(text)
    }

    /// An entry of `N` numbers that are each written as a fraction.
    fn ratios<const N: usize>(&self, list: u32, tag: u16) -> Option<[f64; N]> {
        let entry = self.entry(list, tag)?;
        if (self.u32(entry.checked_add(4)?)? as usize) < N {
            return None;
        }
        let at = self.u32(entry.checked_add(8)?)?;
        let mut numbers = [0.0; N];
        for (i, number) in numbers.iter_mut().enumerate() {
            let at = at.checked_add(8 * i as u32)?;
            let (over, under) = (self.u32(at)?, self.u32(at.checked_add(4)?)?);
            if under == 0 {
                return None;
            }
            *number = f64::from(over) / f64::from(under);
        }
        Some(numbers)
    }

    /// Where a photo was taken, from its list about that.
    fn place(&self, list: u32) -> Option<(f64, f64)> {
        let degrees = |number, side, other: u8, most: f64| {
            let [degrees, minutes, seconds] = self.ratios::<3>(list, number)?;
            let at = degrees + minutes / 60.0 + seconds / 3600.0;
            let side = *self.bytes.get(self.entry(list, side)?.checked_add(8)? as usize)?;
            (at <= most).then_some(if side == other { -at } else { at })
        };
        let place = (degrees(2, 1, b'S', 90.0)?, degrees(4, 3, b'W', 180.0)?);
        // What cameras write that do not know.
        (place != (0.0, 0.0)).then_some(place)
    }

    /// An entry such as `2026:12:27 18:15:00`.
    fn date(&self, list: u32, tag: u16) -> Option<i64> {
        let text: [u8; 19] = self.part(self.u32(self.entry(list, tag)?.checked_add(8)?)?)?;
        let number = |from: usize, len: usize| {
            text[from..from + len].iter().try_fold(0i64, |sum, digit| {
                digit.is_ascii_digit().then(|| sum * 10 + i64::from(digit - b'0'))
            })
        };
        let (year, month, day) = (number(0, 4)?, number(5, 2)?, number(8, 2)?);
        let (hour, minute, second) = (number(11, 2)?, number(14, 2)?, number(17, 2)?);
        let real = (1900..=2200).contains(&year)
            && (1..=12).contains(&month)
            && (1..=31).contains(&day)
            && hour < 24
            && minute < 60
            && second <= 60;
        real.then(|| days_since_1970(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second)
    }
}

/// Counts from March, so that a leap day is the last day of its year.
fn days_since_1970(year: i64, month: i64, day: i64) -> i64 {
    let (year, month) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days = year * 365 + year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400);
    days + (month * 153 + 2) / 5 + day - 1 - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JPEG's start with one list and the details behind it, as cameras write it.
    fn photo(little_endian: bool, tag: u16, date: &str) -> Vec<u8> {
        let short = |n: u16| if little_endian { n.to_le_bytes() } else { n.to_be_bytes() };
        let long = |n: u32| if little_endian { n.to_le_bytes() } else { n.to_be_bytes() };
        let entry = |tag: u16, kind: u16, count: u32, value: u32| {
            [&short(tag)[..], &short(kind), &long(count), &long(value)].concat()
        };
        let mut tiff = if little_endian { b"II*\0".to_vec() } else { b"MM\0*".to_vec() };
        tiff.extend(long(8));
        // At 8, two entries and the end: 2 + 24 + 4 bytes.
        tiff.extend(short(2));
        tiff.extend(entry(0x0112, 3, 1, 6));
        tiff.extend(entry(EXIF_DETAILS, 4, 1, 38));
        tiff.extend(long(0));
        // At 38, one entry and the end: 2 + 12 + 4 bytes.
        tiff.extend(short(1));
        tiff.extend(entry(tag, 2, 20, 56));
        tiff.extend(long(0));
        tiff.extend(date.as_bytes());
        tiff.push(0);
        [&b"\xff\xd8\xff\xe1\x00\x70Exif\0\0"[..], &tiff, b"picture"].concat()
    }

    #[test]
    fn reads_when_a_photo_was_taken() {
        for little_endian in [true, false] {
            let bytes = photo(little_endian, DATE_TAKEN, "2026:12:27 18:15:09");
            assert_eq!(photo_taken_at(&bytes), Some(1_798_395_309));
            // Cut off anywhere, it is a photo without a date and nothing worse.
            for end in 0..bytes.len() {
                let _ = photo_taken_at(&bytes[..end]);
            }
        }
        let on = |date: &str| photo_taken_at(&photo(true, DATE_DIGITISED, date));
        assert_eq!(on("1970:01:01 00:00:00"), Some(0));
        assert_eq!(on("2024:02:29 12:00:00"), Some(1_709_208_000));
        assert_eq!(on("1969:12:31 23:59:59"), Some(-1));
        for wrong in ["0000:00:00 00:00:00", "2026:13:01 00:00:00", "    :  :     :  :  "] {
            assert_eq!(on(wrong), None, "{wrong}");
        }
        assert_eq!(photo_taken_at(&photo(true, 0x9999, "2026:12:27 18:15:09")), None);
        assert_eq!(photo_taken_at(b"no photo at all"), None);
    }

    #[test]
    fn reads_dates_in_names() {
        let evening = Some(1_798_395_300);
        let midnight = Some(1_798_329_600);
        for (name, expected) in [
            ("IMG_20261227_181500.jpg", evening),
            ("20261227_181500.jpg", evening),
            ("PXL_20261227_181500123.mp4", evening),
            ("Screenshot_20261227-181500_Chrome.png", evening),
            ("Screenshot_2026-12-27-18-15-00.png", evening),
            ("2026-12-27 18.15.00.jpg", evening),
            ("20261227181500.jpg", evening),
            ("IMG-20261227-WA0001.jpg", midnight),
            ("VID-20261227-WA0007.mp4", midnight),
            ("2026_12_27.jpg", midnight),
            ("party 2026-12-27 (3).jpg", midnight),
            ("20261327.jpg", None),
            ("20260230.jpg", None),
            ("2026-1227.jpg", None),
            ("IMG_1234.jpg", None),
            ("4820261227.jpg", None),
            ("202612271.jpg", None),
            ("photo.jpg", None),
            ("", None),
            ("\u{fc}20261227.jpg", midnight),
        ] {
            assert_eq!(date_in_name(name), expected, "{name}");
        }
    }

    fn mp4_box(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
        [&(contents.len() as u32 + 8).to_be_bytes()[..], kind, contents].concat()
    }

    #[test]
    fn reads_when_a_video_was_recorded() {
        let at = 1_798_395_300i64 + SECONDS_FROM_1904_TO_1970;
        let short = [&[0u8; 4][..], &(at as u32).to_be_bytes(), &[0; 12]].concat();
        let long = [&[1u8, 0, 0, 0][..], &at.to_be_bytes(), &[0; 12]].concat();
        let read = |video: &[u8]| video_recorded_at(&mut Cursor::new(video)).unwrap();
        for header in [&short, &long] {
            let moov = mp4_box(b"moov", &[mp4_box(b"udta", b"x"), mp4_box(b"mvhd", header)].concat());
            // Phones write it after the pictures, others before.
            let (kind, data) = (mp4_box(b"ftyp", b"isom"), mp4_box(b"mdat", &[7; 5000]));
            for video in [[&kind[..], &data, &moov].concat(), [&kind[..], &moov, &data].concat()] {
                assert_eq!(read(&video), Some(1_798_395_300));
                for end in 0..video.len() {
                    let _ = read(&video[..end]);
                }
            }
        }
        let never = mp4_box(b"moov", &mp4_box(b"mvhd", &[0; 20]));
        assert_eq!(read(&never), None);
        assert_eq!(read(b"\0\0\0\0moov"), None);
        assert_eq!(read(&[0; 64]), None);
        assert_eq!(read(b"not a video at all, but long enough"), None);
    }

    #[test]
    fn reads_what_a_photo_says() {
        let long = |n: u32| n.to_le_bytes();
        let entry = |tag: u16, kind: u16, count: u32, value: [u8; 4]| {
            [&tag.to_le_bytes()[..], &kind.to_le_bytes(), &count.to_le_bytes(), &value].concat()
        };
        let ratio = |over: u32, under: u32| [long(over), long(under)].concat();
        // The lists first, and what does not fit in them from 200 on.
        let mut data = Vec::new();
        let mut put = |bytes: &[u8]| {
            let at = 200 + data.len() as u32;
            data.extend_from_slice(bytes);
            long(at)
        };
        let (maker, model) = (put(b"Samsung\0"), put(b"SM-S942B\0"));
        let (time, light, length) = (put(&ratio(1, 125)), put(&ratio(18, 10)), put(&ratio(63, 10)));
        let north = put(&[ratio(51, 1), ratio(30, 1), ratio(0, 1)].concat());
        let west = put(&[ratio(0, 1), ratio(7, 1), ratio(30, 1)].concat());
        let list = |entries: &[Vec<u8>]| {
            [&(entries.len() as u16).to_le_bytes()[..], &entries.concat(), &long(0)].concat()
        };
        let first = list(&[
            entry(0x010f, 2, 8, maker),
            entry(0x0110, 2, 9, model),
            entry(EXIF_DETAILS, 4, 1, long(62)),
            entry(0x8825, 4, 1, long(116)),
        ]);
        assert_eq!(8 + first.len(), 62);
        let details = list(&[
            entry(0x829a, 5, 1, time),
            entry(0x829d, 5, 1, light),
            entry(0x8827, 3, 1, [200, 0, 0, 0]),
            entry(0x920a, 5, 1, length),
        ]);
        assert_eq!(62 + details.len(), 116);
        let gps = list(&[
            entry(1, 2, 2, *b"N\0\0\0"),
            entry(2, 5, 3, north),
            entry(3, 2, 2, *b"W\0\0\0"),
            entry(4, 5, 3, west),
        ]);
        let mut tiff = [&b"II*\0"[..], &long(8), &first, &details, &gps].concat();
        tiff.resize(200, 0);
        tiff.extend(&data);
        let photo = [&b"\xff\xd8\xff\xe1\x01\x00Exif\0\0"[..], &tiff].concat();
        let photo_facts = |photo: &[u8]| photo_facts(&mut Cursor::new(photo)).unwrap();
        let facts = photo_facts(&photo);
        assert_eq!(facts.camera.as_deref(), Some("Samsung SM-S942B"));
        assert_eq!((facts.exposure, facts.aperture), (Some(0.008), Some(1.8)));
        assert_eq!((facts.iso, facts.focal_length), (Some(200), Some(6.3)));
        let (lat, lon) = facts.place.unwrap();
        assert!((lat - 51.5).abs() < 1e-9 && (lon + 0.125).abs() < 1e-9, "{lat} {lon}");
        for end in 0..photo.len() {
            let _ = photo_facts(&photo[..end]);
        }
        assert_eq!(photo_facts(b"no photo"), PhotoFacts::default());
    }

    /// As phones write it: a list of parts, where the details are, and the details far into the file.
    fn heic(details: &[u8], far: usize, version: u8) -> Vec<u8> {
        let full = |version: u8, rest: &[u8]| [&[version, 0, 0, 0][..], rest].concat();
        let entry = |id: u16, kind: &[u8]| {
            mp4_box(b"infe", &full(2, &[&id.to_be_bytes()[..], &[0, 0], kind, &[0]].concat()))
        };
        let names = [&2u16.to_be_bytes()[..], &entry(1, b"hvc1"), &entry(2, b"Exif")].concat();
        let place = |id: u16, at: u32, size: u32| {
            let method: &[u8] = if version == 0 { &[] } else { &[0, 0] };
            [&id.to_be_bytes()[..], method, &[0, 0, 0, 1], &at.to_be_bytes(), &size.to_be_bytes()].concat()
        };
        let whole = |at: u32| {
            let places =
                [&[0x44, 0, 0, 2][..], &place(1, 0, 9), &place(2, at, details.len() as u32)].concat();
            let meta = [
                mp4_box(b"iinf", &full(0, &names)),
                mp4_box(b"iloc", &full(version, &places)),
            ];
            [mp4_box(b"ftyp", b"heic"), mp4_box(b"meta", &full(0, &meta.concat()))].concat()
        };
        let at = whole(0).len() + 8 + far;
        [whole(at as u32), mp4_box(b"mdat", &[&vec![0x11; far], details].concat())].concat()
    }

    #[test]
    fn reads_heic_photos_where_their_list_says() {
        let jpeg = photo(true, DATE_TAKEN, "2026:12:27 18:15:00");
        let tiff = &jpeg[jpeg.windows(6).position(|part| part == EXIF_MARK).unwrap() + 6..];
        let with_mark = [&6u32.to_be_bytes()[..], EXIF_MARK, tiff].concat();
        let without = [&0u32.to_be_bytes()[..], tiff].concat();
        for details in [&with_mark, &without] {
            for (far, version) in [(0, 0), (5000, 1), (3 << 20, 1)] {
                let file = heic(details, far, version);
                let facts = photo_facts(&mut Cursor::new(&file)).unwrap();
                assert_eq!(facts.taken_at, Some(1_798_395_300), "{far} {version}");
                // Cut or damaged ones say nothing, or what they still can.
                for end in (0..file.len().min(400)).chain([file.len() - 3]) {
                    let _ = photo_facts(&mut Cursor::new(&file[..end])).unwrap();
                }
                for at in 0..file.len().min(300) {
                    let mut bad = file.clone();
                    bad[at] ^= 0xff;
                    let _ = photo_facts(&mut Cursor::new(&bad)).unwrap();
                }
            }
        }
        // A place behind the end of any file, in a real one, which refuses to look there.
        let mut far = heic(&with_mark, 0, 1);
        let at = far.windows(4).position(|part| part == b"iloc").unwrap();
        far[at + 4 + 4] = 0x88;
        let path = std::env::temp_dir().join(format!("opsdesk-{}.heic", uuid::Uuid::new_v4()));
        std::fs::write(&path, &far).unwrap();
        let read = photo_facts(&mut std::fs::File::open(&path).unwrap());
        std::fs::remove_file(path).unwrap();
        assert!(read.is_ok());

        // The sync only has the first piece, which is enough for most.
        assert_eq!(photo_taken_at(&heic(&with_mark, 5000, 1)), Some(1_798_395_300));
    }

    #[test]
    fn a_video_gets_the_day_of_its_place() {
        let video = |utc: i64| {
            let date = ((utc + SECONDS_FROM_1904_TO_1970) as u32).to_be_bytes();
            let head = [&[0u8; 4][..], &date, &[0; 12]].concat();
            Cursor::new(mp4_box(b"moov", &mp4_box(b"mvhd", &head)))
        };
        let evening = date_in_name("VID_20261231_180000.mp4").unwrap();
        let of = |utc, name: &str| taken_at(&mut video(utc), name, "video/mp4").unwrap();
        // In California it is already the next year in UTC.
        assert_eq!(of(evening + 8 * 3600, "VID_20261231_180000.mp4"), Some(evening));
        assert_eq!(of(evening + 8 * 3600, "clip.mp4"), Some(evening + 8 * 3600));
        // A name from another day, or without a time, is about something else.
        assert_eq!(of(evening - 40 * 3600, "VID_20261231_180000.mp4"), Some(evening - 40 * 3600));
        assert_eq!(of(evening, "VID-20261231-WA0001.mp4"), Some(evening));
        assert_eq!(taken_at(&mut video(5), "a.pdf", "application/pdf").unwrap(), None);
        // Nobody recorded that.
        let endless = [&[1u8, 0, 0, 0][..], &[0x7f; 8], &[0; 12]].concat();
        let endless = mp4_box(b"moov", &mp4_box(b"mvhd", &endless));
        assert_eq!(video_recorded_at(&mut Cursor::new(endless)).unwrap(), None);
    }

    #[test]
    fn knows_photos_and_videos_by_name() {
        assert_eq!(mime_type_of("IMG_0001.HEIC"), "image/heic");
        assert_eq!(mime_type_of("a.b.mov"), "video/quicktime");
        assert_eq!(mime_type_of("README"), UNKNOWN_MIME_TYPE);
        assert_eq!(mime_type_of("archive."), UNKNOWN_MIME_TYPE);
    }
}
