//! Write-ahead log: append-only frames with CRC32C, fsync and recovery scan.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::checksum::crc32c;
use crate::error::StorageError;

const FRAME_MAGIC: u32 = 0x4E44_5741; // "NDWA" in little-endian bytes
const MAX_FRAME_BODY: usize = 16 * 1024 * 1024;
const BODY_HEADER_SIZE: usize = 8 + 8 + 8 + 1 + 4;

/// Kind of WAL record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RecordKind {
    Begin = 1,
    Update = 2,
    Commit = 3,
    Abort = 4,
    Checkpoint = 5,
}

impl RecordKind {
    fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Begin),
            2 => Some(Self::Update),
            3 => Some(Self::Commit),
            4 => Some(Self::Abort),
            5 => Some(Self::Checkpoint),
            _ => None,
        }
    }
}

/// A decoded WAL record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalRecord {
    pub lsn: u64,
    pub txn_id: u64,
    pub prev_lsn: u64,
    pub kind: RecordKind,
    pub data: Vec<u8>,
}

fn read_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn read_u64(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
        data[offset + 4],
        data[offset + 5],
        data[offset + 6],
        data[offset + 7],
    ])
}

fn encode_frame(record: &WalRecord) -> Result<Vec<u8>, StorageError> {
    let body_len = BODY_HEADER_SIZE + record.data.len();
    if body_len > MAX_FRAME_BODY || record.data.len() > u32::MAX as usize {
        return Err(StorageError::Wal("record payload is too large".into()));
    }
    let mut body = Vec::with_capacity(body_len);
    body.extend_from_slice(&record.lsn.to_le_bytes());
    body.extend_from_slice(&record.txn_id.to_le_bytes());
    body.extend_from_slice(&record.prev_lsn.to_le_bytes());
    body.push(record.kind as u8);
    body.extend_from_slice(&(record.data.len() as u32).to_le_bytes());
    body.extend_from_slice(&record.data);

    let mut frame = Vec::with_capacity(8 + body_len + 4);
    frame.extend_from_slice(&FRAME_MAGIC.to_le_bytes());
    frame.extend_from_slice(&(body_len as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    frame.extend_from_slice(&crc32c(&body).to_le_bytes());
    Ok(frame)
}

fn decode_body(body: &[u8]) -> Option<WalRecord> {
    if body.len() < BODY_HEADER_SIZE {
        return None;
    }
    let lsn = read_u64(body, 0);
    let txn_id = read_u64(body, 8);
    let prev_lsn = read_u64(body, 16);
    let kind = RecordKind::from_u8(body[24])?;
    let data_len = read_u32(body, 25) as usize;
    if BODY_HEADER_SIZE.checked_add(data_len)? != body.len() {
        return None;
    }
    Some(WalRecord {
        lsn,
        txn_id,
        prev_lsn,
        kind,
        data: body[BODY_HEADER_SIZE..].to_vec(),
    })
}

/// Append-only write-ahead log file.
#[derive(Debug)]
pub struct Wal {
    file: File,
    path: PathBuf,
    next_lsn: u64,
    last_lsn: u64,
    flushed_lsn: u64,
    write_offset: u64,
    max_txn_id: u64,
}

impl Wal {
    /// Opens the WAL, scans valid records from the start and repairs a torn
    /// tail by truncating at the end of the last valid frame.
    ///
    /// `base_lsn` is the checkpoint LSN from the meta page.
    pub fn open(
        path: impl AsRef<Path>,
        base_lsn: u64,
    ) -> Result<(Self, Vec<WalRecord>), StorageError> {
        let path = path.as_ref().to_path_buf();
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        let file_len = file.metadata()?.len();
        let mut records = Vec::new();
        let mut offset: u64 = 0;
        let mut max_txn_id: u64 = 0;
        let mut max_lsn: u64 = 0;

        loop {
            if offset + 8 > file_len {
                break;
            }
            let mut header = [0u8; 8];
            if file.seek(SeekFrom::Start(offset)).is_err() || file.read_exact(&mut header).is_err()
            {
                break;
            }
            let magic = read_u32(&header, 0);
            let body_len = read_u32(&header, 4) as usize;
            if magic != FRAME_MAGIC || !(BODY_HEADER_SIZE..=MAX_FRAME_BODY).contains(&body_len) {
                break;
            }
            let frame_len = 8u64 + body_len as u64 + 4;
            if offset + frame_len > file_len {
                break;
            }
            let mut rest = vec![0u8; body_len + 4];
            if file.read_exact(&mut rest).is_err() {
                break;
            }
            let stored_crc = read_u32(&rest, body_len);
            let body = &rest[..body_len];
            if crc32c(body) != stored_crc {
                break;
            }
            let Some(record) = decode_body(body) else {
                break;
            };
            max_txn_id = max_txn_id.max(record.txn_id);
            max_lsn = max_lsn.max(record.lsn);
            records.push(record);
            offset += frame_len;
        }

        if offset < file_len {
            file.set_len(offset)?;
            file.sync_all()?;
        }

        let last_lsn = base_lsn.max(max_lsn);
        let next_lsn = last_lsn.saturating_add(1);
        let flushed_lsn = base_lsn.min(last_lsn);
        Ok((
            Self {
                file,
                path,
                next_lsn,
                last_lsn,
                flushed_lsn,
                write_offset: offset,
                max_txn_id,
            },
            records,
        ))
    }

    /// Returns the WAL file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Highest LSN assigned so far.
    pub fn last_lsn(&self) -> u64 {
        self.last_lsn
    }

    /// Next LSN that will be assigned.
    pub fn next_lsn(&self) -> u64 {
        self.next_lsn
    }

    /// Highest LSN known to be fsynced.
    pub fn flushed_lsn(&self) -> u64 {
        self.flushed_lsn
    }

    /// Highest transaction id seen in the log.
    pub fn max_txn_id(&self) -> u64 {
        self.max_txn_id
    }

    /// Appends a record and returns its LSN. The record is not fsynced until
    /// [`Wal::sync`] or [`Wal::ensure_flushed`] is called.
    pub fn append(
        &mut self,
        txn_id: u64,
        prev_lsn: u64,
        kind: RecordKind,
        data: &[u8],
    ) -> Result<u64, StorageError> {
        let lsn = self.next_lsn;
        let record = WalRecord {
            lsn,
            txn_id,
            prev_lsn,
            kind,
            data: data.to_vec(),
        };
        let frame = encode_frame(&record)?;
        self.file.seek(SeekFrom::Start(self.write_offset))?;
        self.file.write_all(&frame)?;
        self.write_offset += frame.len() as u64;
        self.last_lsn = lsn;
        self.next_lsn += 1;
        self.max_txn_id = self.max_txn_id.max(txn_id);
        Ok(lsn)
    }

    /// Fsyncs all appended records.
    pub fn sync(&mut self) -> Result<(), StorageError> {
        self.file.sync_all()?;
        self.flushed_lsn = self.last_lsn;
        Ok(())
    }

    /// Ensures all records up to and including `lsn` are durable.
    pub fn ensure_flushed(&mut self, lsn: u64) -> Result<(), StorageError> {
        if lsn == 0 || lsn <= self.flushed_lsn {
            return Ok(());
        }
        if lsn > self.last_lsn {
            return Err(StorageError::Wal(format!(
                "cannot flush page at LSN {lsn}: log ends at {}",
                self.last_lsn
            )));
        }
        self.sync()
    }

    /// Discards all WAL contents (used when starting a fresh database with a
    /// stale WAL file) and resets LSN bookkeeping to `base_lsn`.
    pub fn discard_all(&mut self, base_lsn: u64) -> Result<(), StorageError> {
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.sync_all()?;
        self.write_offset = 0;
        self.last_lsn = base_lsn;
        self.next_lsn = base_lsn.saturating_add(1);
        self.flushed_lsn = base_lsn;
        self.max_txn_id = 0;
        Ok(())
    }

    /// Truncates the log after a successful checkpoint. LSNs keep advancing so
    /// that checkpoint LSNs remain monotonic across restarts.
    pub fn truncate_after_checkpoint(&mut self) -> Result<(), StorageError> {
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.sync_all()?;
        self.write_offset = 0;
        self.flushed_lsn = self.last_lsn;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::io::Write;

    fn kind_strategy() -> impl Strategy<Value = RecordKind> {
        prop_oneof![
            Just(RecordKind::Begin),
            Just(RecordKind::Update),
            Just(RecordKind::Commit),
            Just(RecordKind::Abort),
            Just(RecordKind::Checkpoint),
        ]
    }

    proptest! {
        #[test]
        fn wal_frame_encode_decode_roundtrip(
            lsn in any::<u64>(),
            txn_id in any::<u64>(),
            prev_lsn in any::<u64>(),
            kind in kind_strategy(),
            data in prop::collection::vec(any::<u8>(), 0..4096),
        ) {
            let record = WalRecord { lsn, txn_id, prev_lsn, kind, data };
            let frame = encode_frame(&record).unwrap();
            prop_assert_eq!(&frame[..4], &FRAME_MAGIC.to_le_bytes());
            let body_len = read_u32(&frame, 4) as usize;
            prop_assert_eq!(frame.len(), 8 + body_len + 4);
            let body = &frame[8..8 + body_len];
            prop_assert_eq!(read_u32(&frame, 8 + body_len), crc32c(body));
            prop_assert_eq!(decode_body(body).unwrap(), record);
        }
    }

    #[test]
    fn torn_tail_is_truncated_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.wal");
        let (mut wal, records) = Wal::open(&path, 0).unwrap();
        assert!(records.is_empty());
        let lsn = wal.append(1, 0, RecordKind::Begin, &[]).unwrap();
        wal.append(1, lsn, RecordKind::Commit, &[]).unwrap();
        wal.sync().unwrap();
        drop(wal);

        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&[0xAA; 13]).unwrap();
        drop(file);

        let (mut wal, records) = Wal::open(&path, 0).unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].kind, RecordKind::Begin);
        assert_eq!(records[1].kind, RecordKind::Commit);
        let file_len_after_repair = std::fs::metadata(&path).unwrap().len();
        wal.append(2, 0, RecordKind::Commit, b"x").unwrap();
        wal.sync().unwrap();
        drop(wal);

        let (_wal, records) = Wal::open(&path, 0).unwrap();
        assert_eq!(records.len(), 3);
        assert_eq!(records[2].data, b"x");
        assert!(std::fs::metadata(&path).unwrap().len() > file_len_after_repair);
    }
}
