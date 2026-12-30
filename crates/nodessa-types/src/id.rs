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
}
