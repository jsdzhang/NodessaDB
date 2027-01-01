//! Stable identifiers for tables and graph elements.

use std::fmt;

/// Identifier of a node or relationship table inside the catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TableId(pub u32);

/// Physical location of a node record: `(table_id, page_id, slot_id)`.
///
/// The layout may grow once the on-disk format is frozen in stage 1/2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId {
    pub table_id: TableId,
    pub page_id: u32,
    pub slot_id: u16,
}

impl NodeId {
    /// Packed on-disk size: `table_id (4) + page_id (4) + slot_id (2)`.
    pub const ENCODED_LEN: usize = 10;

    /// Packs the id into 10 little-endian bytes.
    pub fn to_bytes(&self) -> [u8; Self::ENCODED_LEN] {
        let mut bytes = [0u8; Self::ENCODED_LEN];
        bytes[0..4].copy_from_slice(&self.table_id.0.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.page_id.to_le_bytes());
        bytes[8..10].copy_from_slice(&self.slot_id.to_le_bytes());
        bytes
    }

    /// Decodes an id produced by [`NodeId::to_bytes`].
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::ENCODED_LEN {
            return None;
        }
        Some(Self {
            table_id: TableId(u32::from_le_bytes(bytes[0..4].try_into().ok()?)),
            page_id: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            slot_id: u16::from_le_bytes(bytes[8..10].try_into().ok()?),
        })
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "node({}:{}:{})",
            self.table_id.0, self.page_id, self.slot_id
        )
    }
}

/// Physical location of a relationship record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EdgeId {
    pub table_id: TableId,
    pub page_id: u32,
    pub slot_id: u16,
}

impl EdgeId {
    /// Packed on-disk size: `table_id (4) + page_id (4) + slot_id (2)`.
    pub const ENCODED_LEN: usize = 10;

    /// Packs the id into 10 little-endian bytes.
    pub fn to_bytes(&self) -> [u8; Self::ENCODED_LEN] {
        let mut bytes = [0u8; Self::ENCODED_LEN];
        bytes[0..4].copy_from_slice(&self.table_id.0.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.page_id.to_le_bytes());
        bytes[8..10].copy_from_slice(&self.slot_id.to_le_bytes());
        bytes
    }

    /// Decodes an id produced by [`EdgeId::to_bytes`].
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::ENCODED_LEN {
            return None;
        }
        Some(Self {
            table_id: TableId(u32::from_le_bytes(bytes[0..4].try_into().ok()?)),
            page_id: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            slot_id: u16::from_le_bytes(bytes[8..10].try_into().ok()?),
        })
    }
}

impl fmt::Display for EdgeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "edge({}:{}:{})",
            self.table_id.0, self.page_id, self.slot_id
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_display_their_components() {
        let id = NodeId {
            table_id: TableId(2),
            page_id: 7,
            slot_id: 3,
        };
        assert_eq!(id.to_string(), "node(2:7:3)");
        let edge = EdgeId {
            table_id: TableId(5),
            page_id: 1,
            slot_id: 9,
        };
        assert_eq!(edge.to_string(), "edge(5:1:9)");
    }

    #[test]
    fn ids_round_trip_through_packed_bytes() {
        let node = NodeId {
            table_id: TableId(2),
            page_id: 0x0102_0304,
            slot_id: 0xABCD,
        };
        assert_eq!(NodeId::from_bytes(&node.to_bytes()), Some(node));
        assert_eq!(node.to_bytes().len(), 10);

        let edge = EdgeId {
            table_id: TableId(5),
            page_id: 1,
            slot_id: 9,
        };
        assert_eq!(EdgeId::from_bytes(&edge.to_bytes()), Some(edge));
        assert_eq!(EdgeId::from_bytes(&[0u8; 9]), None);
    }
}
