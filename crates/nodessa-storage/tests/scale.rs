use std::time::Instant;

use nodessa_storage::row::ColumnSchema;
use nodessa_storage::{Direction, GraphStore};
use nodessa_types::{DataType, Value};
use tempfile::tempdir;

#[test]
fn scale_smoke() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("smoke.nodessa");
    let started = Instant::now();
    let mut store = GraphStore::open_with_capacity(&path, 4096).unwrap();
    store.begin().unwrap();
    let nodes = store
        .create_node_table(
            "Person",
            vec![ColumnSchema::new("id", DataType::Int64)],
            Some(0),
        )
        .unwrap();
    let knows = store
        .create_rel_table(
            "Knows",
            nodes,
            nodes,
            vec![ColumnSchema::new("since", DataType::Int64)],
        )
        .unwrap();
    store.commit().unwrap();

    let node_count = 2_000u64;
    let edge_count = 6_000u64;
    let phase = Instant::now();
    let mut ids = Vec::with_capacity(node_count as usize);
    store.begin().unwrap();
    for id in 0..node_count {
        ids.push(
            store
                .create_node(nodes, &[Value::Int64(id as i64)])
                .unwrap(),
        );
    }
    store.commit().unwrap();
    eprintln!("nodes loaded in {:?}", phase.elapsed());

    let phase = Instant::now();
    let degree = edge_count / node_count;
    let mut inserted = 0u64;
    let batch = 2_000u64;
    let mut commit_time = std::time::Duration::ZERO;
    let mut op_time = std::time::Duration::ZERO;
    while inserted < edge_count {
        let end = (inserted + batch).min(edge_count);
        store.begin().unwrap();
        let phase_op = Instant::now();
        for edge_index in inserted..end {
            let src_index = edge_index / degree;
            let dst_index = (src_index * 31 + (edge_index % degree) * 17 + 1) % node_count;
            store
                .create_edge(
                    knows,
                    ids[src_index as usize],
                    ids[dst_index as usize],
                    &[Value::Int64(edge_index as i64)],
                )
                .unwrap();
        }
        op_time += phase_op.elapsed();
        let phase_commit = Instant::now();
        store.commit().unwrap();
        commit_time += phase_commit.elapsed();
        inserted = end;
    }
    eprintln!(
        "edges loaded in {:?} (ops={op_time:?} commits={commit_time:?})",
        phase.elapsed()
    );
    let phase = Instant::now();
    store.checkpoint().unwrap();
    eprintln!("checkpoint in {:?}", phase.elapsed());
    let load_time = started.elapsed();

    drop(store);
    let phase = Instant::now();
    let mut store = GraphStore::open_with_capacity(&path, 4096).unwrap();
    eprintln!("reopen in {:?}", phase.elapsed());
    let phase = Instant::now();
    assert_eq!(store.row_count(nodes).unwrap(), node_count);
    assert_eq!(store.row_count(knows).unwrap(), edge_count);
    eprintln!("count in {:?}", phase.elapsed());

    let phase = Instant::now();
    store.reset_stats();
    let mut total_neighbors = 0usize;
    for id in &ids {
        total_neighbors += store.neighbors(knows, Direction::Out, *id).unwrap().len();
    }
    let stats = store.stats();
    assert_eq!(total_neighbors as u64, edge_count);
    assert_eq!(stats.edge_heap_rows_scanned, 0);
    assert!(stats.adjacency_page_reads > 0);
    eprintln!("expansion in {:?}", phase.elapsed());
    let phase = Instant::now();
    assert_eq!(store.scan_edges(knows).unwrap().len() as u64, edge_count);
    eprintln!("edge scan in {:?}", phase.elapsed());
    eprintln!(
        "scale smoke: nodes={node_count} edges={edge_count} load={load_time:?} total={:?} adjacency_pages={} entries={}",
        started.elapsed(),
        stats.adjacency_page_reads,
        stats.adjacency_entries_read
    );
}

#[test]
#[ignore = "heavy stage 2 acceptance: 1M nodes + 5M edges"]
fn stage2_acceptance_1m_nodes_5m_edges() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("acceptance.nodessa");
    let started = Instant::now();

    let pool_frames = 32_768;
    let mut store = GraphStore::open_with_capacity(&path, pool_frames).unwrap();
    store.begin().unwrap();
    let nodes = store
        .create_node_table(
            "Person",
            vec![ColumnSchema::new("id", DataType::Int64)],
            Some(0),
        )
        .unwrap();
    let knows = store
        .create_rel_table(
            "Knows",
            nodes,
            nodes,
            vec![ColumnSchema::new("since", DataType::Int64)],
        )
        .unwrap();
    store.commit().unwrap();

    let node_count = 1_000_000u64;
    let edge_count = 5_000_000u64;
    let degree = edge_count / node_count;

    // Nodes are loaded in batches and addresses are recovered through the
    // primary-key index. The index is in memory, so store the NodeIds needed
    // for edge creation in a compact vector.
    let mut ids = Vec::with_capacity(node_count as usize);
    let mut next_id = 0u64;
    while next_id < node_count {
        let end = (next_id + 100_000).min(node_count);
        store.begin().unwrap();
        for id in next_id..end {
            ids.push(
                store
                    .create_node(nodes, &[Value::Int64(id as i64)])
                    .unwrap(),
            );
        }
        store.commit().unwrap();
        next_id = end;
    }
    eprintln!("loaded {node_count} nodes in {:?}", started.elapsed());
    store.checkpoint().unwrap();

    let mut inserted = 0u64;
    let batch = 8_000u64;
    while inserted < edge_count {
        let end = (inserted + batch).min(edge_count);
        store.begin().unwrap();
        for edge_index in inserted..end {
            let src_index = edge_index / degree;
            let dst_index = (src_index * 31 + (edge_index % degree) * 17 + 1) % node_count;
            store
                .create_edge(
                    knows,
                    ids[src_index as usize],
                    ids[dst_index as usize],
                    &[Value::Int64(edge_index as i64)],
                )
                .unwrap();
        }
        store.commit().unwrap();
        inserted = end;
        if inserted.is_multiple_of(500_000) {
            eprintln!(
                "inserted {inserted}/{edge_count} edges in {:?}",
                started.elapsed()
            );
            store.checkpoint().unwrap();
        }
    }
    eprintln!("loaded {edge_count} edges in {:?}", started.elapsed());
    drop(store);
    drop(ids);

    let mut store = GraphStore::open_with_capacity(&path, pool_frames).unwrap();
    assert_eq!(store.row_count(nodes).unwrap(), node_count);
    assert_eq!(store.row_count(knows).unwrap(), edge_count);
    eprintln!("reopened and counted in {:?}", started.elapsed());

    // Retrieve a seed NodeId through the recovered primary-key index.
    let seed_id = store
        .find_node_by_pk(nodes, &Value::Int64(123))
        .unwrap()
        .unwrap();
    store.reset_stats();
    let seed_neighbors = store.neighbors(knows, Direction::Out, seed_id).unwrap();
    assert_eq!(seed_neighbors.len() as u64, degree);
    let one_hop_stats = store.stats();
    assert_eq!(one_hop_stats.edge_heap_rows_scanned, 0);
    assert!(one_hop_stats.adjacency_page_reads > 0);

    // Full single-hop expansion over all start nodes must touch adjacency
    // structures only, never the relationship heap.
    store.reset_stats();
    let mut total = 0usize;
    for id in 0..node_count {
        let node_id = store
            .find_node_by_pk(nodes, &Value::Int64(id as i64))
            .unwrap()
            .unwrap();
        total += store
            .neighbors(knows, Direction::Out, node_id)
            .unwrap()
            .len();
    }
    assert_eq!(total as u64, edge_count);
    let stats = store.stats();
    assert_eq!(stats.edge_heap_rows_scanned, 0);
    assert!(stats.adjacency_page_reads > 0);
    eprintln!(
        "full expansion rows={total} adjacency_pages={} entries={} total={:?}",
        stats.adjacency_page_reads,
        stats.adjacency_entries_read,
        started.elapsed()
    );

    store.checkpoint().unwrap();
    eprintln!("full checkpoint in {:?}", started.elapsed());
    drop(store);
    let mut store = GraphStore::open_with_capacity(&path, pool_frames).unwrap();
    assert_eq!(store.row_count(nodes).unwrap(), node_count);
    assert_eq!(store.row_count(knows).unwrap(), edge_count);
    eprintln!(
        "final checkpoint+restart verified in {:?}",
        started.elapsed()
    );
}
