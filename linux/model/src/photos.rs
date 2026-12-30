//! The photos and videos of the drive in order. The Android and Windows apps do the same.

use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

use drive_ffi::NodeSummary;

pub type Photo = Arc<NodeSummary>;

const SECONDS_OF_A_DAY: i64 = 86_400;

pub fn is_video(node: &NodeSummary) -> bool {
    node.mime_type.starts_with("video/")
}

/// Also those that this computer cannot show, such as raw files of a camera. An SVG is a drawing, and
/// could hold scripts.
pub fn belongs(node: &NodeSummary) -> bool {
    !node.is_dir
        && node.mime_type != "image/svg+xml"
        && (is_video(node) || node.mime_type.starts_with("image/"))
}

/// A day on the calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl Date {
    /// From the days since 1970, by the usual calendar. A year begins in March here, so that the day
    /// that some years have more is the last one.
    pub fn from_days(days: i64) -> Self {
        let days = days + 719_468;
        let era = days.div_euclid(146_097);
        let of_era = days.rem_euclid(146_097);
        let year = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
        let of_year = of_era - (365 * year + year / 4 - year / 100);
        let month = (5 * of_year + 2) / 153;
        let day = of_year - (153 * month + 2) / 5 + 1;
        let month = if month < 10 { month + 3 } else { month - 9 };
        let year = year + era * 400 + i64::from(month <= 2);
        // All of these are small. A date that no calendar has any more ends at its last year.
        Self {
            year: i32::try_from(year).unwrap_or(i32::MAX),
            month: u8::try_from(month).unwrap_or(1),
            day: u8::try_from(day).unwrap_or(1),
        }
    }
}

/// The photos of one day, the newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Day {
    /// Since 1970.
    pub number: i64,
    pub photos: Vec<Photo>,
}

impl Day {
    pub fn date(&self) -> Date {
        Date::from_days(self.number)
    }
}

/// By day, the newest first. `day_here` tells which day it was here at a moment, in days since 1970.
pub fn days_of<'a>(
    nodes: impl IntoIterator<Item = &'a Photo>,
    today: i64,
    day_here: impl Fn(i64) -> i64,
) -> Vec<Day> {
    let mut days: BTreeMap<i64, Vec<Photo>> = BTreeMap::new();
    for photo in nodes {
        // A clock that was wrong is no reason to show a picture above all others for years.
        let said = photo.dated_at.map(|at| at.div_euclid(SECONDS_OF_A_DAY)).filter(|day| *day <= today + 1);
        // If nothing says when it was taken, the day it came into the drive.
        let day = said.unwrap_or_else(|| day_here(photo.added_at));
        days.entry(day).or_default().push(photo.clone());
    }
    let mut days: Vec<Day> =
        days.into_iter().rev().map(|(number, photos)| Day { number, photos }).collect();
    for day in &mut days {
        // Those that do not say when come after the others of their day.
        day.photos.sort_by(|a, b| {
            let when = |photo: &Photo| photo.dated_at.unwrap_or(i64::MIN);
            when(b).cmp(&when(a)).then_with(|| b.name.cmp(&a.name)).then_with(|| a.node_id.cmp(&b.node_id))
        });
    }
    days
}

/// All of one list, in the order on screen.
pub fn photos_in(days: &[Day]) -> impl Iterator<Item = &Photo> {
    days.iter().flat_map(|day| &day.photos)
}

/// Photos of this day in an earlier year.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Memory {
    pub years: i32,
    pub photos: Vec<Photo>,
}

impl Memory {
    pub fn title(&self) -> String {
        if self.years == 1 { "1 year ago".to_string() } else { format!("{} years ago", self.years) }
    }
}

pub fn memories_of(days: &[Day], today: i64) -> Vec<Memory> {
    let now = Date::from_days(today);
    days.iter()
        .filter_map(|day| {
            let then = day.date();
            let same_day = (then.month, then.day) == (now.month, now.day) && then.year < now.year;
            // Not those that only came into the drive on this day.
            let photos: Vec<Photo> =
                day.photos.iter().filter(|photo| photo.dated_at.is_some()).cloned().collect();
            (same_day && !photos.is_empty()).then(|| Memory { years: now.year - then.year, photos })
        })
        .collect()
}

/// The name of a day above its photos. Short days share a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    pub number: i64,
    /// The ids of its photos, to select all of them.
    pub photos: Vec<String>,
    /// Where its photos begin, and how many columns they have.
    pub column: usize,
    pub span: usize,
}

/// A line of the page, from top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Memories(Vec<Memory>),
    Month { year: i32, month: u8 },
    Days(Vec<Heading>),
    /// As many as fit next to each other.
    Photos(Vec<Photo>),
}

/// With small pictures, days would mostly be gaps, so there are `only_months`.
pub fn lines_of(days: &[Day], memories: Vec<Memory>, columns: usize, only_months: bool) -> Vec<Line> {
    let columns = columns.max(1);
    let mut lines = Vec::new();
    if !memories.is_empty() {
        lines.push(Line::Memories(memories));
    }
    let months = days.chunk_by(|a, b| {
        let (a, b) = (a.date(), b.date());
        (a.year, a.month) == (b.year, b.month)
    });
    for month in months {
        let date = month[0].date();
        lines.push(Line::Month { year: date.year, month: date.month });
        if only_months {
            let all: Vec<Photo> = photos_in(month).cloned().collect();
            lines.extend(all.chunks(columns).map(|some| Line::Photos(some.to_vec())));
            continue;
        }
        let mut rest = month;
        while !rest.is_empty() {
            // As many days as fit into one line with all their photos. A longer one is on its own.
            let mut used = 0;
            let fitting = rest.iter().take_while(|day| {
                used += day.photos.len();
                used <= columns
            });
            let (now, later) = rest.split_at(fitting.count().max(1));
            rest = later;
            let mut column = 0;
            let mut headings: Vec<Heading> = Vec::new();
            for day in now {
                let photos: Vec<String> = day.photos.iter().map(|photo| photo.node_id.clone()).collect();
                let span = photos.len().min(columns);
                headings.push(Heading { number: day.number, photos, column, span });
                column += span;
            }
            // The last one has the room to the end of the line for its name.
            if let Some(last) = headings.last_mut() {
                last.span = columns - last.column;
            }
            lines.push(Line::Days(headings));
            let all: Vec<Photo> = photos_in(now).cloned().collect();
            lines.extend(all.chunks(columns).map(|some| Line::Photos(some.to_vec())));
        }
    }
    lines
}

/// The years from the newest to the oldest, and the line where each begins.
pub fn years_in(lines: &[Line]) -> Vec<(i32, usize)> {
    let mut years: Vec<(i32, usize)> = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        if let Line::Month { year, .. } = line
            && years.last().is_none_or(|(last, _)| last != year)
        {
            years.push((*year, at));
        }
    }
    years
}

/// Photos that belong together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Album {
    pub name: String,
    /// Made by a person, as a name in the photos' own sealed details. The others the app finds by itself.
    pub own: bool,
    pub photos: Vec<Photo>,
}

impl Album {
    /// A photo is there at once, while a video may have no picture yet.
    pub fn cover(&self) -> Option<&Photo> {
        self.photos.iter().find(|photo| !is_video(photo)).or(self.photos.first())
    }
}

/// Those that the app finds by itself come first, then the person's own by name.
pub fn albums_of(days: &[Day]) -> Vec<Album> {
    type Test = fn(&NodeSummary) -> bool;
    let found: [(&str, Test); 4] = [
        ("Starred", |photo| photo.starred),
        ("Videos", is_video),
        ("Screenshots", |photo| photo.name.to_lowercase().starts_with("screenshot")),
        ("WhatsApp", |photo| is_from_whatsapp(&photo.name)),
    ];
    let mut albums: Vec<Album> = found
        .into_iter()
        .map(|(name, test)| Album {
            name: name.to_string(),
            own: false,
            photos: photos_in(days).filter(|photo| test(photo)).cloned().collect(),
        })
        .filter(|album| !album.photos.is_empty())
        .collect();
    let mut own: BTreeMap<(String, &str), Vec<Photo>> = BTreeMap::new();
    for photo in photos_in(days) {
        for album in &photo.albums {
            own.entry((album.to_lowercase(), album)).or_default().push(photo.clone());
        }
    }
    albums.extend(own.into_iter().map(|((_, name), photos)| Album { name: name.to_string(), own: true, photos }));
    albums
}

/// Such as `IMG-20261227-WA0001.jpg`.
fn is_from_whatsapp(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    let rest = name.strip_prefix("IMG-").or_else(|| name.strip_prefix("VID-"));
    rest.and_then(|rest| rest.split_at_checked(8)).is_some_and(|(date, rest)| {
        date.bytes().all(|letter| letter.is_ascii_digit())
            && rest.strip_prefix("-WA").is_some_and(|rest| rest.starts_with(|letter: char| letter.is_ascii_digit()))
    })
}

/// All words are in its name or in the names of its albums.
pub fn has_words(photo: &NodeSummary, words: &str) -> bool {
    let known: Vec<String> =
        std::iter::once(&photo.name).chain(&photo.albums).map(|text| text.to_lowercase()).collect();
    words.split_whitespace().map(str::to_lowercase).all(|word| known.iter().any(|text| text.contains(&word)))
}

/// The photo to show when the one at `at` goes away: the next one, or else the one before.
pub fn neighbour(photos: &[Photo], at: usize) -> Option<usize> {
    if at + 1 < photos.len() { Some(at + 1) } else { at.checked_sub(1) }
}

/// Bytes of one point of a picture, for its three colours and how solid it is.
pub const POINT: usize = 4;

/// A picture half as wide and half as high, each point from four, with its new width and height.
pub fn halve(all: &[u8], width: usize, height: usize) -> (Vec<u8>, usize, usize) {
    let (half_width, half_height) = ((width / 2).max(1), (height / 2).max(1));
    let mut half = Vec::with_capacity(half_width * half_height * POINT);
    if width == 0 || height == 0 || all.len() < width * height * POINT {
        return (vec![0; POINT], 1, 1);
    }
    for row in 0..half_height {
        for column in 0..half_width {
            // A picture of a single line has no neighbours on that side.
            let (right, below) = ((column * 2 + 1).min(width - 1), (row * 2 + 1).min(height - 1));
            let four = [(row * 2, column * 2), (row * 2, right), (below, column * 2), (below, right)];
            for part in 0..POINT {
                let sum: u16 =
                    four.iter().map(|(row, column)| u16::from(all[(row * width + column) * POINT + part])).sum();
                half.push(u8::try_from(sum / 4).unwrap_or(u8::MAX));
            }
        }
    }
    (half, half_width, half_height)
}

/// Everything between two photos, in the order on screen, as with Shift in a list.
pub fn between(photos: &[Photo], from: &str, to: &str) -> HashSet<String> {
    let place = |id: &str| photos.iter().position(|photo| photo.node_id == id);
    let (Some(from), Some(to)) = (place(from), place(to)) else { return HashSet::from([to.to_string()]) };
    photos[from.min(to)..=from.max(to)].iter().map(|photo| photo.node_id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::node;

    const DAY: i64 = SECONDS_OF_A_DAY;
    /// 29 December 2026.
    const TODAY: i64 = 20_816;

    fn photo(name: &str, dated_at: Option<i64>) -> Photo {
        let kind = if name.ends_with(".mp4") { "video/mp4" } else { "image/jpeg" };
        Arc::new(NodeSummary {
            mime_type: kind.into(),
            dated_at,
            added_at: TODAY * DAY,
            ..node(name, None, name, false)
        })
    }

    fn in_albums(photo: &Photo, albums: &[&str]) -> Photo {
        let albums = albums.iter().map(|album| album.to_string()).collect();
        Arc::new(NodeSummary { albums, ..NodeSummary::clone(photo) })
    }

    fn days(photos: &[Photo]) -> Vec<Day> {
        days_of(photos, TODAY, |at| at.div_euclid(DAY))
    }

    fn names<'a>(photos: impl IntoIterator<Item = &'a Photo>) -> Vec<&'a str> {
        photos.into_iter().map(|photo| photo.name.as_str()).collect()
    }

    #[test]
    fn the_calendar_is_right() {
        let date = |days| {
            let Date { year, month, day } = Date::from_days(days);
            (year, month, day)
        };
        assert_eq!(date(0), (1970, 1, 1));
        assert_eq!(date(TODAY), (2026, 12, 29));
        assert_eq!(date(-1), (1969, 12, 31));
        assert_eq!(date(11_016), (2000, 2, 29));
        assert_eq!(date(19_782), (2024, 2, 29));
        assert_eq!(date(19_783), (2024, 3, 1));
        // No day is left out or there twice.
        for days in -40_000..40_000 {
            let (today, next) = (Date::from_days(days), Date::from_days(days + 1));
            assert!(today < next && (next.day == today.day + 1 || next.day == 1), "{today:?} {next:?}");
        }
    }

    #[test]
    fn only_pictures_and_videos_belong() {
        let of = |kind: &str| NodeSummary { mime_type: kind.into(), ..node("a", None, "a", false) };
        assert!(belongs(&of("image/x-adobe-dng")) && belongs(&of("video/mp4")));
        assert!(!belongs(&of("image/svg+xml")) && !belongs(&of("application/pdf")));
        assert!(!belongs(&NodeSummary { is_dir: true, ..of("image/png") }));
    }

    #[test]
    fn photos_are_in_order_by_the_day_they_were_taken() {
        let noon = |day: i64| Some(day * DAY + 43_200);
        let all = days(&[
            photo("old.jpg", noon(TODAY - 400)),
            photo("undated.jpg", None),
            photo("evening.jpg", Some(TODAY * DAY + 70_000)),
            photo("noon.jpg", noon(TODAY)),
            // A camera whose clock is wrong.
            photo("future.jpg", noon(TODAY + 4000)),
            photo("tomorrow.jpg", noon(TODAY + 1)),
        ]);
        let shown: Vec<_> = all.iter().map(|day| (day.number - TODAY, names(&day.photos))).collect();
        assert_eq!(
            shown,
            [
                (1, vec!["tomorrow.jpg"]),
                // Its date counts for the order within the day only.
                (0, vec!["future.jpg", "evening.jpg", "noon.jpg", "undated.jpg"]),
                (-400, vec!["old.jpg"]),
            ]
        );
    }

    #[test]
    fn lines_have_as_many_photos_as_fit() {
        let on = |day: i64, count: usize| {
            (0..count).map(move |at| photo(&format!("{day}-{at}"), Some(day * DAY + at as i64)))
        };
        let all: Vec<Photo> = on(TODAY, 5).chain(on(TODAY - 1, 1)).chain(on(TODAY - 40, 2)).collect();
        let days = days(&all);
        let kinds = |only_months| -> Vec<String> {
            lines_of(&days, Vec::new(), 3, only_months)
                .iter()
                .map(|line| match line {
                    Line::Memories(_) => "memories".to_string(),
                    Line::Month { year, month } => format!("{year}-{month}"),
                    Line::Days(days) => {
                        let days = days.iter().map(|day| format!("{}@{}+{}", day.photos.len(), day.column, day.span));
                        format!("days {}", days.collect::<Vec<_>>().join(" "))
                    }
                    Line::Photos(photos) => photos.len().to_string(),
                })
                .collect()
        };
        assert_eq!(
            kinds(false),
            ["2026-12", "days 5@0+3", "3", "2", "days 1@0+3", "1", "2026-11", "days 2@0+3", "2"]
        );
        assert_eq!(kinds(true), ["2026-12", "3", "3", "2026-11", "2"]);
        // A window without any width yet.
        assert_eq!(lines_of(&days, Vec::new(), 0, true).len(), 2 + 8);
    }

    #[test]
    fn short_days_share_a_line() {
        let on = |ago: i64, count: usize| {
            (0..count).map(move |at| photo(&format!("{ago}-{at}"), Some((TODAY - ago) * DAY + at as i64)))
        };
        let all: Vec<Photo> = on(0, 1).chain(on(1, 2)).chain(on(2, 1)).chain(on(3, 2)).chain(on(4, 9)).collect();
        let lines = lines_of(&days(&all), Vec::new(), 4, false);
        let headings: Vec<Vec<(i64, usize, usize)>> = lines
            .iter()
            .filter_map(|line| match line {
                Line::Days(days) => {
                    Some(days.iter().map(|day| (TODAY - day.number, day.column, day.span)).collect())
                }
                _ => None,
            })
            .collect();
        assert_eq!(headings, [vec![(0, 0, 1), (1, 1, 2), (2, 3, 1)], vec![(3, 0, 4)], vec![(4, 0, 4)]]);
        // No photo is lost or there twice.
        let shown: Vec<&str> = lines
            .iter()
            .filter_map(|line| if let Line::Photos(photos) = line { Some(names(photos)) } else { None })
            .flatten()
            .collect();
        assert_eq!(shown, names(photos_in(&days(&all))));
        assert_eq!(lines.len(), 1 + 3 + 1 + 1 + 3);
    }

    #[test]
    fn each_year_begins_at_its_newest_month() {
        let all = [0, 20, 200, 380, 800].map(|ago| photo(&ago.to_string(), Some((TODAY - ago) * DAY)));
        let lines = lines_of(&days(&all), Vec::new(), 4, false);
        let years = years_in(&lines);
        assert_eq!(years.iter().map(|(year, _)| *year).collect::<Vec<_>>(), [2026, 2025, 2024]);
        assert_eq!(years[0].1, 0);
        assert!(matches!(lines[years[1].1], Line::Month { year: 2025, month: 12 }));
    }

    #[test]
    fn memories_are_of_this_day_in_earlier_years() {
        let all = [
            photo("today.jpg", Some(TODAY * DAY)),
            photo("a year ago.jpg", Some((TODAY - 365) * DAY)),
            photo("ten years ago.jpg", Some((TODAY - 3_652) * DAY)),
            photo("another day.jpg", Some((TODAY - 364) * DAY)),
        ];
        let memories = memories_of(&days(&all), TODAY);
        let shown: Vec<_> = memories.iter().map(|memory| (memory.title(), names(&memory.photos))).collect();
        assert_eq!(shown, [("1 year ago".to_string(), vec!["a year ago.jpg"]), ("10 years ago".to_string(), vec!["ten years ago.jpg"])]);
        // What only came into the drive on this day is no memory.
        let undated = Arc::new(NodeSummary { added_at: (TODAY - 365) * DAY, ..NodeSummary::clone(&photo("x.jpg", None)) });
        assert!(memories_of(&days(&[undated]), TODAY).is_empty());
    }

    #[test]
    fn albums_that_the_app_finds_come_before_the_persons_own() {
        let starred = Arc::new(NodeSummary { starred: true, ..NodeSummary::clone(&photo("beach.jpg", Some(5))) });
        let all = [
            in_albums(&starred, &["lisbon", "Zoo"]),
            in_albums(&photo("clip.mp4", Some(4)), &["Anna"]),
            in_albums(&photo("Screenshot_1.png", Some(3)), &["Lisbon"]),
            photo("IMG-20261227-WA0001.jpg", Some(2)),
        ];
        let albums = albums_of(&days(&all));
        let shown: Vec<_> = albums.iter().map(|album| (album.name.as_str(), album.own, album.photos.len())).collect();
        assert_eq!(
            shown,
            [
                ("Starred", false, 1),
                ("Videos", false, 1),
                ("Screenshots", false, 1),
                ("WhatsApp", false, 1),
                ("Anna", true, 1),
                ("Lisbon", true, 1),
                ("lisbon", true, 1),
                ("Zoo", true, 1),
            ]
        );
        assert_eq!(albums[1].cover().unwrap().name, "clip.mp4");
        assert!(!is_from_whatsapp("IMG-2026122-WA1.jpg") && !is_from_whatsapp("IMG-20261227-WAX.jpg"));
        assert!(is_from_whatsapp("vid-20261227-wa1.mp4") && !is_from_whatsapp("IMG-é"));
    }

    #[test]
    fn a_video_is_the_cover_only_if_there_is_nothing_else() {
        let album = Album {
            name: "a".into(),
            own: true,
            photos: vec![photo("clip.mp4", None), photo("beach.jpg", None)],
        };
        assert_eq!(album.cover().unwrap().name, "beach.jpg");
    }

    #[test]
    fn words_are_found_in_names_and_albums() {
        let photo = in_albums(&photo("Beach.jpg", None), &["Lisbon 2026"]);
        assert!(has_words(&photo, "lisbon BEACH"));
        assert!(!has_words(&photo, "beach paris"));
    }

    #[test]
    fn a_picture_can_be_halved() {
        // Three points wide and two high: the last column has no partner and is left out.
        let row = |values: [u8; 3]| values.into_iter().flat_map(|value| [value, 0, value, 255]).collect::<Vec<u8>>();
        let all = [row([10, 20, 99]), row([30, 41, 99])].concat();
        assert_eq!(halve(&all, 3, 2), (vec![25, 0, 25, 255], 1, 1));
        assert_eq!(halve(&row([10, 20, 30]), 3, 1), (vec![15, 0, 15, 255], 1, 1));
        assert_eq!(halve(&[7; 4], 1, 1), (vec![7; 4], 1, 1));
        assert_eq!(halve(&[9; 4 * 8 * 6], 8, 6), (vec![9; 4 * 4 * 3], 4, 3));
        // Less than was promised.
        assert_eq!(halve(&[1, 2], 5, 5).0.len(), 4);
    }

    #[test]
    fn going_on_after_a_photo_is_gone() {
        let all = [photo("a", None), photo("b", None), photo("c", None)];
        assert_eq!((neighbour(&all, 0), neighbour(&all, 2), neighbour(&all[..1], 0)), (Some(1), Some(1), None));
        let some = between(&all, "c", "b");
        assert!(some.contains("b") && some.contains("c") && some.len() == 2);
        assert_eq!(between(&all, "gone", "b").len(), 1);
    }
}
