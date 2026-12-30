use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use nodessa_storage::wal::{RecordKind, Wal};
use nodessa_storage::{PAGE_SIZE, Storage, StorageError};
use tempfile::tempdir;

fn db_path(dir: &Path) -> std::path::PathBuf {
    dir.join("test.nodessa")
}

#[test]
fn kv_survives_restart_without_checkpoint() {
    let dir = tempdir().unwrap();
    let path = db_path(dir.path());
    {
        let mut storage = Storage::open(&path).unwrap();
        storage.set(b"hello", b"world").unwrap();
        storage.set(b"binary", &[0, 1, 2, 255]).unwrap();
        storage.set(b"empty", b"").unwrap();
        // Dropping without checkpoint leaves the latest state only in the WAL.
    }
    {
        let mut storage = Storage::open(&path).unwrap();
        assert_eq!(
            storage.get(b"hello").unwrap().as_deref(),
            Some(&b"world"[..])
        );
        assert_eq!(
            storage.get(b"binary").unwrap().as_deref(),
            Some(&[0, 1, 2, 255][..])
        );
        assert_eq!(storage.get(b"empty").unwrap().as_deref(), Some(&b""[..]));
        assert_eq!(storage.get(b"missing").unwrap(), None);

        storage.set(b"hello", b"nodessa").unwrap();
        storage.begin().unwrap();
        storage.delete(b"binary").unwrap();
        storage.commit().unwrap();
    }
    {
        let mut storage = Storage::open(&path).unwrap();
        assert_eq!(
            storage.get(b"hello").unwrap().as_deref(),
            Some(&b"nodessa"[..])
        );
        assert_eq!(storage.get(b"binary").unwrap(), None);
        storage.checkpoint().unwrap();
    }
    {
        let mut storage = Storage::open(&path).unwrap();
        assert_eq!(
            storage.get(b"hello").unwrap().as_deref(),
            Some(&b"nodessa"[..])
        );
        assert_eq!(storage.get(b"empty").unwrap().as_deref(), Some(&b""[..]));
    }
}

#[test]
fn abort_restores_previous_state_and_uncommitted_is_ignored_on_reopen() {
    let dir = tempdir().unwrap();
    let path = db_path(dir.path());
    {
        let mut storage = Storage::open(&path).unwrap();
        storage.begin().unwrap();
        storage.put(b"a", b"1").unwrap();
        assert_eq!(storage.get(b"a").unwrap().as_deref(), Some(&b"1"[..]));
        storage.commit().unwrap();

        storage.begin().unwrap();
        storage.put(b"a", b"changed").unwrap();
        storage.put(b"b", b"2").unwrap();
        assert_eq!(storage.get(b"a").unwrap().as_deref(), Some(&b"changed"[..]));
        storage.abort().unwrap();
        assert_eq!(storage.get(b"a").unwrap().as_deref(), Some(&b"1"[..]));
        assert_eq!(storage.get(b"b").unwrap(), None);
        assert!(!storage.in_transaction());
    }
    {
        let mut storage = Storage::open(&path).unwrap();
        assert_eq!(storage.get(b"a").unwrap().as_deref(), Some(&b"1"[..]));
        assert_eq!(storage.get(b"b").unwrap(), None);

        // Crash with an open transaction: the update record reaches the WAL
        // but there is no commit record for it.
        storage.begin().unwrap();
        storage.put(b"uncommitted", b"nope").unwrap();
        storage.put(b"a", b"uncommitted-change").unwrap();
    }
    {
        let mut storage = Storage::open(&path).unwrap();
        assert_eq!(storage.get(b"a").unwrap().as_deref(), Some(&b"1"[..]));
        assert_eq!(storage.get(b"uncommitted").unwrap(), None);
    }
}

#[test]
fn checkpoint_flushes_meta_and_truncates_wal() {
    let dir = tempdir().unwrap();
    let path = db_path(dir.path());
    let mut wal_path = path.clone().into_os_string();
    wal_path.push(".wal");
    let wal_path = std::path::PathBuf::from(wal_path);

    let mut storage = Storage::open(&path).unwrap();
    storage.set(b"k1", b"v1").unwrap();
    assert!(std::fs::metadata(&wal_path).unwrap().len() > 0);
    storage.checkpoint().unwrap();
    assert_eq!(std::fs::metadata(&wal_path).unwrap().len(), 0);
    let meta = storage.meta();
    assert!(meta.checkpoint_lsn > 0);
    assert!(meta.root_page > 0);
    assert!(meta.fsm_page > 0);

    storage.set(b"k2", b"v2").unwrap();
    drop(storage);

    let mut storage = Storage::open(&path).unwrap();
    assert_eq!(storage.get(b"k1").unwrap().as_deref(), Some(&b"v1"[..]));
    assert_eq!(storage.get(b"k2").unwrap().as_deref(), Some(&b"v2"[..]));
}

#[test]
fn corrupted_data_page_is_detected() {
    let dir = tempdir().unwrap();
    let path = db_path(dir.path());
    let mut storage = Storage::open(&path).unwrap();
    storage.set(b"key", b"value").unwrap();
    storage.checkpoint().unwrap();
    let root_page = storage.meta().root_page;
    drop(storage);

    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let offset = u64::from(root_page) * PAGE_SIZE as u64 + 100;
    file.seek(SeekFrom::Start(offset)).unwrap();
    let mut byte = [0u8; 1];
    file.read_exact(&mut byte).unwrap();
    byte[0] ^= 0xFF;
    file.seek(SeekFrom::Start(offset)).unwrap();
    file.write_all(&byte).unwrap();
    drop(file);

    let mut storage = Storage::open(&path).unwrap();
    match storage.get(b"key") {
        Err(StorageError::CorruptPage { page_id, .. }) => assert_eq!(page_id, root_page),
        other => panic!("expected CorruptPage, got {other:?}"),
    }
}

#[test]
fn wal_torn_tail_does_not_lose_committed_data() {
    let dir = tempdir().unwrap();
    let path = db_path(dir.path());
    {
        let mut storage = Storage::open(&path).unwrap();
        storage.set(b"durable", b"yes").unwrap();
    }
    let mut wal_path = path.clone().into_os_string();
    wal_path.push(".wal");
    let wal_path = std::path::PathBuf::from(wal_path);
    {
        let mut file = OpenOptions::new().append(true).open(&wal_path).unwrap();
        file.write_all(&[0x5A; 17]).unwrap();
        file.sync_all().unwrap();
    }
    let mut storage = Storage::open(&path).unwrap();
    assert_eq!(
        storage.get(b"durable").unwrap().as_deref(),
        Some(&b"yes"[..])
    );
}

#[test]
fn small_buffer_pool_forces_eviction_without_losing_data() {
    let dir = tempdir().unwrap();
    let path = db_path(dir.path());
    {
        let mut storage = Storage::open_with_capacity(&path, 8).unwrap();
        for i in 0..40u32 {
            let key = format!("key-{i:03}");
            let value = vec![(i % 251) as u8; 300];
            storage.set(key.as_bytes(), &value).unwrap();
        }
    }
    let mut storage = Storage::open_with_capacity(&path, 4).unwrap();
    for i in 0..40u32 {
        let key = format!("key-{i:03}");
        let value = vec![(i % 251) as u8; 300];
        assert_eq!(
            storage.get(key.as_bytes()).unwrap().as_deref(),
            Some(value.as_slice())
        );
    }
    assert!(storage.meta().next_page_id > 2);
}

#[test]
fn file_lock_prevents_second_opener() {
    let dir = tempdir().unwrap();
    let path = db_path(dir.path());
    let _first = Storage::open(&path).unwrap();
    match Storage::open(&path) {
        Err(StorageError::DatabaseLocked) => {}
        other => panic!("expected DatabaseLocked, got {other:?}"),
    }
}

#[test]
fn random_kv_operations_match_model_across_reopens() {
    let dir = tempdir().unwrap();
    let path = db_path(dir.path());
    let mut model: std::collections::BTreeMap<Vec<u8>, Vec<u8>> = std::collections::BTreeMap::new();
    let mut state = 0x1234_5678_9ABC_DEF0u64;
    let mut next = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };

    let mut storage = Storage::open_with_capacity(&path, 16).unwrap();
    for step in 0..300u32 {
        let key_index = next() % 30;
        let key = format!("k{key_index:02}").into_bytes();
        match next() % 4 {
            0 | 1 => {
                let len = (next() % 120) as usize;
                let value: Vec<u8> = (0..len).map(|_| next() as u8).collect();
                storage.set(&key, &value).unwrap();
                model.insert(key, value);
            }
            2 => {
                storage.begin().unwrap();
                storage.delete(&key).unwrap();
                storage.commit().unwrap();
                model.remove(&key);
            }
            _ => {
                if next() % 3 == 0 {
                    storage.checkpoint().unwrap();
                    drop(storage);
                    storage = Storage::open_with_capacity(&path, 16).unwrap();
                }
            }
        }
        if step % 25 == 0 {
            for (k, v) in &model {
                assert_eq!(
                    storage.get(k).unwrap().as_deref(),
                    Some(v.as_slice()),
                    "mismatch at step {step}"
                );
            }
            for i in 0..30u32 {
                let probe = format!("k{i:02}").into_bytes();
                if !model.contains_key(&probe) {
                    assert_eq!(storage.get(&probe).unwrap(), None);
                }
            }
        }
    }
    drop(storage);
    let mut storage = Storage::open_with_capacity(&path, 16).unwrap();
    for (k, v) in &model {
        assert_eq!(storage.get(k).unwrap().as_deref(), Some(v.as_slice()));
    }
}

#[test]
fn standalone_wal_api_appends_and_scans() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("standalone.wal");
    let (mut wal, records) = Wal::open(&path, 0).unwrap();
    assert!(records.is_empty());
    let begin = wal.append(7, 0, RecordKind::Begin, &[]).unwrap();
    let update = wal
        .append(7, begin, RecordKind::Update, b"payload")
        .unwrap();
    wal.append(7, update, RecordKind::Commit, &[]).unwrap();
    wal.sync().unwrap();
    assert_eq!(wal.max_txn_id(), 7);
    let last_lsn = wal.last_lsn();
    drop(wal);

    let (wal, records) = Wal::open(&path, last_lsn).unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(records[1].prev_lsn, begin);
    assert_eq!(records[1].data, b"payload");
    // A checkpoint base LSN higher than every record is preserved.
    assert_eq!(wal.last_lsn(), last_lsn);
    assert_eq!(wal.next_lsn(), last_lsn + 1);
}
