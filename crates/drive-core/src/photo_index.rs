//! What a recognition model made of the photos in the drive, for searching them by what they show.
//!
//! The model turns a picture into a list of numbers, and words into a list of the same kind. The
//! closer the two, the better the words describe the picture. The lists say what is in the photos, so
//! they are sealed like the photos themselves. They are kept in packs that never change: a device only
//! adds packs, so two devices cannot overwrite each other's work.
//!
//! A pack opens with the vault's current keys only. Whoever has a lost device has the replaced ones,
//! and could otherwise add to the results together with the server. The device that replaces the keys
//! seals what it has again; whatever is missing after that is looked at again.

use std::collections::{HashMap, HashSet};

use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    crypto::{decrypt_bytes_with_aad, encrypt_bytes_with_aad, SecretKey},
    error::CoreError,
};

const KEY_CONTEXT: &str = "opsdesk-drive 2026-12 photo search v1";
const AAD: &[u8] = b"opsdesk-photo-search-v1";
const MAGIC: &[u8; 4] = b"PS01";
const HEADER_LEN: usize = 64;
/// All of an entry but its numbers: fingerprint, scale, kind, second, place and spare bytes.
const FIXED_LEN: usize = 32 + 4 + 2 + 2 + 8 + 16;
/// The server only learns which of these a pack fits into.
const SIZES: [usize; 5] = [64 << 10, 128 << 10, 256 << 10, 512 << 10, 1 << 20];
/// More than any model in question, and small enough for a score to fit into 32 bits.
const MAX_DIMENSIONS: usize = 2048;
/// The largest number in the words' list: `MAX_DIMENSIONS * 127 * QUERY_MAX` stays below `i32::MAX`.
const QUERY_MAX: f32 = 8000.0;

/// The key for packs, from the vault's current master key.
pub fn photo_search_key(master_key: &SecretKey) -> SecretKey {
    SecretKey::from_bytes(blake3::derive_key(KEY_CONTEXT, master_key.as_bytes()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhotoKind {
    Photo,
    /// One moment of a video, in seconds from its start.
    Video(u16),
}

/// What the model made of one photo, or of one moment of a video.
#[derive(Debug, Clone, PartialEq)]
pub struct PhotoEntry {
    /// The BLAKE3 hash of the file, so that it does not matter what it is called and where it is.
    pub content: [u8; 32],
    pub kind: PhotoKind,
    /// Latitude and longitude in degrees, if the photo says where it was taken.
    pub place: Option<(f32, f32)>,
    numbers: Zeroizing<Vec<i8>>,
    /// Turns `numbers` back into a list of length 1.
    scale: f32,
}

impl PhotoEntry {
    /// `None` if the model did not give a usable list.
    pub fn new(
        content: [u8; 32],
        kind: PhotoKind,
        place: Option<(f32, f32)>,
        list: &[f32],
    ) -> Option<Self> {
        let list = unit(list)?;
        let largest = list.iter().fold(0f32, |largest, n| largest.max(n.abs()));
        let scale = largest / 127.0;
        let numbers = list.iter().map(|n| (n / scale).round() as i8).collect::<Vec<_>>().into();
        let place = place.filter(|(lat, lon)| lat.abs() <= 90.0 && lon.abs() <= 180.0);
        Some(Self { content, kind, place, numbers, scale })
    }

    fn moment(&self) -> ([u8; 32], PhotoKindKey) {
        (self.content, key_of(self.kind))
    }
}

type PhotoKindKey = Option<u16>;

fn key_of(kind: PhotoKind) -> PhotoKindKey {
    match kind {
        PhotoKind::Photo => None,
        PhotoKind::Video(second) => Some(second),
    }
}

/// Scaled to length 1.
fn unit(list: &[f32]) -> Option<Vec<f32>> {
    if list.is_empty() || list.len() > MAX_DIMENSIONS {
        return None;
    }
    let length = list.iter().map(|n| f64::from(*n) * f64::from(*n)).sum::<f64>().sqrt();
    (length.is_finite() && length > 1e-6)
        .then(|| list.iter().map(|n| (f64::from(*n) / length) as f32).collect())
}

/// Entries made by one model, as they are stored together.
#[derive(Debug, Clone, PartialEq)]
pub struct PhotoPack {
    /// Lists from different models cannot be compared.
    pub model: u32,
    /// How many numbers a list has.
    pub dimensions: u16,
    pub entries: Vec<PhotoEntry>,
}

/// How many entries fit into one pack.
pub fn pack_capacity(dimensions: u16) -> usize {
    (SIZES[SIZES.len() - 1] - HEADER_LEN) / (FIXED_LEN + usize::from(dimensions))
}

/// Seal a pack for the server, where it is stored as `id`.
pub fn seal_photo_pack(key: &SecretKey, id: Uuid, pack: &PhotoPack) -> Result<Vec<u8>, CoreError> {
    let dimensions = usize::from(pack.dimensions);
    let fits = !pack.entries.is_empty()
        && pack.entries.len() <= pack_capacity(pack.dimensions)
        && pack.entries.iter().all(|entry| entry.numbers.len() == dimensions);
    if !fits {
        return Err(damaged("the entries do not fit into a pack"));
    }
    let used = HEADER_LEN + pack.entries.len() * (FIXED_LEN + dimensions);
    let size = SIZES.into_iter().find(|size| used <= *size).ok_or(CoreError::EncryptionFailed)?;
    let mut plain = Zeroizing::new(Vec::with_capacity(size));
    plain.extend_from_slice(MAGIC);
    plain.extend_from_slice(&pack.model.to_le_bytes());
    plain.extend_from_slice(&u32::from(pack.dimensions).to_le_bytes());
    plain.extend_from_slice(&(pack.entries.len() as u32).to_le_bytes());
    plain.resize(HEADER_LEN, 0);
    for entry in &pack.entries {
        let (kind, second) = match entry.kind {
            PhotoKind::Photo => (1u16, 0),
            PhotoKind::Video(second) => (2, second),
        };
        // No photo is at a place that is not a number.
        let (lat, lon) = entry.place.unwrap_or((f32::NAN, f32::NAN));
        plain.extend_from_slice(&entry.content);
        plain.extend_from_slice(&entry.scale.to_le_bytes());
        plain.extend_from_slice(&kind.to_le_bytes());
        plain.extend_from_slice(&second.to_le_bytes());
        plain.extend_from_slice(&lat.to_le_bytes());
        plain.extend_from_slice(&lon.to_le_bytes());
        plain.extend_from_slice(&[0; 16]);
        plain.extend(entry.numbers.iter().map(|n| n.to_le_bytes()[0]));
    }
    plain.resize(size, 0);
    encrypt_bytes_with_aad(key, &plain, &[AAD, id.as_bytes()].concat())
}

/// Open what [`seal_photo_pack`] made for this `id`.
pub fn open_photo_pack(key: &SecretKey, id: Uuid, sealed: &[u8]) -> Result<PhotoPack, CoreError> {
    let plain =
        Zeroizing::new(decrypt_bytes_with_aad(key, sealed, &[AAD, id.as_bytes()].concat())?);
    let (header, rest) =
        plain.split_at_checked(HEADER_LEN).ok_or_else(|| damaged("a pack is too short"))?;
    if &header[..4] != MAGIC {
        return Err(damaged("a pack is from a newer version"));
    }
    let number = |at: usize| u32::from_le_bytes(part(header, at));
    let (model, count) = (number(4), number(12) as usize);
    let dimensions = u16::try_from(number(8))
        .ok()
        .filter(|n| (1..=MAX_DIMENSIONS).contains(&usize::from(*n)))
        .ok_or_else(|| damaged("a pack has lists of a wrong length"))?;
    let entry_len = FIXED_LEN + usize::from(dimensions);
    if count > pack_capacity(dimensions) || rest.len() < count * entry_len {
        return Err(damaged("a pack has fewer entries than it says"));
    }
    let entries = rest.chunks(entry_len).take(count).map(open_entry).collect::<Result<_, _>>()?;
    Ok(PhotoPack { model, dimensions, entries })
}

fn open_entry(raw: &[u8]) -> Result<PhotoEntry, CoreError> {
    let float = |at| f32::from_le_bytes(part(raw, at));
    let second = u16::from_le_bytes(part(raw, 38));
    let kind = match u16::from_le_bytes(part(raw, 36)) {
        1 => PhotoKind::Photo,
        2 => PhotoKind::Video(second),
        _ => return Err(damaged("an entry is of an unknown kind")),
    };
    let scale = float(32);
    if !(scale.is_finite() && scale > 0.0) {
        return Err(damaged("an entry has a wrong scale"));
    }
    let (lat, lon) = (float(40), float(44));
    Ok(PhotoEntry {
        content: part(raw, 0),
        kind,
        place: (lat.is_finite() && lon.is_finite()).then_some((lat, lon)),
        numbers: raw[FIXED_LEN..].iter().map(|n| i8::from_le_bytes([*n])).collect::<Vec<_>>().into(),
        scale,
    })
}

/// Only for positions that are known to be there.
fn part<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    *bytes[at..].first_chunk().expect("the length was checked")
}

fn damaged(why: &str) -> CoreError {
    CoreError::InvalidManifest(why.to_string())
}

/// How well a photo or video fits some words.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhotoMatch {
    pub content: [u8; 32],
    /// The best moment, for a video.
    pub kind: PhotoKind,
    /// Between -1 and 1.
    pub score: f32,
}

/// All entries of one model, opened for searching. Wiped from memory when dropped.
#[derive(Default)]
pub struct PhotoIndex {
    dimensions: usize,
    entries: Vec<([u8; 32], PhotoKind, f32)>,
    /// The lists of `entries`, one after the other.
    numbers: Zeroizing<Vec<i8>>,
    known: HashSet<([u8; 32], PhotoKindKey)>,
}

impl PhotoIndex {
    pub fn new(dimensions: u16) -> Self {
        Self { dimensions: dimensions.into(), ..Self::default() }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The files that were looked at.
    pub fn contents(&self) -> HashSet<[u8; 32]> {
        self.entries.iter().map(|(content, ..)| *content).collect()
    }

    /// Adds what is not there yet: two devices may have looked at the same photo.
    pub fn add(&mut self, pack: &PhotoPack) {
        if usize::from(pack.dimensions) != self.dimensions {
            return;
        }
        // Growing would leave copies behind that are not wiped.
        let needed = self.numbers.len() + pack.entries.len() * self.dimensions;
        if needed > self.numbers.capacity() {
            let mut larger = Vec::with_capacity(needed.max(self.numbers.capacity() * 2));
            larger.extend_from_slice(&self.numbers);
            self.numbers = larger.into();
        }
        for entry in &pack.entries {
            if self.known.insert(entry.moment()) {
                self.entries.push((entry.content, entry.kind, entry.scale));
                self.numbers.extend_from_slice(&entry.numbers);
            }
        }
    }

    /// The best `most` files whose score is at least `lowest`, best first. `words` is what the model
    /// made of the words. Only files in `among` count, if it is given.
    pub fn search(
        &self,
        words: &[f32],
        lowest: f32,
        most: usize,
        among: Option<&HashSet<[u8; 32]>>,
    ) -> Vec<PhotoMatch> {
        let Some(words) = unit(words).filter(|words| words.len() == self.dimensions) else {
            return Vec::new();
        };
        let largest = words.iter().fold(0f32, |largest, n| largest.max(n.abs()));
        let words_scale = largest / QUERY_MAX;
        let words: Vec<i16> = words.iter().map(|n| (n / words_scale).round() as i16).collect();

        let mut best: HashMap<[u8; 32], PhotoMatch> = HashMap::new();
        let lists = self.numbers.chunks_exact(self.dimensions);
        for ((content, kind, scale), numbers) in self.entries.iter().zip(lists) {
            let score = dot(&words, numbers) as f32 * scale * words_scale;
            if score < lowest || among.is_some_and(|among| !among.contains(content)) {
                continue;
            }
            let found = PhotoMatch { content: *content, kind: *kind, score };
            best.entry(*content)
                .and_modify(|known| {
                    if known.score < score {
                        *known = found;
                    }
                })
                .or_insert(found);
        }
        let mut best: Vec<PhotoMatch> = best.into_values().collect();
        // The same order every time, also for equal scores.
        best.sort_unstable_by(|a, b| {
            b.score.total_cmp(&a.score).then_with(|| a.content.cmp(&b.content))
        });
        best.truncate(most);
        best
    }
}

fn dot(words: &[i16], numbers: &[i8]) -> i32 {
    words.iter().zip(numbers).map(|(a, b)| i32::from(*a) * i32::from(*b)).sum()
}

/// Joins packs: the entries of `packs` that are still wanted, each once, in as few packs as possible.
/// `None` if that would drop more than a fifth of them, which is rather a mistake than what happened
/// to the photos.
pub fn join_photo_packs(
    packs: &[PhotoPack],
    wanted: impl Fn(&[u8; 32]) -> bool,
) -> Option<Vec<PhotoPack>> {
    let mut known = HashSet::new();
    let (mut all, mut kept) = (0usize, 0usize);
    let mut joined: Vec<PhotoPack> = Vec::new();
    for pack in packs {
        for entry in &pack.entries {
            if !known.insert((pack.model, pack.dimensions, entry.moment())) {
                continue;
            }
            all += 1;
            if !wanted(&entry.content) {
                continue;
            }
            kept += 1;
            let open = joined.iter_mut().rfind(|joined| {
                (joined.model, joined.dimensions) == (pack.model, pack.dimensions)
                    && joined.entries.len() < pack_capacity(joined.dimensions)
            });
            match open {
                Some(open) => open.entries.push(entry.clone()),
                None => joined.push(PhotoPack { entries: vec![entry.clone()], ..*pack }),
            }
        }
    }
    ((all - kept) * 5 <= all).then_some(joined)
}

#[cfg(test)]
mod tests {
    use rand::{rngs::StdRng, RngExt, SeedableRng};

    use super::*;
    use crate::generate_key;

    fn list(random: &mut StdRng, dimensions: usize) -> Vec<f32> {
        (0..dimensions).map(|_| random.random_range(-1.0..1.0f32)).collect()
    }

    fn entry(random: &mut StdRng, content: u32, dimensions: u16) -> PhotoEntry {
        let numbers = list(random, dimensions.into());
        PhotoEntry::new(fingerprint(content), PhotoKind::Photo, None, &numbers).unwrap()
    }

    fn fingerprint(n: u32) -> [u8; 32] {
        *blake3::hash(&n.to_le_bytes()).as_bytes()
    }

    fn pack(random: &mut StdRng, contents: std::ops::Range<u32>, dimensions: u16) -> PhotoPack {
        let entries = contents.map(|n| entry(random, n, dimensions)).collect();
        PhotoPack { model: 1, dimensions, entries }
    }

    #[test]
    fn a_pack_opens_only_as_itself() {
        let mut random = StdRng::seed_from_u64(1);
        let key = photo_search_key(&generate_key());
        let id = Uuid::new_v4();
        let mut made = pack(&mut random, 0..3, 768);
        made.entries[1].kind = PhotoKind::Video(75);
        made.entries[2].place = Some((38.72, -9.14));
        let sealed = seal_photo_pack(&key, id, &made).unwrap();
        assert_eq!(open_photo_pack(&key, id, &sealed).unwrap(), made);

        assert!(open_photo_pack(&key, Uuid::new_v4(), &sealed).is_err());
        assert!(open_photo_pack(&photo_search_key(&generate_key()), id, &sealed).is_err());
        for at in [0, 1, 20, sealed.len() / 2, sealed.len() - 1] {
            let mut changed = sealed.clone();
            changed[at] ^= 1;
            assert!(open_photo_pack(&key, id, &changed).is_err(), "byte {at}");
        }
        assert!(open_photo_pack(&key, id, &sealed[..100]).is_err());
    }

    #[test]
    fn the_size_of_a_pack_says_little() {
        let mut random = StdRng::seed_from_u64(2);
        let key = photo_search_key(&generate_key());
        let mut size = |count: u32| {
            seal_photo_pack(&key, Uuid::new_v4(), &pack(&mut random, 0..count, 768)).unwrap().len()
        };
        // 64 KiB hold 78 entries.
        assert_eq!(size(1), size(78));
        assert!(size(78) < size(79));
        assert_eq!(pack_capacity(768), 1260);
        assert!(size(1260) < (1 << 20) + 100);
        let mut random = StdRng::seed_from_u64(2);
        let too_many = pack(&mut random, 0..1261, 768);
        assert!(seal_photo_pack(&key, Uuid::new_v4(), &too_many).is_err());
        let none = PhotoPack { model: 1, dimensions: 768, entries: Vec::new() };
        assert!(seal_photo_pack(&key, Uuid::new_v4(), &none).is_err());
    }

    #[test]
    fn even_with_the_key_a_wrong_pack_is_refused() {
        let key = photo_search_key(&generate_key());
        let id = Uuid::new_v4();
        let aad = [AAD, id.as_bytes()].concat();
        let mut random = StdRng::seed_from_u64(3);
        let sealed = seal_photo_pack(&key, id, &pack(&mut random, 0..2, 8)).unwrap();
        let good = decrypt_bytes_with_aad(&key, &sealed, &aad).unwrap();
        let open_changed = |at: usize, bytes: &[u8]| {
            let mut plain = good.clone();
            plain[at..at + bytes.len()].copy_from_slice(bytes);
            open_photo_pack(&key, id, &encrypt_bytes_with_aad(&key, &plain, &aad).unwrap())
        };
        assert!(open_changed(0, b"PS01").is_ok());
        assert!(open_changed(0, b"PS02").is_err());
        assert!(open_changed(8, &0u32.to_le_bytes()).is_err());
        assert!(open_changed(8, &u32::MAX.to_le_bytes()).is_err());
        assert!(open_changed(12, &u32::MAX.to_le_bytes()).is_err());
        assert!(open_changed(HEADER_LEN + 32, &f32::NAN.to_le_bytes()).is_err());
        assert!(open_changed(HEADER_LEN + 36, &9u16.to_le_bytes()).is_err());
    }

    #[test]
    fn finds_the_same_as_exact_numbers_would() {
        let mut random = StdRng::seed_from_u64(4);
        let lists: Vec<Vec<f32>> = (0..2000).map(|_| list(&mut random, 768)).collect();
        let mut index = PhotoIndex::new(768);
        for (at, lists) in lists.chunks(500).enumerate() {
            let entries = lists.iter().enumerate().map(|(n, list)| {
                let content = fingerprint((at * 500 + n) as u32);
                PhotoEntry::new(content, PhotoKind::Photo, None, list).unwrap()
            });
            index.add(&PhotoPack { model: 1, dimensions: 768, entries: entries.collect() });
        }
        assert_eq!(index.len(), 2000);
        for _ in 0..20 {
            let words = list(&mut random, 768);
            let exact = |list: &[f32]| -> f32 {
                unit(&words).unwrap().iter().zip(unit(list).unwrap()).map(|(a, b)| a * b).sum()
            };
            let found = index.search(&words, -1.0, 2000, None);
            assert_eq!(found.len(), 2000);
            let by_content: HashMap<_, _> = found.iter().map(|m| (m.content, m.score)).collect();
            for (n, list) in lists.iter().enumerate() {
                let score = by_content[&fingerprint(n as u32)];
                assert!((score - exact(list)).abs() < 0.002, "{score} {}", exact(list));
            }
            assert!(found.is_sorted_by(|a, b| a.score >= b.score));
        }
        // The list itself is its own best match.
        let found = index.search(&lists[7], 0.9, 10, None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].content, fingerprint(7));
        assert!((found[0].score - 1.0).abs() < 0.002);
    }

    #[test]
    fn a_video_counts_once_and_other_files_can_be_left_out() {
        let mut random = StdRng::seed_from_u64(5);
        let (words, other) = (list(&mut random, 64), list(&mut random, 64));
        let moment = |second, list: &[f32]| {
            PhotoEntry::new(fingerprint(1), PhotoKind::Video(second), None, list).unwrap()
        };
        let entries = vec![
            moment(0, &other),
            moment(9, &words),
            PhotoEntry::new(fingerprint(2), PhotoKind::Photo, None, &words).unwrap(),
        ];
        let mut index = PhotoIndex::new(64);
        let made = PhotoPack { model: 1, dimensions: 64, entries };
        index.add(&made);
        index.add(&made);
        assert_eq!(index.len(), 3);
        // From another model.
        index.add(&pack(&mut random, 5..6, 8));
        assert_eq!(index.len(), 3);
        assert_eq!(index.contents().len(), 2);

        let found = index.search(&words, -1.0, 10, None);
        assert_eq!(found.len(), 2);
        let video = found.iter().find(|m| m.content == fingerprint(1)).unwrap();
        assert_eq!(video.kind, PhotoKind::Video(9));
        let only = HashSet::from([fingerprint(2)]);
        assert_eq!(index.search(&words, -1.0, 10, Some(&only)).len(), 1);
        assert_eq!(index.search(&words, -1.0, 1, None).len(), 1);
        for unusable in [vec![], vec![0.0; 64], vec![f32::NAN; 64], vec![1.0; 63]] {
            assert!(index.search(&unusable, -1.0, 10, None).is_empty());
        }
    }

    #[test]
    fn joining_keeps_every_wanted_photo_once() {
        let mut random = StdRng::seed_from_u64(6);
        let capacity = pack_capacity(768) as u32;
        let packs = [
            pack(&mut random, 0..700, 768),
            pack(&mut random, 600..1300, 768),
            pack(&mut random, 1300..1500, 768),
        ];
        let gone = HashSet::from([fingerprint(3), fingerprint(1400)]);
        let joined = join_photo_packs(&packs, |content| !gone.contains(content)).unwrap();
        assert_eq!(joined.len(), 2);
        assert_eq!(joined[0].entries.len(), capacity as usize);
        let contents: Vec<_> =
            joined.iter().flat_map(|pack| &pack.entries).map(|entry| entry.content).collect();
        assert_eq!(contents.len(), 1498);
        assert_eq!(contents.iter().collect::<HashSet<_>>().len(), 1498);

        // Two models stay apart.
        let mut newer = pack(&mut random, 0..10, 768);
        newer.model = 2;
        let both = [packs[2].clone(), newer];
        assert_eq!(join_photo_packs(&both, |_| true).unwrap().len(), 2);
        // Dropping a lot looks like a mistake.
        let few: HashSet<_> = (0..1000).map(fingerprint).collect();
        assert!(join_photo_packs(&packs, |content| few.contains(content)).is_none());
        assert_eq!(join_photo_packs(&[], |_| true).unwrap().len(), 0);
    }

    #[test]
    fn a_useless_list_makes_no_entry() {
        for list in [vec![], vec![0.0; 8], vec![f32::INFINITY; 8], vec![1.0; MAX_DIMENSIONS + 1]] {
            assert!(PhotoEntry::new([0; 32], PhotoKind::Photo, None, &list).is_none());
        }
        let nowhere = PhotoEntry::new([0; 32], PhotoKind::Photo, Some((91.0, 0.0)), &[1.0]).unwrap();
        assert_eq!(nowhere.place, None);
    }

    #[test]
    #[ignore = "measures speed; run with --release"]
    fn how_long_a_search_takes() {
        let mut random = StdRng::seed_from_u64(7);
        let mut index = PhotoIndex::new(768);
        for at in 0..80 {
            index.add(&pack(&mut random, at * 1250..(at + 1) * 1250, 768));
        }
        let words = list(&mut random, 768);
        let start = std::time::Instant::now();
        for _ in 0..20 {
            std::hint::black_box(index.search(&words, 0.1, 200, None));
        }
        println!("{} photos: {:?}", index.len(), start.elapsed() / 20);
    }
}
