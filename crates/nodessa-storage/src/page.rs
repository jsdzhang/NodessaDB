//! 4 KB page layout: shared header, meta page, slotted data page and
//! free-space map page.

use std::fmt;

use crate::checksum::crc32c_parts;
use crate::error::StorageError;

/// Every page on disk is exactly 4 KB.
pub const PAGE_SIZE: usize = 4096;
/// Size of the common page header in bytes.
pub const PAGE_HEADER_SIZE: usize = 24;

const OFF_TYPE: usize = 0;
const OFF_COUNT: usize = 2;
const OFF_PAGE_ID: usize = 4;
const OFF_LSN: usize = 8;
const OFF_CHECKSUM: usize = 16;
const OFF_NEXT_PAGE: usize = 20;

const META_MAGIC: [u8; 8] = *b"NODESSA\0";
const META_VERSION: u32 = 1;
const OFF_META_MAGIC: usize = PAGE_HEADER_SIZE;
const OFF_META_VERSION: usize = OFF_META_MAGIC + 8;
const OFF_META_PAGE_SIZE: usize = OFF_META_VERSION + 4;
const OFF_META_CHECKPOINT_LSN: usize = OFF_META_PAGE_SIZE + 4;
const OFF_META_ROOT_PAGE: usize = OFF_META_CHECKPOINT_LSN + 8;
const OFF_META_FSM_PAGE: usize = OFF_META_ROOT_PAGE + 4;
const OFF_META_NEXT_TXN_ID: usize = OFF_META_FSM_PAGE + 4;
const OFF_META_NEXT_PAGE_ID: usize = OFF_META_NEXT_TXN_ID + 8;

const SLOT_SIZE: usize = 4;
const MAX_SLOTS: usize = (PAGE_SIZE - PAGE_HEADER_SIZE) / SLOT_SIZE;
const FSM_ENTRY_SIZE: usize = 6;
const FSM_CAPACITY: usize = (PAGE_SIZE - PAGE_HEADER_SIZE) / FSM_ENTRY_SIZE;
const DIRECTORY_ENTRY_SIZE: usize = 4;
/// Number of `u32` entries that fit in one directory page.
pub const DIRECTORY_CAPACITY: usize = (PAGE_SIZE - PAGE_HEADER_SIZE) / DIRECTORY_ENTRY_SIZE;

/// Kind of page stored in a 4 KB page frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PageType {
    Meta = 1,
    Slotted = 2,
    FreeSpaceMap = 3,
    Directory = 4,
}

impl PageType {
    fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Meta),
            2 => Some(Self::Slotted),
            3 => Some(Self::FreeSpaceMap),
            4 => Some(Self::Directory),
            _ => None,
        }
    }
}

fn read_u16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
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

fn write_u16(data: &mut [u8], offset: usize, value: u16) {
    data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(data: &mut [u8], offset: usize, value: u32) {
    data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u64(data: &mut [u8], offset: usize, value: u64) {
    data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

/// A 4 KB page frame with typed accessors.
#[derive(Clone, PartialEq, Eq)]
pub struct Page {
    data: [u8; PAGE_SIZE],
}

impl fmt::Debug for Page {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Page")
            .field("page_type", &self.page_type_raw())
            .field("page_id", &self.page_id())
            .field("page_lsn", &self.page_lsn())
            .field("count", &self.header_count())
            .finish()
    }
}

impl Page {
    /// Creates an all-zero page without a valid header or checksum. Used only
    /// as the placeholder for empty buffer-pool frames.
    pub(crate) fn blank() -> Self {
        Self {
            data: [0u8; PAGE_SIZE],
        }
    }

    /// Creates a zero-filled page of the requested type and id.
    pub fn new(page_type: PageType, page_id: u32) -> Self {
        let mut page = Self {
            data: [0u8; PAGE_SIZE],
        };
        page.data[OFF_TYPE] = page_type as u8;
        write_u32(&mut page.data, OFF_PAGE_ID, page_id);
        page.seal();
        page
    }

    /// Parses page bytes and verifies the checksum.
    pub fn from_bytes(data: [u8; PAGE_SIZE]) -> Result<Self, StorageError> {
        let page = Self { data };
        let page_id = page.page_id();
        if !page.checksum_is_valid() {
            return Err(StorageError::CorruptPage {
                page_id,
                reason: "checksum mismatch",
            });
        }
        if PageType::from_u8(page.data[OFF_TYPE]).is_none() {
            return Err(StorageError::CorruptPage {
                page_id,
                reason: "unknown page type",
            });
        }
        Ok(page)
    }

    /// Returns the raw bytes of the page.
    pub fn as_bytes(&self) -> &[u8; PAGE_SIZE] {
        &self.data
    }

    fn checksum_of(data: &[u8; PAGE_SIZE]) -> u32 {
        // Skip the checksum field itself.
        crc32c_parts(&[&data[..OFF_CHECKSUM], &data[OFF_CHECKSUM + 4..]])
    }

    fn checksum_is_valid(&self) -> bool {
        self.checksum() == Self::checksum_of(&self.data)
    }

    /// Recomputes and stores the checksum for the current page contents.
    pub fn seal(&mut self) {
        let checksum = Self::checksum_of(&self.data);
        write_u32(&mut self.data, OFF_CHECKSUM, checksum);
    }

    /// Returns the stored checksum.
    pub fn checksum(&self) -> u32 {
        read_u32(&self.data, OFF_CHECKSUM)
    }

    /// Returns the page type.
    pub fn page_type(&self) -> PageType {
        PageType::from_u8(self.data[OFF_TYPE]).expect("verified page type")
    }

    fn page_type_raw(&self) -> u8 {
        self.data[OFF_TYPE]
    }

    /// Returns the page id stored in the header.
    pub fn page_id(&self) -> u32 {
        read_u32(&self.data, OFF_PAGE_ID)
    }

    /// Returns the LSN of the last WAL record applied to this page.
    pub fn page_lsn(&self) -> u64 {
        read_u64(&self.data, OFF_LSN)
    }

    /// Sets the page LSN and reseals the page.
    pub fn set_page_lsn(&mut self, lsn: u64) {
        write_u64(&mut self.data, OFF_LSN, lsn);
        self.seal();
    }

    fn header_count(&self) -> u16 {
        read_u16(&self.data, OFF_COUNT)
    }

    fn set_header_count(&mut self, count: u16) {
        write_u16(&mut self.data, OFF_COUNT, count);
    }

    // ---- Meta page -------------------------------------------------------

    /// Builds the meta page from the metadata record.
    pub fn new_meta(meta: &Meta) -> Self {
        let mut page = Self {
            data: [0u8; PAGE_SIZE],
        };
        page.data[OFF_TYPE] = PageType::Meta as u8;
        write_u32(&mut page.data, OFF_PAGE_ID, 0);
        write_u64(&mut page.data, OFF_LSN, meta.checkpoint_lsn);
        page.data[OFF_META_MAGIC..OFF_META_MAGIC + 8].copy_from_slice(&META_MAGIC);
        write_u32(&mut page.data, OFF_META_VERSION, meta.version);
        write_u32(&mut page.data, OFF_META_PAGE_SIZE, meta.page_size);
        write_u64(&mut page.data, OFF_META_CHECKPOINT_LSN, meta.checkpoint_lsn);
        write_u32(&mut page.data, OFF_META_ROOT_PAGE, meta.root_page);
        write_u32(&mut page.data, OFF_META_FSM_PAGE, meta.fsm_page);
        write_u64(&mut page.data, OFF_META_NEXT_TXN_ID, meta.next_txn_id);
        write_u32(&mut page.data, OFF_META_NEXT_PAGE_ID, meta.next_page_id);
        page.seal();
        page
    }

    /// Parses and validates the meta page.
    pub fn parse_meta(&self) -> Result<Meta, StorageError> {
        if self.page_type() != PageType::Meta {
            return Err(StorageError::InvalidFormat(
                "page 0 is not a meta page".into(),
            ));
        }
        if self.data[OFF_META_MAGIC..OFF_META_MAGIC + 8] != META_MAGIC {
            return Err(StorageError::InvalidFormat("bad meta page magic".into()));
        }
        let version = read_u32(&self.data, OFF_META_VERSION);
        if version != META_VERSION {
            return Err(StorageError::InvalidFormat(format!(
                "unsupported meta version {version}"
            )));
        }
        let page_size = read_u32(&self.data, OFF_META_PAGE_SIZE);
        if page_size as usize != PAGE_SIZE {
            return Err(StorageError::InvalidFormat(format!(
                "unsupported page size {page_size}"
            )));
        }
        Ok(Meta {
            version,
            page_size,
            checkpoint_lsn: read_u64(&self.data, OFF_META_CHECKPOINT_LSN),
            root_page: read_u32(&self.data, OFF_META_ROOT_PAGE),
            fsm_page: read_u32(&self.data, OFF_META_FSM_PAGE),
            next_txn_id: read_u64(&self.data, OFF_META_NEXT_TXN_ID),
            next_page_id: read_u32(&self.data, OFF_META_NEXT_PAGE_ID),
        })
    }

    // ---- Slotted data page ----------------------------------------------

    /// Creates an empty slotted data page.
    pub fn new_slotted(page_id: u32) -> Self {
        Self::new(PageType::Slotted, page_id)
    }

    fn expect_slotted(&self) -> Result<(), StorageError> {
        if self.page_type() != PageType::Slotted {
            return Err(StorageError::CorruptPage {
                page_id: self.page_id(),
                reason: "expected a slotted data page",
            });
        }
        Ok(())
    }

    /// Number of slots including deleted ones.
    pub fn slot_count(&self) -> u16 {
        self.header_count()
    }

    fn slot_entry_offset(slot: u16) -> usize {
        PAGE_HEADER_SIZE + slot as usize * SLOT_SIZE
    }

    fn slot_entry(&self, slot: u16) -> (u16, u16) {
        let offset = Self::slot_entry_offset(slot);
        (
            read_u16(&self.data, offset),
            read_u16(&self.data, offset + 2),
        )
    }

    fn set_slot_entry(&mut self, slot: u16, record_offset: u16, len: u16) {
        let offset = Self::slot_entry_offset(slot);
        write_u16(&mut self.data, offset, record_offset);
        write_u16(&mut self.data, offset + 2, len);
    }

    /// Returns the next page id in the page chain, or 0 if none.
    pub fn next_page(&self) -> u32 {
        read_u32(&self.data, OFF_NEXT_PAGE)
    }

    /// Sets the next page id without resealing. Used by the graph layer, which
    /// seals each modified page once at commit.
    pub(crate) fn set_next_page_unsealed(&mut self, next: u32) {
        write_u32(&mut self.data, OFF_NEXT_PAGE, next);
    }

    /// Sets the next page id in the page chain and reseals the page.
    pub fn set_next_page(&mut self, next: u32) {
        self.set_next_page_unsealed(next);
        self.seal();
    }

    /// Returns the record stored in `slot`, or `None` if the slot is deleted
    /// or out of range.
    pub fn read_record(&self, slot: u16) -> Option<&[u8]> {
        self.expect_slotted().ok()?;
        if slot >= self.slot_count() {
            return None;
        }
        let (record_offset, len) = self.slot_entry(slot);
        if record_offset == 0 {
            return None;
        }
        let start = record_offset as usize;
        let end = start.checked_add(len as usize)?;
        if end > PAGE_SIZE {
            return None;
        }
        Some(&self.data[start..end])
    }

    fn lowest_live_offset(&self) -> usize {
        let mut lowest = PAGE_SIZE;
        for slot in 0..self.slot_count() {
            let (record_offset, _) = self.slot_entry(slot);
            if record_offset != 0 {
                lowest = lowest.min(record_offset as usize);
            }
        }
        lowest
    }

    fn free_slot(&self) -> Option<u16> {
        for slot in 0..self.slot_count() {
            let (record_offset, _) = self.slot_entry(slot);
            if record_offset == 0 {
                return Some(slot);
            }
        }
        None
    }

    /// Number of contiguous free bytes between the slot directory and the
    /// record heap.
    pub fn free_contiguous(&self) -> usize {
        if self.expect_slotted().is_err() {
            return 0;
        }
        let slots_end = PAGE_HEADER_SIZE + self.slot_count() as usize * SLOT_SIZE;
        self.lowest_live_offset().saturating_sub(slots_end)
    }

    /// Largest record that could currently be inserted without compaction.
    pub fn max_record_size(&self) -> usize {
        let free = self.free_contiguous();
        if self.free_slot().is_some() {
            free
        } else {
            free.saturating_sub(SLOT_SIZE)
        }
    }

    /// Packs live records toward the end of the page, reclaiming holes left by
    /// deleted records.
    pub fn compact(&mut self) -> Result<(), StorageError> {
        self.expect_slotted()?;
        let mut live: Vec<(u16, Vec<u8>)> = Vec::new();
        for slot in 0..self.slot_count() {
            if let Some(record) = self.read_record(slot) {
                live.push((slot, record.to_vec()));
            }
        }
        for (slot, _) in &live {
            self.set_slot_entry(*slot, 0, 0);
        }
        let mut end = PAGE_SIZE;
        for (slot, record) in live {
            end -= record.len();
            self.data[end..end + record.len()].copy_from_slice(&record);
            let len = u16::try_from(record.len()).expect("page record fits in u16");
            self.set_slot_entry(slot, end as u16, len);
        }
        self.seal();
        Ok(())
    }

    /// Inserts a variable-length record without resealing the checksum.
    pub(crate) fn insert_record_unsealed(&mut self, bytes: &[u8]) -> Result<u16, StorageError> {
        self.expect_slotted()?;
        if bytes.len() > u16::MAX as usize {
            return Err(StorageError::RecordTooLarge);
        }
        let existing_free_slot = self.free_slot();
        let target_count = if existing_free_slot.is_some() {
            self.slot_count()
        } else {
            let next = self.slot_count() as usize + 1;
            if next > MAX_SLOTS {
                return Err(StorageError::PageFull);
            }
            next as u16
        };
        let needed = bytes.len();
        let fits = |page: &Self| {
            let slots_end = PAGE_HEADER_SIZE + target_count as usize * SLOT_SIZE;
            let free_end = page.lowest_live_offset();
            free_end >= slots_end && free_end - slots_end >= needed
        };
        if !fits(self) {
            self.compact()?;
            if !fits(self) {
                return Err(StorageError::PageFull);
            }
        }
        let free_end = self.lowest_live_offset();
        let record_offset = free_end - bytes.len();
        self.data[record_offset..free_end].copy_from_slice(bytes);
        let len = bytes.len() as u16;
        let slot = match existing_free_slot {
            Some(slot) => slot,
            None => {
                let slot = self.slot_count();
                self.set_header_count(slot + 1);
                slot
            }
        };
        self.set_slot_entry(slot, record_offset as u16, len);
        Ok(slot)
    }

    /// Inserts a variable-length record, reusing a deleted slot if possible.
    pub fn insert_record(&mut self, bytes: &[u8]) -> Result<u16, StorageError> {
        let slot = self.insert_record_unsealed(bytes)?;
        self.seal();
        Ok(slot)
    }

    /// Fast path for append-only pages (heap pages, adjacency bucket pages,
    /// catalog pages): no slot is ever deleted, so the last slot points to the
    /// lowest live record offset. Returns `PageFull` without modifying the
    /// page when the record does not fit; never compacts.
    pub(crate) fn append_record_unsealed(&mut self, bytes: &[u8]) -> Result<u16, StorageError> {
        self.expect_slotted()?;
        if bytes.len() > u16::MAX as usize {
            return Err(StorageError::RecordTooLarge);
        }
        let count = self.slot_count();
        if count as usize >= MAX_SLOTS {
            return Err(StorageError::PageFull);
        }
        let new_count = count as usize + 1;
        let slots_end = PAGE_HEADER_SIZE + new_count * SLOT_SIZE;
        let free_end = if count == 0 {
            PAGE_SIZE
        } else {
            self.slot_entry(count - 1).0 as usize
        };
        if free_end < slots_end || free_end - slots_end < bytes.len() {
            return Err(StorageError::PageFull);
        }
        let record_offset = free_end - bytes.len();
        self.data[record_offset..free_end].copy_from_slice(bytes);
        self.set_slot_entry(
            count,
            record_offset as u16,
            u16::try_from(bytes.len()).expect("checked above"),
        );
        self.set_header_count(count + 1);
        Ok(count)
    }

    /// Deletes the record in `slot` without resealing the checksum.
    pub(crate) fn delete_record_unsealed(&mut self, slot: u16) -> Result<(), StorageError> {
        self.expect_slotted()?;
        if slot >= self.slot_count() {
            return Err(StorageError::SlotNotFound);
        }
        let (record_offset, _) = self.slot_entry(slot);
        if record_offset == 0 {
            return Err(StorageError::SlotNotFound);
        }
        self.set_slot_entry(slot, 0, 0);
        Ok(())
    }

    /// Deletes the record in `slot`, leaving a hole to be reclaimed by
    /// compaction.
    pub fn delete_record(&mut self, slot: u16) -> Result<(), StorageError> {
        self.delete_record_unsealed(slot)?;
        self.seal();
        Ok(())
    }

    // ---- Free-space map page --------------------------------------------

    /// Creates an empty free-space map page.
    pub fn new_free_space_map(page_id: u32) -> Self {
        Self::new(PageType::FreeSpaceMap, page_id)
    }

    fn expect_fsm(&self) -> Result<(), StorageError> {
        if self.page_type() != PageType::FreeSpaceMap {
            return Err(StorageError::CorruptPage {
                page_id: self.page_id(),
                reason: "expected a free-space map page",
            });
        }
        Ok(())
    }

    fn fsm_entry_offset(index: usize) -> usize {
        PAGE_HEADER_SIZE + index * FSM_ENTRY_SIZE
    }

    fn fsm_read_entry(&self, index: usize) -> (u32, u16) {
        let offset = Self::fsm_entry_offset(index);
        (
            read_u32(&self.data, offset),
            read_u16(&self.data, offset + 4),
        )
    }

    fn fsm_write_entry(&mut self, index: usize, page_id: u32, free_bytes: u16) {
        let offset = Self::fsm_entry_offset(index);
        write_u32(&mut self.data, offset, page_id);
        write_u16(&mut self.data, offset + 4, free_bytes);
    }

    /// Number of tracked pages.
    pub fn fsm_len(&self) -> u16 {
        self.header_count()
    }

    /// Returns the recorded free bytes for `page_id`.
    pub fn fsm_get(&self, page_id: u32) -> Option<u16> {
        self.expect_fsm().ok()?;
        let count = self.header_count() as usize;
        for index in 0..count {
            let (id, free) = self.fsm_read_entry(index);
            if id == page_id {
                return Some(free);
            }
        }
        None
    }

    /// Inserts or updates a free-space entry. Returns `false` if the map is
    /// full and the page is not already tracked.
    pub fn fsm_set(&mut self, page_id: u32, free_bytes: u16) -> Result<bool, StorageError> {
        self.expect_fsm()?;
        let count = self.header_count() as usize;
        let mut insert_at = count;
        for index in 0..count {
            let (id, _) = self.fsm_read_entry(index);
            if id == page_id {
                self.fsm_write_entry(index, page_id, free_bytes);
                self.seal();
                return Ok(true);
            }
            if id > page_id && insert_at == count {
                insert_at = index;
            }
        }
        if count >= FSM_CAPACITY {
            return Ok(false);
        }
        if insert_at < count {
            let start = Self::fsm_entry_offset(insert_at);
            let end = Self::fsm_entry_offset(count);
            self.data.copy_within(start..end, start + FSM_ENTRY_SIZE);
        }
        self.fsm_write_entry(insert_at, page_id, free_bytes);
        self.set_header_count((count + 1) as u16);
        self.seal();
        Ok(true)
    }

    /// Returns tracked pages whose recorded free space is at least `needed`.
    pub fn fsm_candidates(&self, needed: u16) -> Vec<u32> {
        if self.expect_fsm().is_err() {
            return Vec::new();
        }
        let mut result = Vec::new();
        for index in 0..self.header_count() as usize {
            let (id, free) = self.fsm_read_entry(index);
            if free >= needed {
                result.push(id);
            }
        }
        result
    }

    // ---- Directory page --------------------------------------------------

    /// Creates an empty directory page (an array of `u32` values).
    pub fn new_directory(page_id: u32) -> Self {
        Self::new(PageType::Directory, page_id)
    }

    fn expect_directory(&self) -> Result<(), StorageError> {
        if self.page_type() != PageType::Directory {
            return Err(StorageError::CorruptPage {
                page_id: self.page_id(),
                reason: "expected a directory page",
            });
        }
        Ok(())
    }

    fn directory_offset(index: usize) -> usize {
        PAGE_HEADER_SIZE + index * DIRECTORY_ENTRY_SIZE
    }

    /// Reads a directory entry.
    pub fn directory_get(&self, index: usize) -> Option<u32> {
        self.expect_directory().ok()?;
        if index >= DIRECTORY_CAPACITY {
            return None;
        }
        Some(read_u32(&self.data, Self::directory_offset(index)))
    }

    /// Writes a directory entry without resealing.
    pub(crate) fn directory_set_unsealed(
        &mut self,
        index: usize,
        value: u32,
    ) -> Result<(), StorageError> {
        self.expect_directory()?;
        if index >= DIRECTORY_CAPACITY {
            return Err(StorageError::InvalidFormat(format!(
                "directory index {index} out of range"
            )));
        }
        write_u32(&mut self.data, Self::directory_offset(index), value);
        Ok(())
    }

    /// Writes a directory entry and reseals the page.
    pub fn directory_set(&mut self, index: usize, value: u32) -> Result<(), StorageError> {
        self.directory_set_unsealed(index, value)?;
        self.seal();
        Ok(())
    }

    /// Applies a raw byte patch near the end of recovery replay. The complete
    /// sequence of patches for a record restores a valid sealed page.
    pub(crate) fn apply_patch(&mut self, offset: usize, bytes: &[u8]) -> Result<(), StorageError> {
        let end = offset
            .checked_add(bytes.len())
            .ok_or_else(|| StorageError::InvalidFormat("patch offset overflow".into()))?;
        if end > PAGE_SIZE {
            return Err(StorageError::InvalidFormat(format!(
                "patch [{offset}..{end}) is out of page bounds"
            )));
        }
        self.data[offset..end].copy_from_slice(bytes);
        Ok(())
    }
}

/// Metadata stored in page 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub version: u32,
    pub page_size: u32,
    pub checkpoint_lsn: u64,
    pub root_page: u32,
    pub fsm_page: u32,
    pub next_txn_id: u64,
    pub next_page_id: u32,
}

impl Default for Meta {
    fn default() -> Self {
        Self {
            version: META_VERSION,
            page_size: PAGE_SIZE as u32,
            checkpoint_lsn: 0,
            root_page: 0,
            fsm_page: 0,
            next_txn_id: 1,
            next_page_id: 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::HashMap;

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
    }

    fn verify_live(page: &Page, live: &HashMap<u16, Vec<u8>>) {
        for slot in 0..page.slot_count() {
            match live.get(&slot) {
                Some(expected) => assert_eq!(page.read_record(slot), Some(expected.as_slice())),
                None => assert_eq!(page.read_record(slot), None),
            }
        }
        assert_eq!(page.read_record(page.slot_count()), None);
    }

    #[test]
    fn slotted_page_100k_random_insert_delete() {
        let mut page = Page::new_slotted(7);
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut live: HashMap<u16, Vec<u8>> = HashMap::new();
        let mut inserts = 0u64;
        let mut deletes = 0u64;
        let mut full = 0u64;

        for step in 0..100_000u32 {
            let do_insert = live.is_empty() || rng.next() % 100 < 55;
            if do_insert {
                let len = (rng.next() % 160) as usize;
                let mut record = vec![0u8; len];
                for byte in &mut record {
                    *byte = rng.next() as u8;
                }
                match page.insert_record(&record) {
                    Ok(slot) => {
                        assert!(!live.contains_key(&slot));
                        live.insert(slot, record);
                        inserts += 1;
                    }
                    Err(StorageError::PageFull) => full += 1,
                    Err(err) => panic!("unexpected insert error: {err}"),
                }
            } else {
                let index = (rng.next() as usize) % live.len();
                let slot = *live.keys().nth(index).expect("live slot");
                let expected = live.get(&slot).expect("live record").clone();
                assert_eq!(page.read_record(slot), Some(expected.as_slice()));
                page.delete_record(slot).expect("delete live slot");
                assert_eq!(page.read_record(slot), None);
                assert!(matches!(
                    page.delete_record(slot),
                    Err(StorageError::SlotNotFound)
                ));
                live.remove(&slot);
                deletes += 1;
            }
            if step % 1000 == 0 {
                verify_live(&page, &live);
            }
        }

        verify_live(&page, &live);
        assert!(inserts > 10_000, "inserts = {inserts}");
        assert!(deletes > 10_000, "deletes = {deletes}");
        assert!(full > 0, "page should have hit PageFull at least once");
        let reparsed = Page::from_bytes(*page.as_bytes()).expect("valid page bytes");
        assert_eq!(reparsed, page);
    }

    #[test]
    fn checksum_detects_corrupted_page() {
        let mut page = Page::new_slotted(3);
        page.insert_record(b"hello world").unwrap();
        let original = *page.as_bytes();
        for offset in [0usize, 3, 7, 15, 21, PAGE_HEADER_SIZE + 100, PAGE_SIZE - 1] {
            let mut bytes = original;
            bytes[offset] ^= 0x01;
            assert!(
                matches!(
                    Page::from_bytes(bytes),
                    Err(StorageError::CorruptPage { .. })
                ),
                "corruption at offset {offset} was not detected"
            );
        }
        assert!(Page::from_bytes(original).is_ok());
    }

    #[test]
    fn empty_inserts_do_not_overlap_live_records() {
        let mut page = Page::new_slotted(11);
        let payload = vec![0x5A; 3500];
        let slot = page.insert_record(&payload).unwrap();
        let mut live = HashMap::new();
        live.insert(slot, payload);
        let mut empty_count = 0u32;
        loop {
            match page.insert_record(&[]) {
                Ok(slot) => {
                    live.insert(slot, Vec::new());
                    empty_count += 1;
                }
                Err(StorageError::PageFull) => break,
                Err(err) => panic!("unexpected insert error: {err}"),
            }
        }
        assert!(empty_count > 10, "empty inserts = {empty_count}");
        verify_live(&page, &live);
        assert_eq!(Page::from_bytes(*page.as_bytes()).unwrap(), page);
    }

    #[test]
    fn page_full_and_reuse_after_delete() {
        let mut page = Page::new_slotted(9);
        let mut slots = Vec::new();
        let record = vec![0xAB; 512];
        while let Ok(slot) = page.insert_record(&record) {
            slots.push(slot);
        }
        assert!(matches!(
            page.insert_record(&record),
            Err(StorageError::PageFull)
        ));
        let slot = slots[0];
        page.delete_record(slot).unwrap();
        assert_eq!(page.read_record(slot), None);
        let reused = page.insert_record(&record).expect("space was freed");
        assert_eq!(reused, slot, "deleted slot should be reused");
        assert_eq!(page.read_record(reused), Some(record.as_slice()));
    }

    proptest! {
        #[test]
        fn meta_page_encode_decode_roundtrip(
            checkpoint_lsn in any::<u64>(),
            root_page in any::<u32>(),
            fsm_page in any::<u32>(),
            next_txn_id in any::<u64>(),
            next_page_id in any::<u32>(),
        ) {
            let meta = Meta {
                version: 1,
                page_size: PAGE_SIZE as u32,
                checkpoint_lsn,
                root_page,
                fsm_page,
                next_txn_id,
                next_page_id,
            };
            let page = Page::new_meta(&meta);
            let bytes = *page.as_bytes();
            let decoded = Page::from_bytes(bytes).unwrap();
            prop_assert_eq!(decoded.parse_meta().unwrap(), meta);
            prop_assert_eq!(decoded, page);
        }

        #[test]
        fn slotted_page_roundtrip_random_ops(
            ops in prop::collection::vec(
                prop_oneof![
                    prop::collection::vec(any::<u8>(), 0..256).prop_map(Op::Insert),
                    any::<u16>().prop_map(Op::Delete),
                ],
                0..300,
            )
        ) {
            let mut page = Page::new_slotted(42);
            let mut live: HashMap<u16, Vec<u8>> = HashMap::new();
            for op in ops {
                match op {
                    Op::Insert(bytes) => match page.insert_record(&bytes) {
                        Ok(slot) => {
                            prop_assert!(!live.contains_key(&slot));
                            live.insert(slot, bytes);
                        }
                        Err(StorageError::PageFull) => {}
                        Err(err) => prop_assert!(false, "insert failed: {err}"),
                    },
                    Op::Delete(slot) => {
                        let expected = live.remove(&slot);
                        let result = page.delete_record(slot);
                        prop_assert_eq!(expected.is_some(), result.is_ok());
                        prop_assert_eq!(page.read_record(slot), None);
                    }
                }
            }
            let bytes = *page.as_bytes();
            let decoded = Page::from_bytes(bytes).unwrap();
            prop_assert_eq!(&decoded, &page);
            for slot in 0..=page.slot_count() {
                prop_assert_eq!(
                    page.read_record(slot).map(|r| r.to_vec()),
                    live.get(&slot).cloned()
                );
            }
        }
    }

    #[derive(Debug, Clone)]
    enum Op {
        Insert(Vec<u8>),
        Delete(u16),
    }
}
