//! Database file access: fixed-size page reads/writes, fsync and file locking.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::error::StorageError;
use crate::page::{PAGE_SIZE, Page};

/// Owns the database file handle and its exclusive advisory lock.
///
/// The lock is held for the lifetime of this value and released on drop or
/// process exit, preventing two processes from opening the same database.
#[derive(Debug)]
pub struct FileManager {
    file: File,
    path: PathBuf,
}

impl FileManager {
    /// Opens (or creates) the database file and takes an exclusive lock.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let path = path.as_ref().to_path_buf();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(StorageError::DatabaseLocked),
            Err(TryLockError::Error(err)) => return Err(StorageError::Io(err)),
        }
        Ok(Self { file, path })
    }

    /// Returns the path of the database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Current file length in bytes.
    pub fn len(&self) -> Result<u64, StorageError> {
        Ok(self.file.metadata()?.len())
    }

    /// Returns whether the file is empty.
    pub fn is_empty(&self) -> Result<bool, StorageError> {
        Ok(self.len()? == 0)
    }

    /// Number of whole pages currently in the file.
    pub fn page_count(&self) -> Result<u32, StorageError> {
        let len = self.len()?;
        if !len.is_multiple_of(PAGE_SIZE as u64) {
            return Err(StorageError::InvalidFormat(format!(
                "database file length {len} is not a multiple of {PAGE_SIZE}"
            )));
        }
        Ok((len / PAGE_SIZE as u64) as u32)
    }

    fn offset_of(page_id: u32) -> u64 {
        page_id as u64 * PAGE_SIZE as u64
    }

    /// Reads one page and verifies its checksum.
    pub fn read_page(&mut self, page_id: u32) -> Result<Page, StorageError> {
        let offset = Self::offset_of(page_id);
        self.file.seek(SeekFrom::Start(offset))?;
        let mut buffer = [0u8; PAGE_SIZE];
        self.file.read_exact(&mut buffer).map_err(|err| {
            if err.kind() == std::io::ErrorKind::UnexpectedEof {
                StorageError::InvalidFormat(format!("page {page_id} is beyond end of file"))
            } else {
                StorageError::Io(err)
            }
        })?;
        Page::from_bytes(buffer)
    }

    /// Writes one page, extending the file with zeroed bytes if necessary.
    pub fn write_page(&mut self, page_id: u32, page: &Page) -> Result<(), StorageError> {
        let offset = Self::offset_of(page_id);
        let len = self.len()?;
        if offset > len {
            self.file.set_len(offset)?;
        }
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.write_all(page.as_bytes())?;
        Ok(())
    }

    /// Flushes file data and metadata to stable storage.
    pub fn sync(&mut self) -> Result<(), StorageError> {
        self.file.sync_all()?;
        Ok(())
    }
}
