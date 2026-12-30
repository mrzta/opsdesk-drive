//! Hashes of the pieces of a file, for checking a part of it without the rest.
//!
//! Each piece is sealed with the file's key for its place, which keeps out everybody without that
//! key. Somebody who was given a link to the file has it, though, and together with the server could
//! pass off a piece of their own. The hash of the whole contents, which only the owner can vouch for,
//! is the root of a tree whose branches are the hashes noted here, so one piece can be compared with it.

use blake3::hazmat::{merge_subtrees_non_root, merge_subtrees_root, ChainingValue, HasherExt, Mode};

use crate::{chunker::CHUNK_SIZE, error::CoreError};

/// Longest list, which is part of the details that every device reads for each file: 32 KiB. For files of
/// more than 1 GiB, one hash stands for several pieces.
const MOST_HASHES: u64 = 1024;

/// Pieces that one hash stands for, in a file with this many.
fn pieces_per_hash(pieces: u64) -> u64 {
    pieces.div_ceil(MOST_HASHES).next_power_of_two()
}

/// Takes the pieces of a file in order, all but the last of the full size.
#[derive(Debug, Default)]
pub struct PieceHasher {
    pieces: Vec<ChainingValue>,
    /// Of the first piece, which is the whole of a small file.
    first: Option<blake3::Hash>,
}

impl PieceHasher {
    pub fn add(&mut self, piece: &[u8]) {
        let offset = self.pieces.len() as u64 * CHUNK_SIZE as u64;
        self.first.get_or_insert_with(|| blake3::hash(piece));
        self.pieces.push(value_at(offset, piece));
    }

    /// The hash of the whole contents so far.
    pub fn hash(&self) -> blake3::Hash {
        match self.pieces.len() {
            0 => blake3::hash(b""),
            1 => self.first.expect("there is a first piece"),
            _ => root(&self.pieces),
        }
    }

    /// What to note in the file's details.
    pub fn finish(&self) -> PieceHashes {
        if self.pieces.len() < 2 {
            return PieceHashes::default();
        }
        let per_hash = pieces_per_hash(self.pieces.len() as u64) as usize;
        PieceHashes(self.pieces.chunks(per_hash).map(top).collect())
    }
}

/// Empty for a file with a single piece, whose hash is that of the file, and for one from before 1.0.1.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PieceHashes(Vec<ChainingValue>);

impl PieceHashes {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        self.0.concat()
    }

    pub(crate) fn from_bytes(bytes: &[u8]) -> Self {
        Self(bytes.as_chunks().0.to_vec())
    }

    /// For checking the pieces of a file of this size and hash. None if there is nothing to check with: the
    /// file is from before 1.0.1, or an older app has stored other contents since.
    pub fn checker(&self, size_bytes: u64, blake3_hash: &str) -> Option<PieceChecker> {
        let whole = blake3::Hash::from_hex(blake3_hash).ok()?;
        let pieces = size_bytes.div_ceil(CHUNK_SIZE as u64);
        if pieces < 2 {
            return Some(PieceChecker { whole, pieces, per_hash: 1, hashes: Vec::new() });
        }
        let per_hash = pieces_per_hash(pieces);
        let fits = self.0.len() as u64 == pieces.div_ceil(per_hash) && root(&self.0) == whole;
        fits.then(|| PieceChecker { whole, pieces, per_hash, hashes: self.0.clone() })
    }
}

/// Tells whether pieces belong to a file.
#[derive(Debug, Clone)]
pub struct PieceChecker {
    whole: blake3::Hash,
    pieces: u64,
    per_hash: u64,
    hashes: Vec<ChainingValue>,
}

impl PieceChecker {
    /// The pieces that have to be there together to check `index`.
    pub fn together_with(&self, index: u32) -> std::ops::Range<u32> {
        let first = u64::from(index) / self.per_hash * self.per_hash;
        // Never more than the file has, and those fit.
        first as u32..(first + self.per_hash).min(self.pieces) as u32
    }

    /// Whether `pieces`, all that [`Self::together_with`] names for `first`, are the ones of the file.
    pub fn check(&self, first: u32, pieces: &[&[u8]]) -> Result<(), CoreError> {
        let fits = if self.hashes.is_empty() {
            first == 0
                && pieces.len() as u64 == self.pieces
                && pieces.iter().all(|piece| blake3::hash(piece) == self.whole)
        } else {
            let range = self.together_with(first);
            let values: Vec<_> = (u64::from(first)..)
                .zip(pieces)
                .map(|(index, piece)| value_at(index * CHUNK_SIZE as u64, piece))
                .collect();
            range.start == first
                && range.len() == pieces.len()
                && self.hashes.get((u64::from(first) / self.per_hash) as usize) == Some(&top(&values))
        };
        if fits {
            return Ok(());
        }
        Err(CoreError::IntegrityMismatch {
            expected: format!("a part of {}", self.whole.to_hex()),
            actual: "something else".to_string(),
        })
    }
}

fn value_at(offset: u64, piece: &[u8]) -> ChainingValue {
    blake3::Hasher::new().set_input_offset(offset).update(piece).finalize_non_root()
}

/// Where a tree with this many leaves splits: as many as fit into full halves go left.
fn left(leaves: usize) -> usize {
    leaves.next_power_of_two() / 2
}

/// The branch over one or more leaves next to each other.
fn top(leaves: &[ChainingValue]) -> ChainingValue {
    match leaves {
        [one] => *one,
        more => {
            let (left, right) = more.split_at(left(more.len()));
            merge_subtrees_non_root(&top(left), &top(right), Mode::Hash)
        }
    }
}

/// The hash of everything, from at least two leaves.
fn root(leaves: &[ChainingValue]) -> blake3::Hash {
    let (left, right) = leaves.split_at(left(leaves.len()));
    merge_subtrees_root(&top(left), &top(right), Mode::Hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contents(size: usize) -> Vec<u8> {
        (0..size).map(|at| (at * 7 + at / 251) as u8).collect()
    }

    fn hashed(contents: &[u8]) -> PieceHasher {
        let mut hasher = PieceHasher::default();
        contents.chunks(CHUNK_SIZE).for_each(|piece| hasher.add(piece));
        hasher
    }

    #[test]
    fn the_hash_is_that_of_the_whole() {
        for size in [0, 1, 1024, CHUNK_SIZE, CHUNK_SIZE + 1, 2 * CHUNK_SIZE, 5 * CHUNK_SIZE + 77, 8 * CHUNK_SIZE] {
            let contents = contents(size);
            let hasher = hashed(&contents);
            let whole = blake3::hash(&contents);
            assert_eq!(hasher.hash(), whole, "{size}");
            let checker = hasher.finish().checker(size as u64, whole.to_hex().as_str()).unwrap();
            for (index, piece) in contents.chunks(CHUNK_SIZE).enumerate() {
                let index = index as u32;
                assert_eq!(checker.together_with(index), index..index + 1);
                checker.check(index, &[piece]).unwrap();
                let mut other = piece.to_vec();
                other[0] ^= 1;
                assert!(checker.check(index, &[&other]).is_err());
                assert!(checker.check(index + 1, &[piece]).is_err());
            }
        }
    }

    #[test]
    fn a_list_for_other_contents_is_none() {
        let (one, two) = (contents(3 * CHUNK_SIZE), vec![1; 3 * CHUNK_SIZE]);
        let list = hashed(&one).finish();
        let size = one.len() as u64;
        assert!(list.checker(size, blake3::hash(&one).to_hex().as_str()).is_some());
        assert!(list.checker(size, blake3::hash(&two).to_hex().as_str()).is_none());
        assert!(list.checker(size + CHUNK_SIZE as u64, blake3::hash(&one).to_hex().as_str()).is_none());
        assert!(PieceHashes::default().checker(size, blake3::hash(&one).to_hex().as_str()).is_none());
        assert_eq!(PieceHashes::from_bytes(&list.to_bytes()), list);
    }

    #[test]
    fn a_large_file_has_a_short_list() {
        // As if each piece had the same hash, which is enough to look at the shape.
        let hasher = PieceHasher { pieces: vec![[7; 32]; 2500], first: Some(blake3::hash(b"")) };
        let list = hasher.finish();
        assert_eq!(list.0.len(), 625);
        let checker = list.checker(2500 * CHUNK_SIZE as u64, hasher.hash().to_hex().as_str()).unwrap();
        assert_eq!(checker.together_with(0), 0..4);
        assert_eq!(checker.together_with(2499), 2496..2500);
        assert_eq!(pieces_per_hash(1024), 1);
        assert_eq!(pieces_per_hash(1025), 2);
        assert_eq!(pieces_per_hash(5000), 8);
    }

    #[test]
    fn pieces_that_share_a_hash_are_checked_together() {
        let contents = contents(3 * CHUNK_SIZE + 5);
        let pieces: Vec<&[u8]> = contents.chunks(CHUNK_SIZE).collect();
        let values: Vec<_> = hashed(&contents).pieces;
        let checker = PieceChecker {
            whole: blake3::hash(&contents),
            pieces: 4,
            per_hash: 2,
            hashes: values.chunks(2).map(top).collect(),
        };
        checker.check(0, &pieces[..2]).unwrap();
        checker.check(2, &pieces[2..]).unwrap();
        assert!(checker.check(0, &pieces[..1]).is_err());
        assert!(checker.check(1, &pieces[1..3]).is_err());
        assert!(checker.check(0, &[pieces[1], pieces[0]]).is_err());
    }
}
