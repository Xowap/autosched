//! SQLite write-ahead log parsing.
//!
//! The layout is defined by <https://www.sqlite.org/fileformat2.html#walformat>:
//! a 32-byte header followed by frames of `24-byte header + page_size` bytes.
//! Every field is a big-endian 32-bit integer; only the *checksum input* is
//! interpreted in the byte order announced by the magic number
//! (`0x377f0682` = little-endian words, `0x377f0683` = big-endian words).
//!
//! The checksum is cumulative: the header checksum covers the first 24 bytes
//! of the header (with a zero initial state), and every frame's checksum
//! continues the chain over its first 8 bytes and the whole page. A frame is
//! valid only if its salts match the header and the chain verifies, which is
//! what protects us from torn writes and from stale frames left over from a
//! previous checkpoint.
//!
//! Nothing here touches the filesystem: [`WalScan`] is fed bytes by the
//! caller (spec `07-replication.md` §Tests asks for the parser to be unit
//! tested on real WAL files, which the tests in this module do).

use crate::error::WalError;

/// Size of the WAL header.
pub const HEADER_SIZE: usize = 32;
/// Size of a frame header; the page bytes follow it.
pub const FRAME_HEADER_SIZE: usize = 24;
/// Magic of a WAL whose checksums use little-endian words (x86, ARM).
pub const MAGIC_LE: u32 = 0x377f_0682;
/// Magic of a WAL whose checksums use big-endian words.
pub const MAGIC_BE: u32 = 0x377f_0683;
/// The only WAL file format version in existence.
pub const VERSION: u32 = 3_007_000;

fn be_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// The 32 bytes at the start of a WAL file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalHeader {
    /// `0x377f0682` (little-endian checksums) or `0x377f0683`.
    pub magic: u32,
    /// File format version; [`VERSION`] for every WAL SQLite writes.
    pub version: u32,
    /// Database page size in bytes.
    pub page_size: u32,
    /// Incremented (and randomized) every time the WAL is reset.
    pub checkpoint_seq: u32,
    /// Salt-1, copied into every frame of this WAL "run".
    pub salt1: u32,
    /// Salt-2, copied into every frame of this WAL "run".
    pub salt2: u32,
    /// Checksum of the first 24 header bytes, as stored.
    pub checksum: (u32, u32),
    /// The raw header bytes, so a shipped object can repeat them verbatim.
    pub bytes: [u8; HEADER_SIZE],
}

impl WalHeader {
    /// Parses and verifies the 32-byte WAL header.
    pub fn parse(bytes: &[u8]) -> Result<Self, WalError> {
        if bytes.len() < HEADER_SIZE {
            return Err(WalError::HeaderTooShort {
                got: bytes.len(),
                expected: HEADER_SIZE,
            });
        }
        let magic = be_u32(bytes, 0);
        if magic != MAGIC_LE && magic != MAGIC_BE {
            return Err(WalError::BadMagic(magic));
        }
        let version = be_u32(bytes, 4);
        if version != VERSION {
            return Err(WalError::BadVersion(version));
        }
        let page_size = be_u32(bytes, 8);
        if !page_size.is_power_of_two() || !(512..=65_536).contains(&page_size) {
            return Err(WalError::BadPageSize(page_size));
        }
        let stored = (be_u32(bytes, 24), be_u32(bytes, 28));
        let computed = checksum(magic, (0, 0), &bytes[..24])?;
        if stored != computed {
            return Err(WalError::HeaderChecksum {
                stored_1: stored.0,
                stored_2: stored.1,
                computed_1: computed.0,
                computed_2: computed.1,
            });
        }
        let mut raw = [0u8; HEADER_SIZE];
        raw.copy_from_slice(&bytes[..HEADER_SIZE]);
        Ok(Self {
            magic,
            version,
            page_size,
            checkpoint_seq: be_u32(bytes, 12),
            salt1: be_u32(bytes, 16),
            salt2: be_u32(bytes, 20),
            checksum: stored,
            bytes: raw,
        })
    }

    /// The salt pair every frame of this WAL run must carry.
    pub fn salts(&self) -> (u32, u32) {
        (self.salt1, self.salt2)
    }

    /// What identifies one WAL "run": a checkpoint resets the WAL, which
    /// changes all three.
    pub fn run(&self) -> WalRun {
        WalRun {
            page_size: self.page_size,
            checkpoint_seq: self.checkpoint_seq,
            salt1: self.salt1,
            salt2: self.salt2,
        }
    }

    /// The checksum state after the header, i.e. the starting state of the
    /// first frame's chain.
    pub fn checksum_state(&self) -> (u32, u32) {
        self.checksum
    }
}

/// The identity of one WAL file "run" (everything SQLite changes when it
/// resets the WAL after a checkpoint).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalRun {
    /// Page size of the WAL.
    pub page_size: u32,
    /// Checkpoint sequence number.
    pub checkpoint_seq: u32,
    /// Salt-1.
    pub salt1: u32,
    /// Salt-2.
    pub salt2: u32,
}

/// The page size recorded in the header of a *database* file (offset 16, two
/// big-endian bytes; the value 1 means 65536).
pub fn database_page_size(database: &[u8]) -> Result<u32, WalError> {
    const MAGIC: &[u8] = b"SQLite format 3\0";
    if database.len() < 100 || &database[..MAGIC.len()] != MAGIC {
        return Err(WalError::NotADatabase {
            bytes: database.len(),
        });
    }
    let raw = u16::from_be_bytes([database[16], database[17]]);
    Ok(if raw == 1 { 65_536 } else { u32::from(raw) })
}

/// The SQLite WAL checksum (`s0 += x(2i) + s1; s1 += x(2i+1) + s0`).
/// `data` is read as 32-bit words in the byte order announced by `magic` and
/// must be a multiple of 8 bytes long; the returned pair continues the chain
/// of `state`.
pub fn checksum(magic: u32, state: (u32, u32), data: &[u8]) -> Result<(u32, u32), WalError> {
    if !data.len().is_multiple_of(8) {
        return Err(WalError::UnalignedChecksum(data.len()));
    }
    let big_endian = magic == MAGIC_BE;
    let (mut s0, mut s1) = state;
    for chunk in data.as_chunks::<8>().0 {
        let pair: [u8; 4] = chunk[..4].try_into().expect("4 bytes");
        let next: [u8; 4] = chunk[4..].try_into().expect("4 bytes");
        let (x0, x1) = if big_endian {
            (u32::from_be_bytes(pair), u32::from_be_bytes(next))
        } else {
            (u32::from_le_bytes(pair), u32::from_le_bytes(next))
        };
        s0 = s0.wrapping_add(x0).wrapping_add(s1);
        s1 = s1.wrapping_add(x1).wrapping_add(s0);
    }
    Ok((s0, s1))
}

/// One verified frame of a WAL file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    /// Page number this frame replaces (1-based).
    pub page_number: u32,
    /// Size of the database in pages after this frame commits the
    /// transaction, or `0` when the frame is in the middle of one.
    pub db_size: u32,
    /// Byte offset of the frame header inside the WAL file.
    pub offset: u64,
}

impl Frame {
    /// A commit frame closes a transaction and carries the new database size.
    pub fn is_commit(&self) -> bool {
        self.db_size != 0
    }

    /// Byte offset just past this frame (header + page).
    pub fn end(&self, page_size: u32) -> u64 {
        self.offset + FRAME_HEADER_SIZE as u64 + page_size as u64
    }

    /// Byte range of the page data inside the WAL file.
    pub fn page_range(&self, page_size: u32) -> std::ops::Range<usize> {
        let start = self.offset as usize + FRAME_HEADER_SIZE;
        start..start + page_size as usize
    }
}

/// Incremental reader over the frames of one WAL file.
///
/// [`WalScan::push`] consumes bytes from [`WalScan::next_offset`] onwards and
/// stops before the first frame that is incomplete, carries stale salts or
/// breaks the checksum chain — a WAL is being appended to while we read it,
/// so "stop at the last valid frame" is the contract. The frames it returns
/// are verified; [`WalScan::next_offset`] advances past them.
#[derive(Debug, Clone)]
pub struct WalScan {
    header: WalHeader,
    state: (u32, u32),
    next_offset: u64,
}

impl WalScan {
    /// A scanner positioned at the first frame of `header`.
    pub fn new(header: WalHeader) -> Self {
        Self::resume(header, header.checksum_state())
    }

    /// A scanner positioned at the first frame of `header`, continuing the
    /// checksum chain from `state` — the state the previous object of the same
    /// WAL run ended on. Shipped objects are contiguous frame ranges, so only
    /// the first frame of a WAL run chains from the header itself
    /// ([`WalScan::new`]).
    pub fn resume(header: WalHeader, state: (u32, u32)) -> Self {
        Self {
            header,
            state,
            next_offset: HEADER_SIZE as u64,
        }
    }

    /// The checksum state after the frames parsed so far; the chain the next
    /// frames (in this object or in the next one of the run) must continue.
    pub fn state(&self) -> (u32, u32) {
        self.state
    }

    /// Offset of the next frame header to parse.
    pub fn next_offset(&self) -> u64 {
        self.next_offset
    }

    /// Parses as many complete, valid frames as `data` (which starts at
    /// [`WalScan::next_offset`]) contains.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<Frame>, WalError> {
        let page_size = self.header.page_size as usize;
        let stride = FRAME_HEADER_SIZE + page_size;
        let mut frames = Vec::new();
        let mut cursor = 0usize;

        while cursor + stride <= data.len() {
            let header = &data[cursor..cursor + FRAME_HEADER_SIZE];
            let page_number = be_u32(header, 0);
            let db_size = be_u32(header, 4);
            let salts = (be_u32(header, 8), be_u32(header, 12));
            let stored = (be_u32(header, 16), be_u32(header, 20));

            // Stale frames from a previous checkpoint, a torn write, or
            // nothing but zeros: this WAL run ends here.
            if salts != self.header.salts() {
                break;
            }
            if page_number == 0 || page_number > 0xffff_fffe {
                break;
            }
            let page = &data[cursor + FRAME_HEADER_SIZE..cursor + stride];
            let mut state = checksum(self.header.magic, self.state, &header[..8])?;
            state = checksum(self.header.magic, state, page)?;
            if state != stored {
                break;
            }

            self.state = state;
            frames.push(Frame {
                page_number,
                db_size,
                offset: self.next_offset + cursor as u64,
            });
            cursor += stride;
        }

        self.next_offset += cursor as u64;
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use autosched_db::connect;
    use sea_orm::ConnectionTrait;

    /// The first 24 bytes of a real WAL header written by SQLite 3.45 on
    /// little-endian hardware (magic, version, page size, checkpoint seq,
    /// salt-1, salt-2).
    #[rustfmt::skip]
    const REAL_HEADER_24: [u8; 24] = [
        0x37, 0x7f, 0x06, 0x82, 0x00, 0x2d, 0xe2, 0x18,
        0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x28, 0xb9, 0xd4, 0x9f, 0x68, 0x6f, 0x25, 0xf2,
    ];

    /// `checksum` over [`REAL_HEADER_24`], computed by an independent Python
    /// implementation (not by this crate's code) for both byte orders. The
    /// little-endian pair is the one SQLite stored in the header
    /// (`74bbbc3b 1ec90348`, last 8 bytes of the same WAL header).
    #[test]
    fn checksum_matches_an_independent_implementation() {
        assert_eq!(
            checksum(MAGIC_LE, (0, 0), &REAL_HEADER_24).expect("checksum"),
            (0x74bb_bc3b, 0x1ec9_0348)
        );
        assert_eq!(
            checksum(MAGIC_BE, (0, 0), &REAL_HEADER_24).expect("checksum"),
            (0x3ebe_bb71, 0x4e06_c919)
        );
    }

    #[test]
    fn checksum_rejects_unaligned_input() {
        assert_eq!(
            checksum(MAGIC_LE, (0, 0), &[0; 12]),
            Err(WalError::UnalignedChecksum(12))
        );
    }

    #[test]
    fn database_page_size_comes_from_the_file_header() {
        let mut db = vec![0u8; 4096];
        db[..16].copy_from_slice(b"SQLite format 3\0");
        db[16..18].copy_from_slice(&4096u16.to_be_bytes());
        assert_eq!(database_page_size(&db).expect("page size"), 4096);

        // 1 means 65536, the value does not fit in two bytes.
        db[16..18].copy_from_slice(&1u16.to_be_bytes());
        assert_eq!(database_page_size(&db).expect("page size"), 65_536);

        assert_eq!(
            database_page_size(b"not a database"),
            Err(WalError::NotADatabase { bytes: 14 })
        );
    }

    #[test]
    fn header_rejects_foreign_bytes() {
        assert_eq!(
            WalHeader::parse(&[0; 8]),
            Err(WalError::HeaderTooShort {
                got: 8,
                expected: HEADER_SIZE
            })
        );
        let mut bytes = [0u8; HEADER_SIZE];
        assert_eq!(WalHeader::parse(&bytes), Err(WalError::BadMagic(0)));

        bytes[..4].copy_from_slice(&MAGIC_LE.to_be_bytes());
        assert_eq!(WalHeader::parse(&bytes), Err(WalError::BadVersion(0)));

        bytes[4..8].copy_from_slice(&VERSION.to_be_bytes());
        assert_eq!(WalHeader::parse(&bytes), Err(WalError::BadPageSize(0)));

        bytes[8..12].copy_from_slice(&4096u32.to_be_bytes());
        assert!(matches!(
            WalHeader::parse(&bytes),
            Err(WalError::HeaderChecksum { .. })
        ));
    }

    /// A WAL written by SQLite itself: header, frames, commit frames.
    #[tokio::test]
    async fn parses_a_wal_written_by_sqlite() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("app.db");
        let db = connect(&db_path).await.expect("connect");
        db.execute_unprepared("CREATE TABLE t(a INTEGER PRIMARY KEY, b TEXT)")
            .await
            .expect("create table");
        for i in 0..5 {
            db.execute_unprepared(&format!("INSERT INTO t(b) VALUES ('row-{i}')"))
                .await
                .expect("insert");
        }

        let bytes = std::fs::read(wal_path(&db_path)).expect("read wal");
        let header = WalHeader::parse(&bytes).expect("header");
        assert_eq!(header.magic, MAGIC_LE);
        assert_eq!(header.version, VERSION);
        assert_eq!(header.page_size, 4096);

        let mut scan = WalScan::new(header);
        let frames = scan.push(&bytes[HEADER_SIZE..]).expect("frames");
        assert!(!frames.is_empty());
        assert_eq!(scan.next_offset() as usize, bytes.len(), "whole wal parsed");

        let commits: Vec<&Frame> = frames.iter().filter(|frame| frame.is_commit()).collect();
        assert!(!commits.is_empty(), "SQLite committed something");
        let final_size = commits.last().expect("last commit").db_size;
        assert!(final_size >= 2, "the committed database grew: {final_size}");
        for frame in &frames {
            assert!(frame.page_number >= 1 && frame.page_number <= final_size);
        }
        // Re-reading the same bytes yields nothing new.
        assert!(scan.push(&[]).expect("no-op").is_empty());
    }

    /// Truncating the WAL mid-frame is what a concurrent writer looks like:
    /// the parser must keep the frames before it and stop.
    #[tokio::test]
    async fn stops_at_a_torn_frame() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_, bytes) = real_wal(dir.path()).await;
        let header = WalHeader::parse(&bytes).expect("header");
        let page_size = header.page_size as usize;
        let stride = FRAME_HEADER_SIZE + page_size;
        assert!(bytes.len() > HEADER_SIZE + stride, "at least two frames");

        let mut complete = WalScan::new(header);
        let all = complete.push(&bytes[HEADER_SIZE..]).expect("frames");
        assert!(all.len() >= 2);

        let torn = &bytes[..HEADER_SIZE + stride + stride / 2];
        let mut scan = WalScan::new(header);
        let frames = scan.push(&torn[HEADER_SIZE..]).expect("frames");
        assert_eq!(frames.len(), 1, "the incomplete frame is not returned");
        assert_eq!(scan.next_offset(), (HEADER_SIZE + stride) as u64);
    }

    /// A frame carrying other salts belongs to a previous WAL run.
    #[tokio::test]
    async fn stops_when_the_salts_change() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_, bytes) = real_wal(dir.path()).await;
        let header = WalHeader::parse(&bytes).expect("header");
        let page_size = header.page_size as usize;
        let stride = FRAME_HEADER_SIZE + page_size;

        let mut corrupted = bytes.clone();
        corrupted[HEADER_SIZE + stride + 8..HEADER_SIZE + stride + 12]
            .copy_from_slice(&header.salt1.wrapping_add(1).to_be_bytes());
        let mut scan = WalScan::new(header);
        let frames = scan.push(&corrupted[HEADER_SIZE..]).expect("frames");
        assert_eq!(frames.len(), 1);
    }

    /// Flipping a page byte breaks the cumulative checksum chain.
    #[tokio::test]
    async fn stops_on_a_broken_checksum() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_, bytes) = real_wal(dir.path()).await;
        let header = WalHeader::parse(&bytes).expect("header");

        let mut corrupted = bytes.clone();
        corrupted[HEADER_SIZE + FRAME_HEADER_SIZE + 8] ^= 0xff;
        let mut scan = WalScan::new(header);
        let frames = scan.push(&corrupted[HEADER_SIZE..]).expect("frames");
        assert!(frames.is_empty(), "the very first frame is rejected");
    }

    /// Big-endian checksums: SQLite writes them on big-endian hardware. We
    /// rebuild the same WAL with `magic = 0x377f0683` and recomputed
    /// checksums (the checksum function is verified against the independent
    /// vector above) and check the scan accepts the frames.
    #[tokio::test]
    async fn follows_a_big_endian_wal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (_, bytes) = real_wal(dir.path()).await;
        let le = WalHeader::parse(&bytes).expect("header");
        let page_size = le.page_size as usize;
        let stride = FRAME_HEADER_SIZE + page_size;

        let mut be = bytes.clone();
        be[..4].copy_from_slice(&MAGIC_BE.to_be_bytes());
        let header_checksum = checksum(MAGIC_BE, (0, 0), &be[..24]).expect("header checksum");
        be[24..28].copy_from_slice(&header_checksum.0.to_be_bytes());
        be[28..32].copy_from_slice(&header_checksum.1.to_be_bytes());
        let mut state = header_checksum;
        let mut offset = HEADER_SIZE;
        while offset + stride <= be.len() {
            state = checksum(MAGIC_BE, state, &be[offset..offset + 8]).expect("frame header");
            state = checksum(
                MAGIC_BE,
                state,
                &be[offset + FRAME_HEADER_SIZE..offset + stride],
            )
            .expect("page");
            be[offset + 16..offset + 20].copy_from_slice(&state.0.to_be_bytes());
            be[offset + 20..offset + 24].copy_from_slice(&state.1.to_be_bytes());
            offset += stride;
        }

        let header = WalHeader::parse(&be).expect("big-endian header");
        assert_eq!(header.magic, MAGIC_BE);
        let mut scan = WalScan::new(header);
        let frames = scan.push(&be[HEADER_SIZE..]).expect("frames");
        assert_eq!(scan.next_offset() as usize, be.len());
        assert!(frames.iter().any(|frame| frame.is_commit()));

        // The same bytes read as little-endian do not verify.
        let lying = WalHeader {
            magic: MAGIC_LE,
            ..header
        };
        let mut scan = WalScan::new(lying);
        assert!(scan.push(&be[HEADER_SIZE..]).expect("frames").is_empty());
    }

    fn wal_path(db_path: &std::path::Path) -> std::path::PathBuf {
        std::path::PathBuf::from(format!("{}-wal", db_path.display()))
    }

    /// Creates a real SQLite WAL and returns its bytes.
    async fn real_wal(dir: &std::path::Path) -> (std::path::PathBuf, Vec<u8>) {
        let db_path = dir.join("wal.db");
        let db = connect(&db_path).await.expect("connect");
        db.execute_unprepared("CREATE TABLE t(a INTEGER PRIMARY KEY, b TEXT)")
            .await
            .expect("create table");
        for i in 0..40 {
            db.execute_unprepared(&format!("INSERT INTO t(b) VALUES ('row-{i}')"))
                .await
                .expect("insert");
        }
        let bytes = std::fs::read(wal_path(&db_path)).expect("read wal");
        drop(db);
        (db_path, bytes)
    }
}
