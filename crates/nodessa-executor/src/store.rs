//! Minimal in-memory graph store used only by the stage 0 vertical slice.
//!
//! Everything here is private to `nodessa-executor` so replacing it with the real
//! storage engine in later stages does not change the public `Session` API.

use std::collections::BTreeMap;

use nodessa_types::{NodeId, TableId, Value};

/// One stored node: its label and property map.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NodeRecord {
    pub(crate) label: String,
    pub(crate) properties: BTreeMap<String, Value>,
}

/// Insertion-ordered list of nodes with synthetic identifiers.
#[derive(Debug, Default)]
pub(crate) struct MemoryGraph {
    nodes: Vec<NodeRecord>,
    next_node_sequence: u64,
}

impl MemoryGraph {
    /// Adds a node and returns its synthetic id.
    pub(crate) fn insert_node(
        &mut self,
        label: String,
        properties: BTreeMap<String, Value>,
    ) -> NodeId {
        let id = synthetic_node_id(self.next_node_sequence);
        self.next_node_sequence += 1;
        self.nodes.push(NodeRecord { label, properties });
        id
    }

    /// Iterates over all nodes with `label` in insertion order.
    ///
    /// This is a full scan: stage 0 has no label index yet.
    pub(crate) fn nodes_with_label<'a>(
        &'a self,
        label: &'a str,
    ) -> impl Iterator<Item = &'a NodeRecord> + 'a {
        self.nodes
            .iter()
            .filter(move |node| node.label.as_str() == label)
    }
}

/// Packs a monotonically increasing sequence into the `NodeId` fields.
///
/// Stage 0 has no pages; this only guarantees unique, readable ids. Physical
/// `(table_id, page_id, slot_id)` values arrive with the heap file in stage 2.
fn synthetic_node_id(sequence: u64) -> NodeId {
    NodeId {
        table_id: TableId(0),
        page_id: (sequence >> 16) as u32,
        slot_id: sequence as u16,
    }
}
