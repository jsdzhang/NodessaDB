//! Stage 1 storage engine: a tiny transactional key/value store on top of
//! slotted pages, WAL, buffer pool and checkpointing.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::buffer_pool::{BufferPool, DEFAULT_POOL_FRAMES};
use crate::error::StorageError;
use crate::file::FileManager;
use crate::page::{Meta, PAGE_HEADER_SIZE, PAGE_SIZE, Page, PageType};
use crate::wal::{RecordKind, Wal, WalRecord};

/// Largest record that can fit in one empty slotted page (key + value + 2-byte
/// key length prefix + one slot entry).
const MAX_RECORD_BYTES: usize = PAGE_SIZE - PAGE_HEADER_SIZE - 4;

#[derive(Debug)]
struct SavedPage {
    page: Page,
    dirty: bool,
    existed: bool,
}

#[derive(Debug)]
struct Transaction {
    txn_id: u64,
    prev_lsn: u64,
    saved: BTreeMap<u32, SavedPage>,
    saved_meta: Meta,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum KvOp {
    Put { key: Vec<u8>, value: Vec<u8> },
    Delete { key: Vec<u8> },
}

impl KvOp {
    fn encode(&self) -> Result<Vec<u8>, StorageError> {
        match self {
            Self::Put { key, value } => {
                if key.len() > u16::MAX as usize || key.len() + value.len() + 2 > MAX_RECORD_BYTES {
                    return Err(StorageError::RecordTooLarge);
                }
                let mut bytes = Vec::with_capacity(3 + key.len() + value.len());
                bytes.push(1);
                bytes.extend_from_slice(&(key.len() as u16).to_le_bytes());
                bytes.extend_from_slice(key);
                bytes.extend_from_slice(value);
                Ok(bytes)
            }
            Self::Delete { key } => {
                if key.len() > u16::MAX as usize {
                    return Err(StorageError::RecordTooLarge);
                }
                let mut bytes = Vec::with_capacity(3 + key.len());
                bytes.push(2);
                bytes.extend_from_slice(&(key.len() as u16).to_le_bytes());
                bytes.extend_from_slice(key);
                Ok(bytes)
            }
        }
    }

    fn decode(bytes: &[u8]) -> Result<Self, StorageError> {
        if bytes.len() < 3 {
            return Err(StorageError::Wal("truncated KV payload".into()));
        }
        let op = bytes[0];
        let key_len = u16::from_le_bytes([bytes[1], bytes[2]]) as usize;
        let key_end = 3usize
            .checked_add(key_len)
            .ok_or_else(|| StorageError::Wal("bad key length".into()))?;
        if key_end > bytes.len() {
            return Err(StorageError::Wal("KV key length out of bounds".into()));
        }
        let key = bytes[3..key_end].to_vec();
        match op {
            1 => Ok(Self::Put {
                key,
                value: bytes[key_end..].to_vec(),
            }),
            2 => Ok(Self::Delete { key }),
            _ => Err(StorageError::Wal(format!("unknown KV op {op}"))),
        }
    }
}

fn encode_record(key: &[u8], value: &[u8]) -> Result<Vec<u8>, StorageError> {
    if key.len() > u16::MAX as usize || 2 + key.len() + value.len() > MAX_RECORD_BYTES {
        return Err(StorageError::RecordTooLarge);
    }
    let mut record = Vec::with_capacity(2 + key.len() + value.len());
    record.extend_from_slice(&(key.len() as u16).to_le_bytes());
    record.extend_from_slice(key);
    record.extend_from_slice(value);
    Ok(record)
}

fn split_record(record: &[u8]) -> Option<(&[u8], &[u8])> {
    if record.len() < 2 {
        return None;
    }
    let key_len = u16::from_le_bytes([record[0], record[1]]) as usize;
    let key_end = 2usize.checked_add(key_len)?;
    if key_end > record.len() {
        return None;
    }
    Some((&record[2..key_end], &record[key_end..]))
}

fn unpin_result<T>(
    pool: &mut BufferPool,
    frame: usize,
    result: Result<T, StorageError>,
) -> Result<T, StorageError> {
    let unpinned = pool.unpin(frame);
    match result {
        Err(err) => {
            let _ = unpinned;
            Err(err)
        }
        Ok(value) => {
            unpinned?;
            Ok(value)
        }
    }
}

fn wal_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".wal");
    PathBuf::from(os)
}

/// Transactional key/value storage engine.
#[derive(Debug)]
pub struct Storage {
    pool: BufferPool,
    wal: Wal,
    meta: Meta,
    txn: Option<Transaction>,
}

impl Storage {
    /// Opens (or creates) a database file and recovers committed WAL updates.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Self::open_with_capacity(path, DEFAULT_POOL_FRAMES)
    }

    /// Opens a database with a specific buffer pool capacity (frames).
    pub fn open_with_capacity(
        path: impl AsRef<Path>,
        pool_frames: usize,
    ) -> Result<Self, StorageError> {
        let path = path.as_ref().to_path_buf();
        let mut file = FileManager::open(&path)?;
        let fresh = file.is_empty()?;
        let mut meta = if fresh {
            let meta = Meta::default();
            let meta_page = Page::new_meta(&meta);
            file.write_page(0, &meta_page)?;
            file.sync()?;
            meta
        } else {
            let page = file.read_page(0)?;
            let mut meta = page.parse_meta()?;
            let pages = file.page_count()?;
            if pages == 0 {
                return Err(StorageError::InvalidFormat(
                    "database has no meta page".into(),
                ));
            }
            meta.next_page_id = meta.next_page_id.max(pages);
            meta
        };

        let wal_path = wal_path_for(&path);
        let (mut wal, records) = Wal::open(&wal_path, meta.checkpoint_lsn)?;
        if fresh {
            wal.discard_all(0)?;
            meta.next_txn_id = 1;
        }
        let pool = BufferPool::new(file, pool_frames)?;
        let mut storage = Self {
            pool,
            wal,
            meta,
            txn: None,
        };
        if !fresh {
            storage.recover(&records)?;
        }
        storage.meta.next_txn_id = storage
            .meta
            .next_txn_id
            .max(storage.wal.max_txn_id().saturating_add(1))
            .max(1);
        Ok(storage)
    }

    /// Returns the current metadata (for inspection in tests).
    pub fn meta(&self) -> Meta {
        self.meta
    }

    /// Returns whether a transaction is currently active.
    pub fn in_transaction(&self) -> bool {
        self.txn.is_some()
    }

    fn recover(&mut self, records: &[WalRecord]) -> Result<(), StorageError> {
        let checkpoint = self.meta.checkpoint_lsn;
        let mut committed: HashSet<u64> = HashSet::new();
        for record in records {
            if record.lsn <= checkpoint {
                continue;
            }
            match record.kind {
                RecordKind::Commit => {
                    committed.insert(record.txn_id);
                }
                RecordKind::Abort => {
                    committed.remove(&record.txn_id);
                }
                _ => {}
            }
        }
        let updates: Vec<(u64, u64, KvOp)> = records
            .iter()
            .filter(|record| {
                record.lsn > checkpoint
                    && record.kind == RecordKind::Update
                    && committed.contains(&record.txn_id)
            })
            .map(|record| Ok((record.lsn, record.txn_id, KvOp::decode(&record.data)?)))
            .collect::<Result<Vec<_>, StorageError>>()?;
        for (lsn, _txn_id, op) in updates {
            self.apply_kv_op(&op, lsn)?;
        }
        Ok(())
    }

    // ---- Transaction API -------------------------------------------------

    /// Starts a transaction. Only one write transaction may be active at a
    /// time in stage 1.
    pub fn begin(&mut self) -> Result<(), StorageError> {
        if self.txn.is_some() {
            return Err(StorageError::TransactionActive);
        }
        let txn_id = self.meta.next_txn_id;
        let next_txn_id = txn_id
            .checked_add(1)
            .ok_or_else(|| StorageError::InvalidFormat("transaction id overflow".into()))?;
        let lsn = self.wal.append(txn_id, 0, RecordKind::Begin, &[])?;
        self.meta.next_txn_id = next_txn_id;
        self.txn = Some(Transaction {
            txn_id,
            prev_lsn: lsn,
            saved: BTreeMap::new(),
            saved_meta: self.meta,
        });
        Ok(())
    }

    fn require_txn(&self) -> Result<(), StorageError> {
        if self.txn.is_some() {
            Ok(())
        } else {
            Err(StorageError::NoActiveTransaction)
        }
    }

    /// Inserts or replaces a key inside the active transaction.
    pub fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), StorageError> {
        self.require_txn()?;
        let op = KvOp::Put {
            key: key.to_vec(),
            value: value.to_vec(),
        };
        self.log_and_apply(op)
    }

    /// Deletes a key inside the active transaction.
    pub fn delete(&mut self, key: &[u8]) -> Result<(), StorageError> {
        self.require_txn()?;
        let op = KvOp::Delete { key: key.to_vec() };
        if key.len() > u16::MAX as usize {
            return Err(StorageError::RecordTooLarge);
        }
        self.log_and_apply(op)
    }

    fn log_and_apply(&mut self, op: KvOp) -> Result<(), StorageError> {
        let payload = op.encode()?;
        let (txn_id, prev_lsn) = match self.txn.as_ref() {
            Some(txn) => (txn.txn_id, txn.prev_lsn),
            None => return Err(StorageError::NoActiveTransaction),
        };
        let lsn = self
            .wal
            .append(txn_id, prev_lsn, RecordKind::Update, &payload)?;
        if let Some(txn) = self.txn.as_mut() {
            txn.prev_lsn = lsn;
        }
        self.apply_kv_op(&op, lsn)
    }

    /// Commits the active transaction: the commit record is fsynced before
    /// this returns.
    pub fn commit(&mut self) -> Result<(), StorageError> {
        let (txn_id, prev_lsn) = match self.txn.as_ref() {
            Some(txn) => (txn.txn_id, txn.prev_lsn),
            None => return Err(StorageError::NoActiveTransaction),
        };
        self.wal.append(txn_id, prev_lsn, RecordKind::Commit, &[])?;
        self.wal.sync()?;
        // Committed pages become evictable now; they still obey the
        // write-ahead rule because the WAL was just fsynced.
        self.pool.clear_uncommitted();
        self.txn = None;
        Ok(())
    }

    /// Aborts the active transaction, restoring all pages and metadata touched
    /// since `begin`.
    pub fn abort(&mut self) -> Result<(), StorageError> {
        let Some(txn) = self.txn.take() else {
            return Err(StorageError::NoActiveTransaction);
        };
        for (page_id, saved) in &txn.saved {
            if saved.existed {
                let frame = self.pool.frame_index(*page_id).ok_or_else(|| {
                    StorageError::InvalidFormat(format!("page {page_id} missing during rollback"))
                })?;
                self.pool
                    .restore_frame(frame, saved.page.clone(), saved.dirty);
            } else {
                self.pool.remove_page(*page_id);
            }
        }
        self.meta = txn.saved_meta;
        self.wal
            .append(txn.txn_id, txn.prev_lsn, RecordKind::Abort, &[])?;
        Ok(())
    }

    /// Autocommit convenience: begin, put, commit.
    pub fn set(&mut self, key: &[u8], value: &[u8]) -> Result<(), StorageError> {
        self.begin()?;
        if let Err(err) = self.put(key, value) {
            let _ = self.abort();
            return Err(err);
        }
        if let Err(err) = self.commit() {
            let _ = self.abort();
            return Err(err);
        }
        Ok(())
    }

    /// Reads the value for `key`, including uncommitted changes of the active
    /// transaction.
    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, StorageError> {
        let Some((page_id, slot)) = self.find_record(key)? else {
            return Ok(None);
        };
        let frame = self.pool.fetch_page(page_id, &mut self.wal)?;
        let value = {
            let page = self.pool.page(frame);
            let record = page.read_record(slot);
            record
                .and_then(split_record)
                .map(|(_, value)| value.to_vec())
        };
        let result = match value {
            Some(value) => Ok(Some(value)),
            None => Err(StorageError::CorruptPage {
                page_id,
                reason: "record disappeared after lookup",
            }),
        };
        unpin_result(&mut self.pool, frame, result)
    }

    // ---- Checkpoint ------------------------------------------------------

    /// Flushes dirty pages, writes a checkpoint record, updates the meta page
    /// and truncates the WAL.
    pub fn checkpoint(&mut self) -> Result<(), StorageError> {
        if self.txn.is_some() {
            return Err(StorageError::TransactionActive);
        }
        self.pool.flush_all(&mut self.wal)?;
        let lsn = self.wal.append(0, 0, RecordKind::Checkpoint, &[])?;
        self.wal.sync()?;
        self.meta.checkpoint_lsn = lsn;
        let meta_page = Page::new_meta(&self.meta);
        self.pool.file_mut().write_page(0, &meta_page)?;
        self.pool.file_mut().sync()?;
        self.wal.truncate_after_checkpoint()?;
        Ok(())
    }

    // ---- Internal KV/page machinery -------------------------------------

    fn snapshot_existing(&mut self, page_id: u32, frame: usize) {
        if self.txn.is_none() {
            return;
        }
        let page = self.pool.page(frame).clone();
        let dirty = self.pool.is_dirty(frame);
        if let Some(txn) = self.txn.as_mut() {
            txn.saved.entry(page_id).or_insert(SavedPage {
                page,
                dirty,
                existed: true,
            });
        }
    }

    fn touch_page(&mut self, frame: usize, lsn: u64) {
        let page = self.pool.page_mut(frame);
        if lsn > page.page_lsn() {
            page.set_page_lsn(lsn);
        }
        self.pool.mark_dirty(frame);
        if self.txn.is_some() {
            self.pool.mark_uncommitted(frame);
        }
    }

    fn find_record(&mut self, key: &[u8]) -> Result<Option<(u32, u16)>, StorageError> {
        let mut page_id = self.meta.root_page;
        let mut steps = 0u32;
        let max_steps = self.meta.next_page_id.saturating_add(1);
        while page_id != 0 {
            steps += 1;
            if steps > max_steps {
                return Err(StorageError::CorruptPage {
                    page_id,
                    reason: "cycle in KV page chain",
                });
            }
            let frame = self.pool.fetch_page(page_id, &mut self.wal)?;
            let (found, next) = {
                let page = self.pool.page(frame);
                let mut found = None;
                for slot in 0..page.slot_count() {
                    if let Some(record) = page.read_record(slot)
                        && let Some((record_key, _)) = split_record(record)
                        && record_key == key
                    {
                        found = Some(slot);
                        break;
                    }
                }
                (found, page.next_page())
            };
            unpin_result(&mut self.pool, frame, Ok(()))?;
            if let Some(slot) = found {
                return Ok(Some((page_id, slot)));
            }
            page_id = next;
        }
        Ok(None)
    }

    fn apply_kv_op(&mut self, op: &KvOp, lsn: u64) -> Result<(), StorageError> {
        match op {
            KvOp::Put { key, value } => self.apply_put(key, value, lsn),
            KvOp::Delete { key } => {
                if let Some((page_id, slot)) = self.find_record(key)? {
                    self.delete_slot(page_id, slot, lsn)?;
                }
                Ok(())
            }
        }
    }

    fn apply_put(&mut self, key: &[u8], value: &[u8], lsn: u64) -> Result<(), StorageError> {
        let record = encode_record(key, value)?;
        if let Some((page_id, slot)) = self.find_record(key)? {
            self.delete_slot(page_id, slot, lsn)?;
        }
        let needed = record.len();
        let needed_u16 = u16::try_from(needed).map_err(|_| StorageError::RecordTooLarge)?;

        // Try pages suggested by the free-space map first.
        if self.meta.fsm_page != 0 {
            let fsm_pid = self.meta.fsm_page;
            let frame = self.pool.fetch_page(fsm_pid, &mut self.wal)?;
            let candidates = self.pool.page(frame).fsm_candidates(needed_u16);
            unpin_result(&mut self.pool, frame, Ok(()))?;
            for page_id in candidates {
                match self.try_insert_into_page(page_id, &record, lsn)? {
                    true => return Ok(()),
                    false => continue,
                }
            }
        }

        // Fallback: scan the slotted-page chain for a page with room.
        let mut page_id = self.meta.root_page;
        let mut steps = 0u32;
        let max_steps = self.meta.next_page_id.saturating_add(1);
        let mut last_page = 0u32;
        while page_id != 0 {
            steps += 1;
            if steps > max_steps {
                return Err(StorageError::CorruptPage {
                    page_id,
                    reason: "cycle in KV page chain",
                });
            }
            last_page = page_id;
            let next = {
                let frame = self.pool.fetch_page(page_id, &mut self.wal)?;
                let next = self.pool.page(frame).next_page();
                unpin_result(&mut self.pool, frame, Ok(()))?;
                next
            };
            if self.try_insert_into_page(page_id, &record, lsn)? {
                return Ok(());
            }
            page_id = next;
        }

        // No page has room: allocate a new slotted page, insert and link it.
        let (new_page_id, frame) = self.create_tracked_page(PageType::Slotted, lsn)?;
        self.snapshot_existing(new_page_id, frame);
        let inserted = {
            let page = self.pool.page_mut(frame);
            page.insert_record(&record)
        };
        if let Err(err) = inserted {
            return unpin_result(&mut self.pool, frame, Err(err));
        }
        let free = {
            let page = self.pool.page_mut(frame);
            page.free_contiguous().min(u16::MAX as usize) as u16
        };
        self.touch_page(frame, lsn);
        unpin_result(&mut self.pool, frame, Ok(()))?;
        self.update_fsm_entry(new_page_id, free, lsn)?;
        if self.meta.root_page == 0 {
            self.meta.root_page = new_page_id;
        } else {
            self.link_after(last_page, new_page_id, lsn)?;
        }
        Ok(())
    }

    /// Tries to insert `record` into `page_id`. Returns `Ok(false)` if the page
    /// is full (and its free-space entry was refreshed).
    fn try_insert_into_page(
        &mut self,
        page_id: u32,
        record: &[u8],
        lsn: u64,
    ) -> Result<bool, StorageError> {
        let frame = self.pool.fetch_page(page_id, &mut self.wal)?;
        // Snapshot before the attempt: `insert_record` may compact the page
        // before discovering that the record still does not fit.
        self.snapshot_existing(page_id, frame);
        let before = {
            let page = self.pool.page(frame).clone();
            let dirty = self.pool.is_dirty(frame);
            (page, dirty)
        };
        let inserted = {
            let page = self.pool.page_mut(frame);
            page.insert_record(record)
        };
        match inserted {
            Ok(_) => {
                let free = {
                    let page = self.pool.page(frame);
                    page.free_contiguous().min(u16::MAX as usize) as u16
                };
                self.touch_page(frame, lsn);
                unpin_result(&mut self.pool, frame, Ok(()))?;
                self.update_fsm_entry(page_id, free, lsn)?;
                Ok(true)
            }
            Err(StorageError::PageFull) => {
                self.pool.restore_frame(frame, before.0, before.1);
                let free = self
                    .pool
                    .page(frame)
                    .free_contiguous()
                    .min(u16::MAX as usize) as u16;
                unpin_result(&mut self.pool, frame, Ok(()))?;
                self.update_fsm_entry(page_id, free, lsn)?;
                Ok(false)
            }
            Err(err) => unpin_result(&mut self.pool, frame, Err(err)),
        }
    }

    fn delete_slot(&mut self, page_id: u32, slot: u16, lsn: u64) -> Result<(), StorageError> {
        let frame = self.pool.fetch_page(page_id, &mut self.wal)?;
        self.snapshot_existing(page_id, frame);
        let deleted = {
            let page = self.pool.page_mut(frame);
            page.delete_record(slot)
        };
        if let Err(err) = deleted {
            return unpin_result(&mut self.pool, frame, Err(err));
        }
        let free = {
            let page = self.pool.page_mut(frame);
            page.free_contiguous().min(u16::MAX as usize) as u16
        };
        self.touch_page(frame, lsn);
        unpin_result(&mut self.pool, frame, Ok(()))?;
        self.update_fsm_entry(page_id, free, lsn)?;
        Ok(())
    }

    fn link_after(&mut self, page_id: u32, next_page: u32, lsn: u64) -> Result<(), StorageError> {
        let frame = self.pool.fetch_page(page_id, &mut self.wal)?;
        self.snapshot_existing(page_id, frame);
        let updated = {
            let page = self.pool.page_mut(frame);
            page.set_next_page(next_page);
            (page.next_page(), ())
        };
        let result = if updated.0 == next_page {
            self.touch_page(frame, lsn);
            Ok(())
        } else {
            Err(StorageError::CorruptPage {
                page_id,
                reason: "failed to update next page pointer",
            })
        };
        unpin_result(&mut self.pool, frame, result)
    }

    fn update_fsm_entry(
        &mut self,
        data_page: u32,
        free: u16,
        lsn: u64,
    ) -> Result<(), StorageError> {
        let fsm_page = if self.meta.fsm_page == 0 {
            let (page_id, frame) = self.create_tracked_page(PageType::FreeSpaceMap, lsn)?;
            unpin_result(&mut self.pool, frame, Ok(()))?;
            self.meta.fsm_page = page_id;
            page_id
        } else {
            self.meta.fsm_page
        };
        let frame = self.pool.fetch_page(fsm_page, &mut self.wal)?;
        self.snapshot_existing(fsm_page, frame);
        let result = {
            let page = self.pool.page_mut(frame);
            page.fsm_set(data_page, free).map(|_| ())
        };
        match result {
            Ok(()) => {
                self.touch_page(frame, lsn);
                unpin_result(&mut self.pool, frame, Ok(()))
            }
            Err(err) => unpin_result(&mut self.pool, frame, Err(err)),
        }
    }

    fn create_tracked_page(
        &mut self,
        page_type: PageType,
        lsn: u64,
    ) -> Result<(u32, usize), StorageError> {
        let page_id = self.meta.next_page_id;
        let next_page_id = page_id
            .checked_add(1)
            .ok_or_else(|| StorageError::InvalidFormat("page id overflow".into()))?;
        let mut page = match page_type {
            PageType::Slotted => Page::new_slotted(page_id),
            PageType::FreeSpaceMap => Page::new_free_space_map(page_id),
            PageType::Meta => {
                return Err(StorageError::InvalidFormat(
                    "cannot allocate a second meta page".into(),
                ));
            }
            PageType::Directory => {
                return Err(StorageError::InvalidFormat(
                    "the KV storage engine does not allocate directory pages".into(),
                ));
            }
        };
        page.set_page_lsn(lsn);
        let uncommitted = self.txn.is_some();
        let frame = self
            .pool
            .create_page(page_id, page, &mut self.wal, uncommitted)?;
        self.meta.next_page_id = next_page_id;
        if let Some(txn) = self.txn.as_mut() {
            txn.saved.insert(
                page_id,
                SavedPage {
                    page: Page::new_slotted(page_id),
                    dirty: true,
                    existed: false,
                },
            );
        }
        Ok((page_id, frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn kv_op_encode_decode_roundtrip(op in prop_oneof![
            (prop::collection::vec(any::<u8>(), 0..512), prop::collection::vec(any::<u8>(), 0..3000))
                .prop_map(|(key, value)| KvOp::Put { key, value }),
            prop::collection::vec(any::<u8>(), 0..512).prop_map(|key| KvOp::Delete { key }),
        ]) {
            let bytes = op.encode().unwrap();
            prop_assert_eq!(KvOp::decode(&bytes).unwrap(), op);
        }
    }

    #[test]
    fn record_with_oversized_key_is_rejected() {
        let key = vec![0u8; u16::MAX as usize + 1];
        assert!(matches!(
            encode_record(&key, b"v"),
            Err(StorageError::RecordTooLarge)
        ));
    }
}
