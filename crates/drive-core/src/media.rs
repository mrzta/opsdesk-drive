//! What a file is, from its name, and when a photo was taken, from the photo.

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
    const MARK: &[u8] = b"Exif\0\0";
    let mark = start_of_file.windows(MARK.len()).position(|part| part == MARK)?;
    let tiff = Tiff::new(&start_of_file[mark + MARK.len()..])?;
    let first = tiff.u32(4)?;
    let taken = |tag| {
        let details = tiff.u32(tiff.entry(first, EXIF_DETAILS)?.checked_add(8)?)?;
        tiff.date(details, tag)
    };
    taken(DATE_TAKEN).or_else(|| taken(DATE_DIGITISED)).or_else(|| tiff.date(first, DATE_CHANGED))
}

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
    fn knows_photos_and_videos_by_name() {
        assert_eq!(mime_type_of("IMG_0001.HEIC"), "image/heic");
        assert_eq!(mime_type_of("a.b.mov"), "video/quicktime");
        assert_eq!(mime_type_of("README"), UNKNOWN_MIME_TYPE);
        assert_eq!(mime_type_of("archive."), UNKNOWN_MIME_TYPE);
    }
}
