//!
//! Piece table over UTF-8 bytes.

//!
//! A document is a sequence of "pieces", each referencing either an immutable origin buffer
//! (file mmap) or the add buffer (accumulator of edits). Coordinates are byte-based. Opening is
//! O(1) (a single piece); edits touch ≤ 2 pieces.
//!
//! Locating a piece by offset is a binary search over a lazily recomputed array of prefix sums of
//! piece lengths. The number of pieces ≈ the number of edits (independent of file size).

use std::sync::Arc;

/// Immutable origin buffer: empty, a file mmap, or (tests only) in-memory bytes.
pub enum OriginBuf {
    Empty,
    #[cfg(test)]
    Mem(Vec<u8>),
    /// mapping + live File handle. The handle is opened with `share_mode(FILE_SHARE_READ)` and held
    /// for the entire lifetime of the buffer — this is what locks the file against being written or
    /// deleted by other processes (and also removes the risk of "mmap over a file changing
    /// externally"). The handle itself is never read after the mapping.
    Mmap(memmap2::Mmap, #[allow(dead_code)] std::fs::File),
}

impl OriginBuf {
    pub fn as_slice(&self) -> &[u8] {
        match self {
            OriginBuf::Empty => &[],
            #[cfg(test)]
            OriginBuf::Mem(v) => v,
            OriginBuf::Mmap(m, _) => m,
        }
    }
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Src {
    Origin,
    Add,
}

/// A fragment of text: a reference into buffer `src` for `[start, start+len)`.
#[derive(Clone, Copy, Debug)]
struct Piece {
    src: Src,
    start: usize,
    len: usize,
}

/// The add buffer is compacted once it holds this much AND at least half of it is dead (see
/// [`PieceTable::compact_add`]) — far above anything typed by hand, so ordinary editing never
/// pays for the scan.
const ADD_COMPACT_MIN: usize = 16 * 1024 * 1024;

/// A byte buffer with cheap insertions/deletions at an arbitrary position.
pub struct PieceTable {
    origin: Arc<OriginBuf>,
    add: Vec<u8>,
    pieces: Vec<Piece>,
    total: usize,
    cum: Vec<usize>, // cum[i] = number of bytes before piece i
    cum_dirty: bool,
}

impl PieceTable {
    pub fn new(origin: Arc<OriginBuf>) -> Self {
        let n = origin.len();
        let mut pieces = Vec::new();
        if n > 0 {
            pieces.push(Piece {
                src: Src::Origin,
                start: 0,
                len: n,
            });
        }
        Self {
            origin,
            add: Vec::new(),
            pieces,
            total: n,
            cum: Vec::new(),
            cum_dirty: true,
        }
    }

    pub fn empty() -> Self {
        Self::new(Arc::new(OriginBuf::Empty))
    }

    fn buf(&self, src: Src) -> &[u8] {
        match src {
            Src::Origin => self.origin.as_slice(),
            Src::Add => &self.add,
        }
    }

    fn rebuild_cum(&mut self) {
        self.cum.clear();
        let mut s = 0usize;
        for p in &self.pieces {
            self.cum.push(s);
            s += p.len;
        }
        self.cum_dirty = false;
    }

    /// Return `(piece_index, offset_within)` for a byte offset.
    /// For `offset >= total` returns `(pieces.len(), 0)` — the position "at the end".
    fn find(&mut self, offset: usize) -> (usize, usize) {
        if offset >= self.total {
            return (self.pieces.len(), 0);
        }
        if self.cum_dirty {
            self.rebuild_cum();
        }
        // bisect_right(cum, offset) - 1
        let i = self.cum.partition_point(|&c| c <= offset) - 1;
        (i, offset - self.cum[i])
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.total
    }

    /// Read `length` bytes starting at `offset` (sliced across pieces).
    pub fn read(&mut self, offset: usize, length: usize) -> Vec<u8> {
        if length == 0 || offset >= self.total {
            return Vec::new();
        }
        let end = (offset + length).min(self.total);
        let mut remaining = end - offset;
        let (mut i, mut off) = self.find(offset);
        let mut out = Vec::with_capacity(remaining);
        while remaining > 0 && i < self.pieces.len() {
            let p = self.pieces[i];
            let avail = p.len - off;
            let take = avail.min(remaining);
            let s = p.start + off;
            out.extend_from_slice(&self.buf(p.src)[s..s + take]);
            remaining -= take;
            i += 1;
            off = 0;
        }
        out
    }

    /// Insert the bytes `data` at position `offset`.
    pub fn insert(&mut self, offset: usize, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let (i, off) = self.find(offset);
        let add_start = self.add.len();
        self.add.extend_from_slice(data);
        self.total += data.len();
        self.cum_dirty = true;
        // Sequential typing: the insert lands right after the piece that ends at the tail of the
        // add buffer, so that piece simply grows. Without this every keystroke added a piece, and
        // a long editing session paid O(pieces) per edit (insert shift + prefix-sum rebuild).
        if off == 0
            && i > 0
            && let Some(prev) = self.pieces.get_mut(i - 1)
            && prev.src == Src::Add
            && prev.start + prev.len == add_start
        {
            prev.len += data.len();
            return;
        }
        let new_piece = Piece {
            src: Src::Add,
            start: add_start,
            len: data.len(),
        };
        if off == 0 {
            self.pieces.insert(i, new_piece);
        } else {
            let p = self.pieces[i];
            let left = Piece {
                src: p.src,
                start: p.start,
                len: off,
            };
            let right = Piece {
                src: p.src,
                start: p.start + off,
                len: p.len - off,
            };
            self.pieces.splice(i..=i, [left, new_piece, right]);
        }
    }

    /// Delete `length` bytes from `offset`. Return the deleted bytes (for undo).
    pub fn delete(&mut self, offset: usize, length: usize) -> Vec<u8> {
        if length == 0 || offset >= self.total {
            return Vec::new();
        }
        let length = length.min(self.total - offset);
        if length == 0 {
            return Vec::new();
        }
        let deleted = self.read(offset, length);
        let (i, off) = self.find(offset);
        let (end_i, end_off) = self.find(offset + length);
        let mut new_pieces: Vec<Piece> = Vec::with_capacity(2);
        if off > 0 {
            let p = self.pieces[i];
            new_pieces.push(Piece {
                src: p.src,
                start: p.start,
                len: off,
            });
        }
        let end_slice = if end_off > 0 {
            let p = self.pieces[end_i];
            new_pieces.push(Piece {
                src: p.src,
                start: p.start + end_off,
                len: p.len - end_off,
            });
            end_i + 1
        } else {
            end_i
        };
        self.pieces.splice(i..end_slice, new_pieces);
        self.total -= length;
        self.cum_dirty = true;
        self.compact_add(ADD_COMPACT_MIN);
        deleted
    }

    /// Reclaim add-buffer bytes no piece refers to anymore. The buffer is append-only — every
    /// insert grows it (typing, a paste, and each undo / redo re-inserting its text), while a
    /// delete only drops the *pieces* — so a session of big paste / undo / redo cycles kept
    /// every copy ever inserted alive. Runs after a delete, once the buffer holds `min_bytes`
    /// and at least half of it is dead; the live runs are packed in document order. Snapshots
    /// own their copy of the buffer and are not affected.
    fn compact_add(&mut self, min_bytes: usize) {
        if self.add.len() < min_bytes {
            return;
        }
        let is_add = |p: &&mut Piece| p.src == Src::Add;
        let live: usize = self
            .pieces
            .iter()
            .filter(|p| p.src == Src::Add)
            .map(|p| p.len)
            .sum();
        if live > self.add.len() / 2 {
            return;
        }
        let mut packed = Vec::with_capacity(live);
        for piece in self.pieces.iter_mut().filter(is_add) {
            let start = packed.len();
            packed.extend_from_slice(&self.add[piece.start..piece.start + piece.len]);
            piece.start = start;
        }
        self.add = packed;
    }

    /// Stream the entire contents into `w`.
    pub fn write_to<W: std::io::Write>(&self, w: &mut W) -> std::io::Result<()> {
        for p in &self.pieces {
            w.write_all(&self.buf(p.src)[p.start..p.start + p.len])?;
        }
        Ok(())
    }

    /// Current number of pieces (fragmentation diagnostic).
    #[cfg(test)]
    pub fn piece_count(&self) -> usize {
        self.pieces.len()
    }

    /// Immutable snapshot of the contents for background processes (search).
    /// Origin is shared via Arc; the add buffer is copied (it is small — just the typed-in edits).
    pub fn snapshot(&self) -> PieceSnapshot {
        PieceSnapshot {
            origin: Arc::clone(&self.origin),
            add: Arc::from(self.add.as_slice()),
            pieces: Arc::from(self.pieces.as_slice()),
        }
    }

    pub(super) fn origin_arc(&self) -> Arc<OriginBuf> {
        Arc::clone(&self.origin)
    }
}

/// A piece table snapshot: readable from any thread without blocking edits in the UI.
#[derive(Clone)]
pub struct PieceSnapshot {
    origin: Arc<OriginBuf>,
    add: Arc<[u8]>,
    pieces: Arc<[Piece]>,
}

impl PieceSnapshot {
    fn buf(&self, src: Src) -> &[u8] {
        match src {
            Src::Origin => self.origin.as_slice(),
            Src::Add => &self.add,
        }
    }

    /// Walk the contents in chunk slices (zero-copy).
    pub fn for_each_chunk(&self, mut f: impl FnMut(&[u8])) {
        for p in self.pieces.iter() {
            f(&self.buf(p.src)[p.start..p.start + p.len]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(origin: &[u8]) -> PieceTable {
        PieceTable::new(Arc::new(OriginBuf::Mem(origin.to_vec())))
    }

    fn text(p: &mut PieceTable) -> String {
        let n = p.len();
        String::from_utf8(p.read(0, n)).unwrap()
    }

    #[test]
    fn insert_middle() {
        let mut p = pt(b"hello world");
        p.insert(5, b",");
        assert_eq!(text(&mut p), "hello, world");
        assert_eq!(p.len(), 12);
    }

    #[test]
    fn insert_at_ends() {
        let mut p = pt(b"bc");
        p.insert(0, b"a");
        p.insert(3, b"d");
        assert_eq!(text(&mut p), "abcd");
    }

    #[test]
    fn delete_returns_old() {
        let mut p = pt(b"abcdef");
        let old = p.delete(1, 3);
        assert_eq!(old, b"bcd");
        assert_eq!(text(&mut p), "aef");
    }

    #[test]
    fn delete_across_pieces() {
        let mut p = pt(b"abc");
        p.insert(1, b"XY"); // aXYbc
        let old = p.delete(0, 4); // delete across 3 pieces
        assert_eq!(old, b"aXYb");
        assert_eq!(text(&mut p), "c");
    }

    #[test]
    fn empty_origin() {
        let mut p = PieceTable::empty();
        assert_eq!(p.len(), 0);
        p.insert(0, b"hi");
        assert_eq!(text(&mut p), "hi");
    }

    #[test]
    fn sequential_typing_grows_one_piece() {
        // typing char by char at the caret must not fragment the table: the run stays ONE piece
        let mut p = pt(b"ab");
        for (i, ch) in b"hello".iter().enumerate() {
            p.insert(1 + i, &[*ch]);
        }
        assert_eq!(text(&mut p), "ahellob");
        assert_eq!(
            p.piece_count(),
            3,
            "origin head + one typed run + origin tail"
        );
        // an insert elsewhere starts a new piece, and typing continues to coalesce after it
        p.insert(0, b"X");
        p.insert(1, b"Y");
        assert_eq!(text(&mut p), "XYahellob");
        assert_eq!(p.piece_count(), 4);
        // an insert INTO the middle of a typed run still splits it (no false coalescing)
        p.insert(1, b"-");
        assert_eq!(text(&mut p), "X-Yahellob");
        // deleting from a coalesced run and reading back stays consistent
        assert_eq!(p.delete(4, 3), b"hel");
        assert_eq!(text(&mut p), "X-Yalob");
    }

    #[test]
    fn dead_add_bytes_are_reclaimed() {
        // paste / delete cycles (what undo + redo of a big paste amounts to) must not keep
        // every pasted copy alive in the append-only add buffer
        let mut p = pt(b"[]");
        let block = vec![b'x'; 1000];
        for _ in 0..10 {
            p.insert(1, &block);
            assert_eq!(p.delete(1, 1000), block);
        }
        assert_eq!(p.add.len(), 10_000, "nothing reclaimed below the threshold");
        p.insert(1, b"keep");
        p.insert(5, b"-me");
        let snap = p.snapshot(); // owns its own copy of the buffer
        p.insert(0, b"gone");
        p.delete(0, 4);
        p.compact_add(1); // (the delete above ran it with the real, far higher threshold)
        assert_eq!(p.add.len(), 7, "only the live run is left");
        assert_eq!(text(&mut p), "[keep-me]");
        // the table keeps working on the packed buffer: typing still extends the tail run
        p.insert(8, b"!");
        assert_eq!(text(&mut p), "[keep-me!]");
        assert_eq!(p.piece_count(), 3);
        let mut seen = Vec::new();
        snap.for_each_chunk(|c| seen.extend_from_slice(c));
        assert_eq!(seen, b"[keep-me]");
    }

    #[test]
    fn snapshot_is_stable() {
        let mut p = pt(b"abc");
        p.insert(3, b"def");
        let snap = p.snapshot();
        p.delete(0, 6);
        assert_eq!(p.len(), 0);
        let mut out = Vec::new();
        snap.for_each_chunk(|c| out.extend_from_slice(c));
        assert_eq!(out, b"abcdef");
    }

    #[test]
    fn read_partial() {
        let mut p = pt(b"0123456789");
        p.insert(5, b"abc"); // 01234abc56789
        assert_eq!(p.read(3, 7), b"34abc56");
    }
}
