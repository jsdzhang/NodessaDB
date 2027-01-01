//! Stage 2 graph storage layer: persisted catalog, node/relationship heap files,
//! hash-based out/in adjacency lists and primary-key uniqueness checks.
//!
//! The store is built on the same 4 KB page / buffer pool / WAL foundations as
//! the stage 1 KV facade. Graph transactions log page images for newly
//! allocated pages and compact byte patches for modified existing pages, so a
//! crash before checkpoint can replay committed graph changes from the WAL.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use nodessa_types::{DataType, EdgeId, NodeId, TableId, Value};

use crate::buffer_pool::BufferPool;
use crate::error::StorageError;
use crate::file::FileManager;
use crate::page::{DIRECTORY_CAPACITY, Meta, PAGE_SIZE, Page, PageType};
use crate::row::{ColumnSchema, decode_row, encode_key, encode_row};
use crate::wal::{RecordKind, Wal, WalRecord};

/// Default buffer pool size for graph databases (frames of 4 KB).
pub const GRAPH_DEFAULT_POOL_FRAMES: usize = 512;

/// Number of destination buckets in each adjacency hash directory.
pub const ADJACENCY_BUCKETS: u32 = 16_384;
/// Number of directory pages needed for each adjacency hash directory.
pub const ADJACENCY_DIRECTORY_PAGES: u32 = ADJACENCY_BUCKETS.div_ceil(DIRECTORY_CAPACITY as u32);
const HEADER_RECORD_SIZE: usize = 16;
const ADJ_ENTRY_SIZE: usize = 18;
const LOCAL_ID_SIZE: usize = 6;
const EDGE_HEADER_SIZE: usize = NodeId::ENCODED_LEN * 2;

const OP_FULL_PAGE: u8 = 1;
const OP_PAGE_PATCHES: u8 = 2;

/// Whether a table stores nodes or relationships.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableKind {
    Node,
    Rel,
}

impl TableKind {
    fn as_u8(self) -> u8 {
        match self {
            Self::Node => 1,
            Self::Rel => 2,
        }
    }

    fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Node),
            2 => Some(Self::Rel),
            _ => None,
        }
    }
}

impl fmt::Display for TableKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Node => f.write_str("node"),
            Self::Rel => f.write_str("relationship"),
        }
    }
}

/// Direction of an adjacency list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Out,
    In,
}

/// One table definition stored in the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSchema {
    pub id: TableId,
    pub name: String,
    pub kind: TableKind,
    pub columns: Vec<ColumnSchema>,
    /// Index of the primary-key column for node tables.
    pub primary_key: Option<usize>,
    /// Source node table for relationship tables.
    pub from_table: Option<TableId>,
    /// Destination node table for relationship tables.
    pub to_table: Option<TableId>,
    /// Physical page holding this table's mutable header record.
    pub header_page: u32,
}

/// A node row with its physical identifier.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeRecord {
    pub id: NodeId,
    pub values: Vec<Value>,
}

/// A relationship row with its endpoints and physical identifier.
#[derive(Debug, Clone, PartialEq)]
pub struct EdgeRecord {
    pub id: EdgeId,
    pub src: NodeId,
    pub dst: NodeId,
    pub values: Vec<Value>,
}

/// One adjacency hit returned by [`GraphStore::neighbors`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Neighbor {
    pub edge_id: EdgeId,
    pub neighbor: NodeId,
}

/// Read-path counters used to verify that expansion uses adjacency lists rather
/// than scanning relationship heaps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StoreStats {
    pub heap_page_reads: u64,
    pub adjacency_page_reads: u64,
    pub adjacency_entries_read: u64,
    pub edge_heap_rows_scanned: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TableHeader {
    first_page: u32,
    last_page: u32,
    out_dir_first: u32,
    in_dir_first: u32,
}

fn encode_table_header(header: &TableHeader) -> [u8; HEADER_RECORD_SIZE] {
    let mut out = [0u8; HEADER_RECORD_SIZE];
    out[0..4].copy_from_slice(&header.first_page.to_le_bytes());
    out[4..8].copy_from_slice(&header.last_page.to_le_bytes());
    out[8..12].copy_from_slice(&header.out_dir_first.to_le_bytes());
    out[12..16].copy_from_slice(&header.in_dir_first.to_le_bytes());
    out
}

fn decode_table_header(bytes: &[u8]) -> Result<TableHeader, StorageError> {
    if bytes.len() != HEADER_RECORD_SIZE {
        return Err(StorageError::Graph(format!(
            "table header must be {HEADER_RECORD_SIZE} bytes, got {}",
            bytes.len()
        )));
    }
    Ok(TableHeader {
        first_page: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
        last_page: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
        out_dir_first: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
        in_dir_first: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
    })
}

#[derive(Debug, Clone, Default)]
struct Catalog {
    tables: Vec<TableSchema>,
    by_name: HashMap<String, TableId>,
}

impl Catalog {
    fn table(&self, id: TableId) -> Option<&TableSchema> {
        self.tables
            .get(id.0 as usize)
            .filter(|table| table.id == id)
    }

    fn table_by_name(&self, name: &str) -> Option<&TableSchema> {
        let id = *self.by_name.get(name)?;
        self.table(id)
    }

    fn insert(&mut self, schema: TableSchema) -> Result<(), StorageError> {
        if self.by_name.contains_key(&schema.name) {
            return Err(StorageError::Graph(format!(
                "table `{}` already exists",
                schema.name
            )));
        }
        let expected_id = self.tables.len() as u32;
        if schema.id.0 != expected_id {
            return Err(StorageError::Graph(format!(
                "table id {} is not sequential (expected {expected_id})",
                schema.id.0
            )));
        }
        self.by_name.insert(schema.name.clone(), schema.id);
        self.tables.push(schema);
        Ok(())
    }
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_string(out: &mut Vec<u8>, value: &str) -> Result<(), StorageError> {
    let len = u16::try_from(value.len())
        .map_err(|_| StorageError::Graph("name is too long for catalog".into()))?;
    push_u16(out, len);
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn read_u16(bytes: &[u8], offset: &mut usize) -> Result<u16, StorageError> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| StorageError::Graph("catalog offset overflow".into()))?;
    let slice = bytes
        .get(*offset..end)
        .ok_or_else(|| StorageError::Graph("truncated catalog record".into()))?;
    *offset = end;
    Ok(u16::from_le_bytes(slice.try_into().unwrap()))
}

fn read_u32(bytes: &[u8], offset: &mut usize) -> Result<u32, StorageError> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| StorageError::Graph("catalog offset overflow".into()))?;
    let slice = bytes
        .get(*offset..end)
        .ok_or_else(|| StorageError::Graph("truncated catalog record".into()))?;
    *offset = end;
    Ok(u32::from_le_bytes(slice.try_into().unwrap()))
}

fn read_string(bytes: &[u8], offset: &mut usize) -> Result<String, StorageError> {
    let len = read_u16(bytes, offset)? as usize;
    let end = offset
        .checked_add(len)
        .ok_or_else(|| StorageError::Graph("catalog string length overflow".into()))?;
    let slice = bytes
        .get(*offset..end)
        .ok_or_else(|| StorageError::Graph("truncated catalog string".into()))?;
    *offset = end;
    String::from_utf8(slice.to_vec())
        .map_err(|_| StorageError::Graph("catalog string is not valid UTF-8".into()))
}

fn datatype_tag(data_type: &DataType) -> Result<u8, StorageError> {
    match data_type {
        DataType::Bool => Ok(1),
        DataType::Int64 => Ok(2),
        DataType::Float64 => Ok(3),
        DataType::String => Ok(4),
        other => Err(StorageError::Graph(format!(
            "unsupported column type {other}"
        ))),
    }
}

fn datatype_from_tag(tag: u8) -> Result<DataType, StorageError> {
    match tag {
        1 => Ok(DataType::Bool),
        2 => Ok(DataType::Int64),
        3 => Ok(DataType::Float64),
        4 => Ok(DataType::String),
        other => Err(StorageError::Graph(format!(
            "unknown catalog column type tag {other}"
        ))),
    }
}

fn encode_table_schema(schema: &TableSchema) -> Result<Vec<u8>, StorageError> {
    let mut out = Vec::new();
    out.push(schema.kind.as_u8());
    push_u32(&mut out, schema.id.0);
    push_string(&mut out, &schema.name)?;
    push_u16(&mut out, schema.columns.len() as u16);
    for column in &schema.columns {
        push_string(&mut out, &column.name)?;
        out.push(datatype_tag(&column.data_type)?);
    }
    push_u32(
        &mut out,
        schema.primary_key.map_or(u32::MAX, |index| index as u32),
    );
    push_u32(&mut out, schema.from_table.map_or(0, |id| id.0));
    push_u32(&mut out, schema.to_table.map_or(0, |id| id.0));
    push_u32(&mut out, schema.header_page);
    Ok(out)
}

fn decode_table_schema(bytes: &[u8]) -> Result<TableSchema, StorageError> {
    let mut offset = 0usize;
    let kind = *bytes
        .get(offset)
        .ok_or_else(|| StorageError::Graph("empty catalog record".into()))?;
    offset += 1;
    let kind = TableKind::from_u8(kind)
        .ok_or_else(|| StorageError::Graph(format!("unknown table kind {kind}")))?;
    let id = TableId(read_u32(bytes, &mut offset)?);
    let name = read_string(bytes, &mut offset)?;
    let column_count = read_u16(bytes, &mut offset)? as usize;
    let mut columns = Vec::with_capacity(column_count);
    for _ in 0..column_count {
        let column_name = read_string(bytes, &mut offset)?;
        let tag = *bytes
            .get(offset)
            .ok_or_else(|| StorageError::Graph("truncated catalog column".into()))?;
        offset += 1;
        columns.push(ColumnSchema::new(column_name, datatype_from_tag(tag)?));
    }
    let primary_key_raw = read_u32(bytes, &mut offset)?;
    let primary_key = if primary_key_raw == u32::MAX {
        None
    } else {
        Some(primary_key_raw as usize)
    };
    let from_raw = read_u32(bytes, &mut offset)?;
    let to_raw = read_u32(bytes, &mut offset)?;
    let header_page = read_u32(bytes, &mut offset)?;
    if offset != bytes.len() {
        return Err(StorageError::Graph(
            "trailing bytes in catalog record".into(),
        ));
    }
    Ok(TableSchema {
        id,
        name,
        kind,
        columns,
        primary_key,
        from_table: (from_raw != 0 || kind == TableKind::Rel).then_some(TableId(from_raw)),
        to_table: (to_raw != 0 || kind == TableKind::Rel).then_some(TableId(to_raw)),
        header_page,
    })
}

fn local_id_bytes(page_id: u32, slot_id: u16) -> [u8; LOCAL_ID_SIZE] {
    let mut out = [0u8; LOCAL_ID_SIZE];
    out[0..4].copy_from_slice(&page_id.to_le_bytes());
    out[4..6].copy_from_slice(&slot_id.to_le_bytes());
    out
}

fn decode_local_id(bytes: &[u8]) -> (u32, u16) {
    let page_id = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    let slot_id = u16::from_le_bytes(bytes[4..6].try_into().unwrap());
    (page_id, slot_id)
}

fn encode_adjacency_entry(key: NodeId, edge: EdgeId, neighbor: NodeId) -> [u8; ADJ_ENTRY_SIZE] {
    let mut out = [0u8; ADJ_ENTRY_SIZE];
    out[0..LOCAL_ID_SIZE].copy_from_slice(&local_id_bytes(key.page_id, key.slot_id));
    out[LOCAL_ID_SIZE..LOCAL_ID_SIZE * 2]
        .copy_from_slice(&local_id_bytes(edge.page_id, edge.slot_id));
    out[LOCAL_ID_SIZE * 2..ADJ_ENTRY_SIZE]
        .copy_from_slice(&local_id_bytes(neighbor.page_id, neighbor.slot_id));
    out
}

fn hash_node_id(node: NodeId) -> u32 {
    // FNV-1a over the packed local location plus a splitmix-style avalanche.
    let mut value = ((node.page_id as u64) << 16) | node.slot_id as u64;
    value ^= value >> 33;
    value = value.wrapping_mul(0xff51_afd7_ed55_8ccd);
    value ^= value >> 33;
    value = value.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    value ^= value >> 33;
    (value % ADJACENCY_BUCKETS as u64) as u32
}

fn encode_full_page(page_id: u32, image: &[u8; PAGE_SIZE]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 4 + PAGE_SIZE);
    out.push(OP_FULL_PAGE);
    out.extend_from_slice(&page_id.to_le_bytes());
    out.extend_from_slice(image);
    out
}

fn encode_page_patches(page_id: u32, old: &[u8; PAGE_SIZE], new: &[u8; PAGE_SIZE]) -> Vec<u8> {
    let mut patches: Vec<(u16, &[u8])> = Vec::new();
    let mut index = 0usize;
    while index < PAGE_SIZE {
        if old[index] == new[index] {
            index += 1;
            continue;
        }
        let start = index;
        while index < PAGE_SIZE && old[index] != new[index] {
            index += 1;
        }
        patches.push((start as u16, &new[start..index]));
    }
    let mut out = Vec::new();
    out.push(OP_PAGE_PATCHES);
    out.extend_from_slice(&page_id.to_le_bytes());
    out.extend_from_slice(&(patches.len() as u16).to_le_bytes());
    for (offset, bytes) in patches {
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(bytes);
    }
    out
}

type PageRecords = (u32, Vec<(u16, Vec<u8>)>);

enum DecodedWalOp {
    FullPage {
        page_id: u32,
        image: Box<[u8; PAGE_SIZE]>,
    },
    PagePatches {
        page_id: u32,
        patches: Vec<(usize, Vec<u8>)>,
    },
}

fn decode_graph_wal_op(payload: &[u8]) -> Result<DecodedWalOp, StorageError> {
    let op = *payload
        .first()
        .ok_or_else(|| StorageError::Wal("empty graph WAL payload".into()))?;
    match op {
        OP_FULL_PAGE => {
            if payload.len() != 1 + 4 + PAGE_SIZE {
                return Err(StorageError::Wal("bad full-page WAL record length".into()));
            }
            let page_id = u32::from_le_bytes(payload[1..5].try_into().unwrap());
            let image: [u8; PAGE_SIZE] = payload[5..].try_into().unwrap();
            Ok(DecodedWalOp::FullPage {
                page_id,
                image: Box::new(image),
            })
        }
        OP_PAGE_PATCHES => {
            if payload.len() < 7 {
                return Err(StorageError::Wal("truncated page-patch WAL record".into()));
            }
            let page_id = u32::from_le_bytes(payload[1..5].try_into().unwrap());
            let count = u16::from_le_bytes(payload[5..7].try_into().unwrap()) as usize;
            let mut offset = 7usize;
            let mut patches = Vec::with_capacity(count);
            for _ in 0..count {
                let end = offset
                    .checked_add(4)
                    .ok_or_else(|| StorageError::Wal("patch header overflow".into()))?;
                if end > payload.len() {
                    return Err(StorageError::Wal("truncated page-patch header".into()));
                }
                let patch_offset =
                    u16::from_le_bytes(payload[offset..offset + 2].try_into().unwrap()) as usize;
                let patch_len =
                    u16::from_le_bytes(payload[offset + 2..offset + 4].try_into().unwrap())
                        as usize;
                offset = end;
                let bytes_end = offset
                    .checked_add(patch_len)
                    .ok_or_else(|| StorageError::Wal("patch body overflow".into()))?;
                let bytes = payload
                    .get(offset..bytes_end)
                    .ok_or_else(|| StorageError::Wal("truncated page-patch body".into()))?
                    .to_vec();
                offset = bytes_end;
                patches.push((patch_offset, bytes));
            }
            if offset != payload.len() {
                return Err(StorageError::Wal(
                    "trailing bytes in page-patch record".into(),
                ));
            }
            Ok(DecodedWalOp::PagePatches { page_id, patches })
        }
        other => Err(StorageError::Wal(format!("unknown graph WAL op {other}"))),
    }
}

fn wal_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".wal");
    PathBuf::from(os)
}

#[derive(Debug)]
struct SavedPage {
    page: Page,
    dirty: bool,
    existed: bool,
}

#[derive(Debug)]
struct GraphTxn {
    txn_id: u64,
    prev_lsn: u64,
    saved: BTreeMap<u32, SavedPage>,
    saved_meta: Meta,
    saved_catalog: Catalog,
    saved_headers: HashMap<TableId, TableHeader>,
    pending_pk: Vec<(TableId, Vec<u8>)>,
    pending_tables: Vec<TableId>,
}

/// Persistent graph storage: catalog + heap tables + adjacency indexes.
#[derive(Debug)]
pub struct GraphStore {
    pool: BufferPool,
    wal: Wal,
    meta: Meta,
    catalog: Catalog,
    headers: HashMap<TableId, TableHeader>,
    pk_indexes: HashMap<TableId, HashMap<Vec<u8>, NodeId>>,
    txn: Option<GraphTxn>,
    stats: StoreStats,
}

impl GraphStore {
    /// Opens or creates a graph database with the default buffer pool size.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Self::open_with_capacity(path, GRAPH_DEFAULT_POOL_FRAMES)
    }

    /// Opens or creates a graph database with an explicit buffer pool size.
    pub fn open_with_capacity(
        path: impl AsRef<Path>,
        pool_frames: usize,
    ) -> Result<Self, StorageError> {
        let path = path.as_ref().to_path_buf();
        let mut file = FileManager::open(&path)?;
        let fresh = file.is_empty()?;
        let mut meta = if fresh {
            let mut meta = Meta {
                root_page: 1,
                next_page_id: 2,
                next_txn_id: 1,
                ..Meta::default()
            };
            file.write_page(0, &Page::new_meta(&meta))?;
            file.write_page(1, &Page::new_slotted(1))?;
            file.sync()?;
            meta.checkpoint_lsn = 0;
            meta
        } else {
            let page = file.read_page(0)?;
            let mut meta = page.parse_meta()?;
            if meta.root_page == 0 {
                return Err(StorageError::InvalidFormat(
                    "graph database has no catalog page".into(),
                ));
            }
            let pages = file.page_count()?;
            meta.next_page_id = meta.next_page_id.max(pages).max(2);
            meta
        };

        let wal_path = wal_path_for(&path);
        let (mut wal, records) = Wal::open(&wal_path, meta.checkpoint_lsn)?;
        if fresh {
            wal.discard_all(0)?;
            meta.next_txn_id = 1;
        }
        let pool = BufferPool::new(file, pool_frames)?;
        let mut store = Self {
            pool,
            wal,
            meta,
            catalog: Catalog::default(),
            headers: HashMap::new(),
            pk_indexes: HashMap::new(),
            txn: None,
            stats: StoreStats::default(),
        };
        if !fresh {
            store.recover(&records)?;
            store.load_catalog_and_indexes()?;
        }
        store.meta.next_txn_id = store
            .meta
            .next_txn_id
            .max(store.wal.max_txn_id().saturating_add(1))
            .max(1);
        Ok(store)
    }

    /// Returns current metadata (useful for diagnostics and tests).
    pub fn meta(&self) -> Meta {
        self.meta
    }

    /// Returns all catalog tables in table-id order.
    pub fn tables(&self) -> &[TableSchema] {
        &self.catalog.tables
    }

    /// Looks up a table by exact name.
    pub fn table_by_name(&self, name: &str) -> Option<&TableSchema> {
        self.catalog.table_by_name(name)
    }

    /// Looks up a table by id.
    pub fn table(&self, id: TableId) -> Option<&TableSchema> {
        self.catalog.table(id)
    }

    /// Returns read-path statistics since the last reset.
    pub fn stats(&self) -> StoreStats {
        self.stats
    }

    /// Resets read-path statistics.
    pub fn reset_stats(&mut self) {
        self.stats = StoreStats::default();
    }

    /// Returns whether a write transaction is active.
    pub fn in_transaction(&self) -> bool {
        self.txn.is_some()
    }

    // ---- Recovery and catalog loading -----------------------------------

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
        let updates: Vec<(u64, u64, Vec<u8>)> = records
            .iter()
            .filter(|record| {
                record.lsn > checkpoint
                    && record.kind == RecordKind::Update
                    && committed.contains(&record.txn_id)
            })
            .map(|record| (record.lsn, record.txn_id, record.data.clone()))
            .collect();
        for (_lsn, _txn_id, payload) in updates {
            match decode_graph_wal_op(&payload)? {
                DecodedWalOp::FullPage { page_id, image } => {
                    let page = Page::from_bytes(*image)?;
                    if !self.pool.replace_cached_page(page_id, page.clone()) {
                        let frame = self.pool.create_page(page_id, page, &mut self.wal, false)?;
                        self.pool.unpin(frame)?;
                    }
                    self.meta.next_page_id = self.meta.next_page_id.max(page_id + 1);
                }
                DecodedWalOp::PagePatches { page_id, patches } => {
                    let mut page = if let Some(frame) = self.pool.frame_index(page_id) {
                        self.pool.page(frame).clone()
                    } else {
                        let frame = self.pool.fetch_page(page_id, &mut self.wal)?;
                        let page = self.pool.page(frame).clone();
                        self.pool.unpin(frame)?;
                        page
                    };
                    for (offset, bytes) in patches {
                        page.apply_patch(offset, &bytes)?;
                    }
                    let bytes = *page.as_bytes();
                    let page = Page::from_bytes(bytes)?;
                    if !self.pool.replace_cached_page(page_id, page.clone()) {
                        let frame = self.pool.create_page(page_id, page, &mut self.wal, false)?;
                        self.pool.unpin(frame)?;
                    }
                    self.meta.next_page_id = self.meta.next_page_id.max(page_id + 1);
                }
            }
        }
        Ok(())
    }

    fn load_catalog_and_indexes(&mut self) -> Result<(), StorageError> {
        let mut records = Vec::new();
        let mut page_id = self.meta.root_page;
        let mut seen = HashSet::new();
        while page_id != 0 {
            if !seen.insert(page_id) {
                return Err(StorageError::InvalidFormat(
                    "cycle in catalog page chain".into(),
                ));
            }
            let (next, page_records) = self.read_all_records(page_id)?;
            records.extend(page_records);
            page_id = next;
        }
        let mut catalog = Catalog::default();
        for (_slot, bytes) in records {
            catalog.insert(decode_table_schema(&bytes)?)?;
        }
        let mut headers = HashMap::new();
        for table in &catalog.tables {
            let header = self.read_table_header(table.header_page)?;
            headers.insert(table.id, header);
        }
        self.catalog = catalog;
        self.headers = headers;
        self.pk_indexes.clear();

        let tables: Vec<TableSchema> = self.catalog.tables.clone();
        for table in tables {
            let Some(pk_index) = table.primary_key else {
                continue;
            };
            if table.kind != TableKind::Node {
                continue;
            }
            let mut map = HashMap::new();
            let mut page_id = self.headers[&table.id].first_page;
            let mut seen = HashSet::new();
            while page_id != 0 {
                if !seen.insert(page_id) {
                    return Err(StorageError::InvalidFormat(
                        "cycle in heap page chain".into(),
                    ));
                }
                let (next, page_records) = self.read_all_records(page_id)?;
                for (slot, bytes) in page_records {
                    let values = decode_row(&table.columns, &bytes)?;
                    let key = encode_key(&values[pk_index])?;
                    let node_id = NodeId {
                        table_id: table.id,
                        page_id,
                        slot_id: slot,
                    };
                    map.insert(key, node_id);
                }
                page_id = next;
            }
            self.pk_indexes.insert(table.id, map);
        }
        Ok(())
    }

    // ---- Low-level page helpers -----------------------------------------

    fn read_page<T>(
        &mut self,
        page_id: u32,
        f: impl FnOnce(&Page) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let frame = self.pool.fetch_page(page_id, &mut self.wal)?;
        let result = f(self.pool.page(frame));
        let unpinned = self.pool.unpin(frame);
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

    fn read_all_records(&mut self, page_id: u32) -> Result<PageRecords, StorageError> {
        self.read_page(page_id, |page| {
            let next = page.next_page();
            let count = page.slot_count();
            let mut records = Vec::new();
            for slot in 0..count {
                if let Some(bytes) = page.read_record(slot) {
                    records.push((slot, bytes.to_vec()));
                }
            }
            Ok((next, records))
        })
    }

    fn snapshot_existing(&mut self, page_id: u32, frame: usize) {
        let Some(txn) = self.txn.as_ref() else {
            return;
        };
        if txn.saved.contains_key(&page_id) {
            return;
        }
        let page = self.pool.page(frame).clone();
        let dirty = self.pool.is_dirty(frame);
        if let Some(txn) = self.txn.as_mut() {
            txn.saved.insert(
                page_id,
                SavedPage {
                    page,
                    dirty,
                    existed: true,
                },
            );
        }
    }

    fn modify_page<T>(
        &mut self,
        page_id: u32,
        f: impl FnOnce(&mut Page) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let frame = self.pool.fetch_page(page_id, &mut self.wal)?;
        self.snapshot_existing(page_id, frame);
        let result = {
            let page = self.pool.page_mut(frame);
            f(page)
        };
        match result {
            Ok(value) => {
                self.pool.mark_dirty(frame);
                if self.txn.is_some() {
                    self.pool.mark_uncommitted(frame);
                }
                self.pool.unpin(frame)?;
                Ok(value)
            }
            Err(err) => {
                let _ = self.pool.unpin(frame);
                Err(err)
            }
        }
    }

    fn allocate_page(&mut self, page_type: PageType) -> Result<u32, StorageError> {
        let page_id = self.meta.next_page_id;
        let next_page_id = page_id
            .checked_add(1)
            .ok_or_else(|| StorageError::InvalidFormat("page id overflow".into()))?;
        let page = match page_type {
            PageType::Slotted => Page::new_slotted(page_id),
            PageType::Directory => Page::new_directory(page_id),
            _ => {
                return Err(StorageError::InvalidFormat(
                    "graph store can only allocate slotted and directory pages".into(),
                ));
            }
        };
        let uncommitted = self.txn.is_some();
        let frame = self
            .pool
            .create_page(page_id, page, &mut self.wal, uncommitted)?;
        if let Some(txn) = self.txn.as_mut() {
            txn.saved.insert(
                page_id,
                SavedPage {
                    page: Page::blank(),
                    dirty: true,
                    existed: false,
                },
            );
        }
        self.pool.unpin(frame)?;
        self.meta.next_page_id = next_page_id;
        Ok(page_id)
    }

    /// Appends a record to an append-only slotted page. Returns `Ok(None)` on
    /// `PageFull` without modifying the page.
    fn append_slotted(&mut self, page_id: u32, bytes: &[u8]) -> Result<Option<u16>, StorageError> {
        let frame = self.pool.fetch_page(page_id, &mut self.wal)?;
        self.snapshot_existing(page_id, frame);
        let result = {
            let page = self.pool.page_mut(frame);
            page.append_record_unsealed(bytes)
        };
        match result {
            Ok(slot) => {
                self.pool.mark_dirty(frame);
                if self.txn.is_some() {
                    self.pool.mark_uncommitted(frame);
                }
                self.pool.unpin(frame)?;
                Ok(Some(slot))
            }
            Err(StorageError::PageFull) => {
                self.pool.unpin(frame)?;
                Ok(None)
            }
            Err(err) => {
                let _ = self.pool.unpin(frame);
                Err(err)
            }
        }
    }

    fn replace_page_record(
        &mut self,
        page_id: u32,
        slot: u16,
        bytes: &[u8],
    ) -> Result<(), StorageError> {
        self.modify_page(page_id, |page| {
            page.delete_record_unsealed(slot)?;
            page.insert_record_unsealed(bytes)?;
            Ok(())
        })
    }

    fn read_table_header(&mut self, header_page: u32) -> Result<TableHeader, StorageError> {
        let bytes = self.read_page(header_page, |page| {
            page.read_record(0)
                .map(|bytes| bytes.to_vec())
                .ok_or_else(|| StorageError::Graph("table header record is missing".into()))
        })?;
        decode_table_header(&bytes)
    }

    fn write_table_header(
        &mut self,
        table_id: TableId,
        header: TableHeader,
    ) -> Result<(), StorageError> {
        let Some(table) = self.catalog.table(table_id) else {
            return Err(StorageError::Graph(format!(
                "table {} does not exist",
                table_id.0
            )));
        };
        let header_page = table.header_page;
        let bytes = encode_table_header(&header);
        self.replace_page_record(header_page, 0, &bytes)?;
        self.headers.insert(table_id, header);
        Ok(())
    }

    // ---- Transactions and checkpoint ------------------------------------

    /// Starts a write transaction.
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
        self.txn = Some(GraphTxn {
            txn_id,
            prev_lsn: lsn,
            saved: BTreeMap::new(),
            saved_meta: self.meta,
            saved_catalog: self.catalog.clone(),
            saved_headers: self.headers.clone(),
            pending_pk: Vec::new(),
            pending_tables: Vec::new(),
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

    /// Commits the active transaction, logging page images/patches and fsyncing
    /// the WAL commit record.
    pub fn commit(&mut self) -> Result<(), StorageError> {
        let Some(mut txn) = self.txn.take() else {
            return Err(StorageError::NoActiveTransaction);
        };
        let frames = self.pool.uncommitted_dirty_frames();
        let mut prev_lsn = txn.prev_lsn;
        for frame in frames {
            let Some(page_id) = self.pool.page_id(frame) else {
                continue;
            };
            let lsn = self.wal.next_lsn();
            self.pool.page_mut(frame).set_page_lsn(lsn);
            let payload = {
                let current = self.pool.page(frame);
                if let Some(saved) = txn.saved.get(&page_id) {
                    if saved.existed {
                        encode_page_patches(page_id, saved.page.as_bytes(), current.as_bytes())
                    } else {
                        encode_full_page(page_id, current.as_bytes())
                    }
                } else {
                    encode_full_page(page_id, current.as_bytes())
                }
            };
            self.wal
                .append(txn.txn_id, prev_lsn, RecordKind::Update, &payload)?;
            prev_lsn = lsn;
        }
        self.wal
            .append(txn.txn_id, prev_lsn, RecordKind::Commit, &[])?;
        self.wal.sync()?;
        self.pool.clear_uncommitted();
        txn.pending_pk.clear();
        txn.pending_tables.clear();
        Ok(())
    }

    /// Aborts the active transaction and restores pages, catalog, headers and
    /// in-memory primary-key maps.
    pub fn abort(&mut self) -> Result<(), StorageError> {
        let Some(txn) = self.txn.take() else {
            return Err(StorageError::NoActiveTransaction);
        };
        for (page_id, saved) in &txn.saved {
            if saved.existed {
                let frame = self.pool.frame_index(*page_id).ok_or_else(|| {
                    StorageError::InvalidFormat(format!(
                        "page {page_id} missing during graph rollback"
                    ))
                })?;
                self.pool
                    .restore_frame(frame, saved.page.clone(), saved.dirty);
            } else {
                self.pool.remove_page(*page_id);
            }
        }
        self.meta = txn.saved_meta;
        self.catalog = txn.saved_catalog;
        self.headers = txn.saved_headers;
        for (table_id, key) in txn.pending_pk.iter().rev() {
            if let Some(map) = self.pk_indexes.get_mut(table_id) {
                map.remove(key);
            }
        }
        for table_id in &txn.pending_tables {
            self.pk_indexes.remove(table_id);
        }
        self.wal
            .append(txn.txn_id, txn.prev_lsn, RecordKind::Abort, &[])?;
        Ok(())
    }

    /// Flushes all dirty pages, writes a checkpoint record, updates the meta
    /// page and truncates the WAL.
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

    // ---- DDL -------------------------------------------------------------

    fn validate_new_table(
        &self,
        name: &str,
        columns: &[ColumnSchema],
        primary_key: Option<usize>,
    ) -> Result<(), StorageError> {
        self.require_txn()?;
        if name.is_empty() {
            return Err(StorageError::Graph("table name cannot be empty".into()));
        }
        if self.catalog.by_name.contains_key(name) {
            return Err(StorageError::Graph(format!(
                "table `{name}` already exists"
            )));
        }
        let mut seen = HashSet::new();
        for column in columns {
            if !column.is_supported_type() {
                return Err(StorageError::Graph(format!(
                    "column `{}` has unsupported type {}",
                    column.name, column.data_type
                )));
            }
            if !seen.insert(column.name.as_str()) {
                return Err(StorageError::Graph(format!(
                    "duplicate column `{}` in table `{name}`",
                    column.name
                )));
            }
        }
        if let Some(index) = primary_key
            && index >= columns.len()
        {
            return Err(StorageError::Graph(format!(
                "primary key column index {index} out of range"
            )));
        }
        Ok(())
    }

    fn append_catalog_record(&mut self, record: &[u8]) -> Result<(), StorageError> {
        let mut page_id = self.meta.root_page;
        let mut seen = HashSet::new();
        loop {
            if !seen.insert(page_id) {
                return Err(StorageError::InvalidFormat(
                    "cycle in catalog page chain".into(),
                ));
            }
            let next = self.read_page(page_id, |page| Ok(page.next_page()))?;
            if next == 0 {
                break;
            }
            page_id = next;
        }
        if self.append_slotted(page_id, record)?.is_some() {
            return Ok(());
        }
        let new_page = self.allocate_page(PageType::Slotted)?;
        if self.append_slotted(new_page, record)?.is_none() {
            return Err(StorageError::RecordTooLarge);
        }
        self.modify_page(page_id, |page| {
            page.set_next_page_unsealed(new_page);
            Ok(())
        })?;
        Ok(())
    }

    /// Creates a node table and persists its schema in the catalog.
    pub fn create_node_table(
        &mut self,
        name: &str,
        columns: Vec<ColumnSchema>,
        primary_key: Option<usize>,
    ) -> Result<TableId, StorageError> {
        self.validate_new_table(name, &columns, primary_key)?;
        let table_id = TableId(self.catalog.tables.len() as u32);
        let header_page = self.allocate_page(PageType::Slotted)?;
        let header = TableHeader::default();
        let header_bytes = encode_table_header(&header);
        self.append_slotted(header_page, &header_bytes)?
            .ok_or(StorageError::RecordTooLarge)?;
        let schema = TableSchema {
            id: table_id,
            name: name.to_owned(),
            kind: TableKind::Node,
            columns,
            primary_key,
            from_table: None,
            to_table: None,
            header_page,
        };
        let record = encode_table_schema(&schema)?;
        self.append_catalog_record(&record)?;
        self.catalog.insert(schema)?;
        self.headers.insert(table_id, header);
        if primary_key.is_some() {
            self.pk_indexes.insert(table_id, HashMap::new());
        }
        if let Some(txn) = self.txn.as_mut() {
            txn.pending_tables.push(table_id);
        }
        Ok(table_id)
    }

    /// Creates a relationship table between two node tables and allocates its
    /// out/in adjacency hash directories.
    pub fn create_rel_table(
        &mut self,
        name: &str,
        from_table: TableId,
        to_table: TableId,
        columns: Vec<ColumnSchema>,
    ) -> Result<TableId, StorageError> {
        self.validate_new_table(name, &columns, None)?;
        for (label, table_id) in [("FROM", from_table), ("TO", to_table)] {
            match self.catalog.table(table_id) {
                Some(table) if table.kind == TableKind::Node => {}
                Some(table) => {
                    return Err(StorageError::Graph(format!(
                        "{label} table `{}` is not a node table",
                        table.name
                    )));
                }
                None => {
                    return Err(StorageError::Graph(format!(
                        "{label} table {} does not exist",
                        table_id.0
                    )));
                }
            }
        }
        let table_id = TableId(self.catalog.tables.len() as u32);
        let header_page = self.allocate_page(PageType::Slotted)?;
        let mut dirs = Vec::with_capacity(2 * ADJACENCY_DIRECTORY_PAGES as usize);
        for _ in 0..2 * ADJACENCY_DIRECTORY_PAGES {
            dirs.push(self.allocate_page(PageType::Directory)?);
        }
        let out_dir_first = dirs[0];
        let in_dir_first = dirs[ADJACENCY_DIRECTORY_PAGES as usize];
        debug_assert!(dirs.windows(2).all(|pair| pair[1] == pair[0] + 1));
        let header = TableHeader {
            first_page: 0,
            last_page: 0,
            out_dir_first,
            in_dir_first,
        };
        let header_bytes = encode_table_header(&header);
        self.append_slotted(header_page, &header_bytes)?
            .ok_or(StorageError::RecordTooLarge)?;
        let schema = TableSchema {
            id: table_id,
            name: name.to_owned(),
            kind: TableKind::Rel,
            columns,
            primary_key: None,
            from_table: Some(from_table),
            to_table: Some(to_table),
            header_page,
        };
        let record = encode_table_schema(&schema)?;
        self.append_catalog_record(&record)?;
        self.catalog.insert(schema)?;
        self.headers.insert(table_id, header);
        if let Some(txn) = self.txn.as_mut() {
            txn.pending_tables.push(table_id);
        }
        Ok(table_id)
    }

    // ---- Heap insert/scan ------------------------------------------------

    fn insert_heap_record(
        &mut self,
        table_id: TableId,
        record: &[u8],
    ) -> Result<(u32, u16), StorageError> {
        self.require_txn()?;
        let Some(mut header) = self.headers.get(&table_id).copied() else {
            return Err(StorageError::Graph(format!(
                "table {} does not exist",
                table_id.0
            )));
        };
        let original = header;
        let (page_id, slot) = if header.last_page == 0 {
            let new_page = self.allocate_page(PageType::Slotted)?;
            let slot = self
                .append_slotted(new_page, record)?
                .ok_or(StorageError::RecordTooLarge)?;
            header.first_page = new_page;
            header.last_page = new_page;
            (new_page, slot)
        } else {
            match self.append_slotted(header.last_page, record)? {
                Some(slot) => (header.last_page, slot),
                None => {
                    let new_page = self.allocate_page(PageType::Slotted)?;
                    let slot = self
                        .append_slotted(new_page, record)?
                        .ok_or(StorageError::RecordTooLarge)?;
                    let previous = header.last_page;
                    self.modify_page(previous, |page| {
                        page.set_next_page_unsealed(new_page);
                        Ok(())
                    })?;
                    header.last_page = new_page;
                    (new_page, slot)
                }
            }
        };
        if header != original {
            self.write_table_header(table_id, header)?;
        }
        Ok((page_id, slot))
    }

    /// Inserts a new node row. `values` must contain one value per schema
    /// column in column order.
    pub fn create_node(
        &mut self,
        table_id: TableId,
        values: &[Value],
    ) -> Result<NodeId, StorageError> {
        self.require_txn()?;
        let row = {
            let Some(table) = self.catalog.table(table_id) else {
                return Err(StorageError::Graph(format!(
                    "table {} does not exist",
                    table_id.0
                )));
            };
            if table.kind != TableKind::Node {
                return Err(StorageError::Graph(format!(
                    "table `{}` is not a node table",
                    table.name
                )));
            }
            encode_row(&table.columns, values)?
        };
        let pk_key = {
            let table = self.catalog.table(table_id).expect("checked above");
            if let Some(pk_index) = table.primary_key {
                if values[pk_index].is_null() {
                    return Err(StorageError::Graph(format!(
                        "primary key `{}` cannot be NULL",
                        table.columns[pk_index].name
                    )));
                }
                let key = encode_key(&values[pk_index])?;
                if self
                    .pk_indexes
                    .get(&table_id)
                    .is_some_and(|map| map.contains_key(&key))
                {
                    return Err(StorageError::Graph(format!(
                        "duplicate primary key {} for table `{}`",
                        values[pk_index], table.name
                    )));
                }
                Some(key)
            } else {
                None
            }
        };

        let (page_id, slot_id) = self.insert_heap_record(table_id, &row)?;
        let node_id = NodeId {
            table_id,
            page_id,
            slot_id,
        };
        if let Some(key) = pk_key {
            if let Some(map) = self.pk_indexes.get_mut(&table_id) {
                map.insert(key.clone(), node_id);
            }
            if let Some(txn) = self.txn.as_mut() {
                txn.pending_pk.push((table_id, key));
            }
        }
        Ok(node_id)
    }

    /// Inserts a relationship row, its heap record and both adjacency entries.
    pub fn create_edge(
        &mut self,
        table_id: TableId,
        src: NodeId,
        dst: NodeId,
        values: &[Value],
    ) -> Result<EdgeId, StorageError> {
        self.require_txn()?;
        let (from, to, row) = {
            let Some(table) = self.catalog.table(table_id) else {
                return Err(StorageError::Graph(format!(
                    "table {} does not exist",
                    table_id.0
                )));
            };
            if table.kind != TableKind::Rel {
                return Err(StorageError::Graph(format!(
                    "table `{}` is not a relationship table",
                    table.name
                )));
            }
            let from = table.from_table.expect("relationship schema has FROM");
            let to = table.to_table.expect("relationship schema has TO");
            let row = encode_row(&table.columns, values)?;
            (from, to, row)
        };
        if src.table_id != from {
            return Err(StorageError::Graph(format!(
                "source node table {} does not match FROM table {}",
                src.table_id.0, from.0
            )));
        }
        if dst.table_id != to {
            return Err(StorageError::Graph(format!(
                "destination node table {} does not match TO table {}",
                dst.table_id.0, to.0
            )));
        }
        if self.get_node(src)?.is_none() {
            return Err(StorageError::Graph(format!(
                "source node {src} does not exist"
            )));
        }
        if self.get_node(dst)?.is_none() {
            return Err(StorageError::Graph(format!(
                "destination node {dst} does not exist"
            )));
        }
        let mut record = Vec::with_capacity(EDGE_HEADER_SIZE + row.len());
        record.extend_from_slice(&src.to_bytes());
        record.extend_from_slice(&dst.to_bytes());
        record.extend_from_slice(&row);
        let (page_id, slot_id) = self.insert_heap_record(table_id, &record)?;
        let edge_id = EdgeId {
            table_id,
            page_id,
            slot_id,
        };
        self.insert_adjacency(table_id, Direction::Out, src, edge_id, dst)?;
        self.insert_adjacency(table_id, Direction::In, dst, edge_id, src)?;
        Ok(edge_id)
    }

    // ---- Point reads and scans ------------------------------------------

    /// Fetches one node by its physical id.
    pub fn get_node(&mut self, id: NodeId) -> Result<Option<NodeRecord>, StorageError> {
        match self.catalog.table(id.table_id) {
            Some(table) if table.kind == TableKind::Node => {}
            Some(table) => {
                return Err(StorageError::Graph(format!(
                    "table `{}` is not a node table",
                    table.name
                )));
            }
            None => {
                return Err(StorageError::Graph(format!(
                    "node table {} does not exist",
                    id.table_id.0
                )));
            }
        }
        let record = self.read_page(id.page_id, |page| {
            Ok(page.read_record(id.slot_id).map(|bytes| bytes.to_vec()))
        })?;
        self.stats.heap_page_reads += 1;
        let Some(bytes) = record else {
            return Ok(None);
        };
        let table = self
            .catalog
            .table(id.table_id)
            .expect("table kind checked above");
        let values = decode_row(&table.columns, &bytes)?;
        Ok(Some(NodeRecord { id, values }))
    }

    /// Fetches one relationship by its physical id.
    pub fn get_edge(&mut self, id: EdgeId) -> Result<Option<EdgeRecord>, StorageError> {
        match self.catalog.table(id.table_id) {
            Some(table) if table.kind == TableKind::Rel => {}
            Some(table) => {
                return Err(StorageError::Graph(format!(
                    "table `{}` is not a relationship table",
                    table.name
                )));
            }
            None => {
                return Err(StorageError::Graph(format!(
                    "relationship table {} does not exist",
                    id.table_id.0
                )));
            }
        }
        let record = self.read_page(id.page_id, |page| {
            Ok(page.read_record(id.slot_id).map(|bytes| bytes.to_vec()))
        })?;
        self.stats.heap_page_reads += 1;
        let Some(bytes) = record else {
            return Ok(None);
        };
        if bytes.len() < EDGE_HEADER_SIZE {
            return Err(StorageError::RowEncoding(
                "relationship record is shorter than its endpoint header".into(),
            ));
        }
        let src = NodeId::from_bytes(&bytes[0..NodeId::ENCODED_LEN])
            .ok_or_else(|| StorageError::RowEncoding("invalid src NodeId".into()))?;
        let dst = NodeId::from_bytes(&bytes[NodeId::ENCODED_LEN..EDGE_HEADER_SIZE])
            .ok_or_else(|| StorageError::RowEncoding("invalid dst NodeId".into()))?;
        let table = self
            .catalog
            .table(id.table_id)
            .expect("table kind checked above");
        let values = decode_row(&table.columns, &bytes[EDGE_HEADER_SIZE..])?;
        Ok(Some(EdgeRecord {
            id,
            src,
            dst,
            values,
        }))
    }

    /// Scans all nodes of a node table.
    pub fn scan_nodes(&mut self, table_id: TableId) -> Result<Vec<NodeRecord>, StorageError> {
        let Some(table) = self.catalog.table(table_id).cloned() else {
            return Err(StorageError::Graph(format!(
                "table {} does not exist",
                table_id.0
            )));
        };
        if table.kind != TableKind::Node {
            return Err(StorageError::Graph(format!(
                "table `{}` is not a node table",
                table.name
            )));
        }
        let Some(header) = self.headers.get(&table_id).copied() else {
            return Err(StorageError::Graph("missing table header".into()));
        };
        let mut rows = Vec::new();
        let mut page_id = header.first_page;
        let mut seen = HashSet::new();
        while page_id != 0 {
            if !seen.insert(page_id) {
                return Err(StorageError::InvalidFormat(
                    "cycle in heap page chain".into(),
                ));
            }
            let (next, records) = self.read_all_records(page_id)?;
            self.stats.heap_page_reads += 1;
            for (slot, bytes) in records {
                let values = decode_row(&table.columns, &bytes)?;
                rows.push(NodeRecord {
                    id: NodeId {
                        table_id,
                        page_id,
                        slot_id: slot,
                    },
                    values,
                });
            }
            page_id = next;
        }
        Ok(rows)
    }

    /// Scans all relationships of a relationship table (heap scan).
    pub fn scan_edges(&mut self, table_id: TableId) -> Result<Vec<EdgeRecord>, StorageError> {
        let Some(table) = self.catalog.table(table_id).cloned() else {
            return Err(StorageError::Graph(format!(
                "table {} does not exist",
                table_id.0
            )));
        };
        if table.kind != TableKind::Rel {
            return Err(StorageError::Graph(format!(
                "table `{}` is not a relationship table",
                table.name
            )));
        }
        let Some(header) = self.headers.get(&table_id).copied() else {
            return Err(StorageError::Graph("missing table header".into()));
        };
        let mut rows = Vec::new();
        let mut page_id = header.first_page;
        let mut seen = HashSet::new();
        while page_id != 0 {
            if !seen.insert(page_id) {
                return Err(StorageError::InvalidFormat(
                    "cycle in heap page chain".into(),
                ));
            }
            let (next, records) = self.read_all_records(page_id)?;
            self.stats.heap_page_reads += 1;
            for (slot, bytes) in records {
                if bytes.len() < EDGE_HEADER_SIZE {
                    return Err(StorageError::RowEncoding(
                        "relationship record is shorter than its endpoint header".into(),
                    ));
                }
                let src = NodeId::from_bytes(&bytes[0..NodeId::ENCODED_LEN])
                    .ok_or_else(|| StorageError::RowEncoding("invalid src NodeId".into()))?;
                let dst = NodeId::from_bytes(&bytes[NodeId::ENCODED_LEN..EDGE_HEADER_SIZE])
                    .ok_or_else(|| StorageError::RowEncoding("invalid dst NodeId".into()))?;
                let values = decode_row(&table.columns, &bytes[EDGE_HEADER_SIZE..])?;
                self.stats.edge_heap_rows_scanned += 1;
                rows.push(EdgeRecord {
                    id: EdgeId {
                        table_id,
                        page_id,
                        slot_id: slot,
                    },
                    src,
                    dst,
                    values,
                });
            }
            page_id = next;
        }
        Ok(rows)
    }

    /// Counts live rows of any table without materializing them.
    pub fn row_count(&mut self, table_id: TableId) -> Result<u64, StorageError> {
        if self.catalog.table(table_id).is_none() {
            return Err(StorageError::Graph(format!(
                "table {} does not exist",
                table_id.0
            )));
        }
        let Some(header) = self.headers.get(&table_id).copied() else {
            return Err(StorageError::Graph("missing table header".into()));
        };
        let mut count = 0u64;
        let mut page_id = header.first_page;
        let mut seen = HashSet::new();
        while page_id != 0 {
            if !seen.insert(page_id) {
                return Err(StorageError::InvalidFormat(
                    "cycle in heap page chain".into(),
                ));
            }
            let (next, records) = self.read_all_records(page_id)?;
            count += records.len() as u64;
            page_id = next;
        }
        Ok(count)
    }

    /// Looks up a node by primary-key value.
    pub fn find_node_by_pk(
        &self,
        table_id: TableId,
        value: &Value,
    ) -> Result<Option<NodeId>, StorageError> {
        let Some(table) = self.catalog.table(table_id) else {
            return Err(StorageError::Graph(format!(
                "table {} does not exist",
                table_id.0
            )));
        };
        if table.kind != TableKind::Node || table.primary_key.is_none() {
            return Ok(None);
        }
        let key = encode_key(value)?;
        Ok(self
            .pk_indexes
            .get(&table_id)
            .and_then(|map| map.get(&key).copied()))
    }

    // ---- Adjacency -------------------------------------------------------

    fn adjacency_dir_info(
        &self,
        table_id: TableId,
        direction: Direction,
    ) -> Result<(u32, TableId, TableId), StorageError> {
        let Some(table) = self.catalog.table(table_id) else {
            return Err(StorageError::Graph(format!(
                "relationship table {} does not exist",
                table_id.0
            )));
        };
        if table.kind != TableKind::Rel {
            return Err(StorageError::Graph(format!(
                "table `{}` is not a relationship table",
                table.name
            )));
        }
        let header = self
            .headers
            .get(&table_id)
            .copied()
            .ok_or_else(|| StorageError::Graph("missing relationship table header".into()))?;
        let from = table.from_table.expect("relationship has FROM");
        let to = table.to_table.expect("relationship has TO");
        match direction {
            Direction::Out => Ok((header.out_dir_first, from, to)),
            Direction::In => Ok((header.in_dir_first, to, from)),
        }
    }

    fn bucket_dir_location(dir_first: u32, bucket: u32) -> (u32, usize) {
        let page_offset = bucket / DIRECTORY_CAPACITY as u32;
        let index = (bucket % DIRECTORY_CAPACITY as u32) as usize;
        (dir_first + page_offset, index)
    }

    fn read_bucket_head(&mut self, dir_first: u32, bucket: u32) -> Result<u32, StorageError> {
        let (page_id, index) = Self::bucket_dir_location(dir_first, bucket);
        let head = self.read_page(page_id, |page| {
            page.directory_get(index).ok_or(StorageError::CorruptPage {
                page_id,
                reason: "adjacency directory index out of range",
            })
        })?;
        self.stats.adjacency_page_reads += 1;
        Ok(head)
    }

    fn write_bucket_head(
        &mut self,
        dir_first: u32,
        bucket: u32,
        head: u32,
    ) -> Result<(), StorageError> {
        let (page_id, index) = Self::bucket_dir_location(dir_first, bucket);
        self.modify_page(page_id, |page| page.directory_set_unsealed(index, head))
    }

    fn insert_adjacency(
        &mut self,
        table_id: TableId,
        direction: Direction,
        key_node: NodeId,
        edge_id: EdgeId,
        neighbor: NodeId,
    ) -> Result<(), StorageError> {
        let (dir_first, key_table, _neighbor_table) =
            self.adjacency_dir_info(table_id, direction)?;
        if key_node.table_id != key_table {
            return Err(StorageError::Graph(format!(
                "adjacency key table {} does not match expected table {}",
                key_node.table_id.0, key_table.0
            )));
        }
        let bucket = hash_node_id(key_node);
        let head = self.read_bucket_head(dir_first, bucket)?;
        let entry = encode_adjacency_entry(key_node, edge_id, neighbor);
        let new_page = if head == 0 {
            let page = self.allocate_page(PageType::Slotted)?;
            self.append_slotted(page, &entry)?
                .ok_or(StorageError::RecordTooLarge)?;
            Some(page)
        } else if self.append_slotted(head, &entry)?.is_some() {
            None
        } else {
            let page = self.allocate_page(PageType::Slotted)?;
            self.append_slotted(page, &entry)?
                .ok_or(StorageError::RecordTooLarge)?;
            self.modify_page(page, |node| {
                node.set_next_page_unsealed(head);
                Ok(())
            })?;
            Some(page)
        };
        if let Some(new_head) = new_page {
            self.write_bucket_head(dir_first, bucket, new_head)?;
        }
        Ok(())
    }

    /// Returns all neighbors of `node_id` in the requested direction for a
    /// relationship table.
    pub fn neighbors(
        &mut self,
        table_id: TableId,
        direction: Direction,
        node_id: NodeId,
    ) -> Result<Vec<Neighbor>, StorageError> {
        let (dir_first, key_table, neighbor_table) =
            self.adjacency_dir_info(table_id, direction)?;
        if node_id.table_id != key_table {
            return Err(StorageError::Graph(format!(
                "node table {} does not match adjacency key table {}",
                node_id.table_id.0, key_table.0
            )));
        }
        let bucket = hash_node_id(node_id);
        let mut page_id = self.read_bucket_head(dir_first, bucket)?;
        let mut result = Vec::new();
        while page_id != 0 {
            let (next, records) = self.read_all_records(page_id)?;
            self.stats.adjacency_page_reads += 1;
            for (_slot, bytes) in records {
                if bytes.len() != ADJ_ENTRY_SIZE {
                    return Err(StorageError::RowEncoding(format!(
                        "adjacency entry must be {ADJ_ENTRY_SIZE} bytes, got {}",
                        bytes.len()
                    )));
                }
                self.stats.adjacency_entries_read += 1;
                let (key_page, key_slot) = decode_local_id(&bytes[0..LOCAL_ID_SIZE]);
                if key_page != node_id.page_id || key_slot != node_id.slot_id {
                    continue;
                }
                let (edge_page, edge_slot) =
                    decode_local_id(&bytes[LOCAL_ID_SIZE..LOCAL_ID_SIZE * 2]);
                let (neighbor_page, neighbor_slot) =
                    decode_local_id(&bytes[LOCAL_ID_SIZE * 2..ADJ_ENTRY_SIZE]);
                result.push(Neighbor {
                    edge_id: EdgeId {
                        table_id,
                        page_id: edge_page,
                        slot_id: edge_slot,
                    },
                    neighbor: NodeId {
                        table_id: neighbor_table,
                        page_id: neighbor_page,
                        slot_id: neighbor_slot,
                    },
                });
            }
            page_id = next;
        }
        Ok(result)
    }
}
