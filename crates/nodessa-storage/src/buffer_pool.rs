//! Fixed-size buffer pool with pin counts, dirty flags and Clock eviction.

use std::collections::HashMap;

use crate::error::StorageError;
use crate::file::FileManager;
use crate::page::Page;
use crate::wal::Wal;

/// Default number of 4 KB frames kept in memory.
pub const DEFAULT_POOL_FRAMES: usize = 64;

#[derive(Debug)]
struct Frame {
    page: Page,
    page_id: Option<u32>,
    pinned: u32,
    dirty: bool,
    /// True while the page holds changes of the active transaction. Such a
    /// frame must never be evicted (no-steal), otherwise uncommitted data
    /// could reach the database file.
    uncommitted: bool,
    ref_bit: bool,
}

impl Frame {
    fn empty() -> Self {
        Self {
            page: Page::blank(),
            page_id: None,
            pinned: 0,
            dirty: false,
            uncommitted: false,
            ref_bit: false,
        }
    }
}

/// Page cache over a [`FileManager`].
///
/// Dirty pages are only written back through [`BufferPool::flush_all`] or
/// Clock eviction; both enforce the write-ahead rule by asking the WAL to
/// flush up to the page LSN before writing the page.
#[derive(Debug)]
pub struct BufferPool {
    file: FileManager,
    frames: Vec<Frame>,
    page_table: HashMap<u32, usize>,
    clock_hand: usize,
}

impl BufferPool {
    /// Wraps an opened file manager in a buffer pool with `capacity` frames.
    pub fn new(file: FileManager, capacity: usize) -> Result<Self, StorageError> {
        if capacity == 0 {
            return Err(StorageError::InvalidFormat(
                "buffer pool capacity must be positive".into(),
            ));
        }
        let frames = (0..capacity).map(|_| Frame::empty()).collect();
        Ok(Self {
            file,
            frames,
            page_table: HashMap::new(),
            clock_hand: 0,
        })
    }

    /// Number of frames in the pool.
    pub fn capacity(&self) -> usize {
        self.frames.len()
    }

    /// Mutable access to the underlying file manager (used for meta page I/O).
    pub fn file_mut(&mut self) -> &mut FileManager {
        &mut self.file
    }

    /// Immutable access to the underlying file manager.
    pub fn file(&self) -> &FileManager {
        &self.file
    }

    /// Returns the frame index holding `page_id`, if cached.
    pub fn frame_index(&self, page_id: u32) -> Option<usize> {
        self.page_table.get(&page_id).copied()
    }

    /// Returns the page in a frame.
    pub fn page(&self, frame: usize) -> &Page {
        &self.frames[frame].page
    }

    /// Returns the page id stored in a frame.
    pub fn page_id(&self, frame: usize) -> Option<u32> {
        self.frames[frame].page_id
    }

    /// Returns whether a frame is dirty.
    pub fn is_dirty(&self, frame: usize) -> bool {
        self.frames[frame].dirty
    }

    /// Number of dirty frames currently in the pool.
    pub fn dirty_count(&self) -> usize {
        self.frames.iter().filter(|frame| frame.dirty).count()
    }

    /// Mutable access to a frame's page. Callers must call [`BufferPool::mark_dirty`]
    /// when modifying it.
    pub fn page_mut(&mut self, frame: usize) -> &mut Page {
        &mut self.frames[frame].page
    }

    /// Marks a frame dirty.
    pub fn mark_dirty(&mut self, frame: usize) {
        self.frames[frame].dirty = true;
    }

    /// Marks a frame as belonging to the active transaction so it cannot be
    /// evicted before commit or abort.
    pub fn mark_uncommitted(&mut self, frame: usize) {
        self.frames[frame].uncommitted = true;
    }

    /// Makes all dirty frames evictable again after a successful commit.
    pub fn clear_uncommitted(&mut self) {
        for frame in &mut self.frames {
            frame.uncommitted = false;
        }
    }

    /// Restores a frame to a previously saved page image and dirty flag.
    pub fn restore_frame(&mut self, frame: usize, page: Page, dirty: bool) {
        self.frames[frame].page = page;
        self.frames[frame].dirty = dirty;
        self.frames[frame].uncommitted = false;
        self.frames[frame].ref_bit = true;
    }

    /// Returns frame indices of dirty pages belonging to the active
    /// transaction, ordered by page id. Graph-store commits log these pages.
    pub fn uncommitted_dirty_frames(&self) -> Vec<usize> {
        let mut frames: Vec<(u32, usize)> = self
            .frames
            .iter()
            .enumerate()
            .filter_map(|(index, frame)| {
                if frame.dirty && frame.uncommitted {
                    frame.page_id.map(|page_id| (page_id, index))
                } else {
                    None
                }
            })
            .collect();
        frames.sort_unstable();
        frames.into_iter().map(|(_, index)| index).collect()
    }

    /// Overwrites a cached frame with a recovered page image and marks it
    /// dirty and committed. Returns `false` if the page was not cached.
    pub fn replace_cached_page(&mut self, page_id: u32, page: Page) -> bool {
        if let Some(&frame) = self.page_table.get(&page_id) {
            self.frames[frame].page = page;
            self.frames[frame].dirty = true;
            self.frames[frame].uncommitted = false;
            self.frames[frame].ref_bit = true;
            return true;
        }
        false
    }

    /// Removes a frame from the table and resets it (used to undo page
    /// allocations during transaction rollback).
    pub fn remove_page(&mut self, page_id: u32) {
        if let Some(frame) = self.page_table.remove(&page_id) {
            self.frames[frame] = Frame::empty();
        }
    }

    /// Decrements the pin count of a frame.
    pub fn unpin(&mut self, frame: usize) -> Result<(), StorageError> {
        let pinned = &mut self.frames[frame].pinned;
        if *pinned == 0 {
            return Err(StorageError::InvalidFormat(
                "attempted to unpin an unpinned frame".into(),
            ));
        }
        *pinned -= 1;
        Ok(())
    }

    fn find_victim(&mut self) -> Option<usize> {
        if let Some(index) = self
            .frames
            .iter()
            .position(|frame| frame.page_id.is_none() && frame.pinned == 0)
        {
            return Some(index);
        }
        let capacity = self.frames.len();
        let mut scanned = 0;
        while scanned < capacity * 2 {
            let index = self.clock_hand;
            self.clock_hand = (self.clock_hand + 1) % capacity;
            scanned += 1;
            let frame = &mut self.frames[index];
            if frame.page_id.is_none() {
                return Some(index);
            }
            if frame.pinned > 0 {
                continue;
            }
            if frame.ref_bit {
                frame.ref_bit = false;
                continue;
            }
            // No-steal: uncommitted dirty frames stay resident until commit,
            // abort or transaction failure.
            if frame.dirty && frame.uncommitted {
                continue;
            }
            return Some(index);
        }
        None
    }

    fn evict_frame(&mut self, frame: usize, wal: &mut Wal) -> Result<(), StorageError> {
        let Some(page_id) = self.frames[frame].page_id else {
            return Ok(());
        };
        if self.frames[frame].dirty {
            let page_lsn = self.frames[frame].page.page_lsn();
            wal.ensure_flushed(page_lsn)?;
            let page = self.frames[frame].page.clone();
            self.file.write_page(page_id, &page)?;
            self.frames[frame].dirty = false;
        }
        self.page_table.remove(&page_id);
        self.frames[frame].page_id = None;
        self.frames[frame].pinned = 0;
        self.frames[frame].ref_bit = false;
        Ok(())
    }

    /// Pins and returns the frame for `page_id`, loading it from disk if needed.
    ///
    /// Dirty frames belonging to the active transaction are never evicted; if
    /// every frame is pinned or holds uncommitted changes the pool returns
    /// [`StorageError::BufferPoolExhausted`].
    pub fn fetch_page(&mut self, page_id: u32, wal: &mut Wal) -> Result<usize, StorageError> {
        if page_id == 0 {
            return Err(StorageError::InvalidFormat(
                "page 0 is the meta page and is not buffered".into(),
            ));
        }
        if let Some(&frame) = self.page_table.get(&page_id) {
            self.frames[frame].pinned += 1;
            self.frames[frame].ref_bit = true;
            return Ok(frame);
        }
        let frame = self
            .find_victim()
            .ok_or(StorageError::BufferPoolExhausted)?;
        self.evict_frame(frame, wal)?;
        let page = self.file.read_page(page_id)?;
        if page.page_id() != page_id {
            return Err(StorageError::CorruptPage {
                page_id,
                reason: "page id in header does not match its location",
            });
        }
        self.frames[frame] = Frame {
            page,
            page_id: Some(page_id),
            pinned: 1,
            dirty: false,
            uncommitted: false,
            ref_bit: true,
        };
        self.page_table.insert(page_id, frame);
        Ok(frame)
    }

    /// Installs a brand-new dirty page in the pool, pinning its frame.
    pub fn create_page(
        &mut self,
        page_id: u32,
        page: Page,
        wal: &mut Wal,
        uncommitted: bool,
    ) -> Result<usize, StorageError> {
        if page_id == 0 {
            return Err(StorageError::InvalidFormat(
                "page 0 is reserved for the meta page".into(),
            ));
        }
        if self.page_table.contains_key(&page_id) {
            return Err(StorageError::InvalidFormat(format!(
                "page {page_id} is already in the buffer pool"
            )));
        }
        let frame = self
            .find_victim()
            .ok_or(StorageError::BufferPoolExhausted)?;
        self.evict_frame(frame, wal)?;
        self.frames[frame] = Frame {
            page,
            page_id: Some(page_id),
            pinned: 1,
            dirty: true,
            uncommitted,
            ref_bit: true,
        };
        self.page_table.insert(page_id, frame);
        Ok(frame)
    }

    fn flush_frame(&mut self, frame: usize, wal: &mut Wal) -> Result<(), StorageError> {
        if !self.frames[frame].dirty {
            return Ok(());
        }
        let Some(page_id) = self.frames[frame].page_id else {
            return Ok(());
        };
        let page_lsn = self.frames[frame].page.page_lsn();
        wal.ensure_flushed(page_lsn)?;
        let page = self.frames[frame].page.clone();
        self.file.write_page(page_id, &page)?;
        self.frames[frame].dirty = false;
        Ok(())
    }

    /// Flushes every dirty page in the pool and fsyncs the data file.
    pub fn flush_all(&mut self, wal: &mut Wal) -> Result<(), StorageError> {
        for frame in 0..self.frames.len() {
            self.flush_frame(frame, wal)?;
        }
        self.file.sync()?;
        Ok(())
    }
}
