use nodessa_storage::row::ColumnSchema;
use nodessa_storage::{Direction, GraphStore, StorageError};
use nodessa_types::{DataType, TableId, Value};
use tempfile::tempdir;

fn person_schema() -> Vec<ColumnSchema> {
    vec![
        ColumnSchema::new("name", DataType::String),
        ColumnSchema::new("age", DataType::Int64),
    ]
}

fn setup_schema(store: &mut GraphStore) -> (TableId, TableId, TableId) {
    store.begin().unwrap();
    let person = store
        .create_node_table("Person", person_schema(), Some(0))
        .unwrap();
    let city = store
        .create_node_table(
            "City",
            vec![ColumnSchema::new("name", DataType::String)],
            Some(0),
        )
        .unwrap();
    let knows = store
        .create_rel_table(
            "Knows",
            person,
            person,
            vec![ColumnSchema::new("since", DataType::Int64)],
        )
        .unwrap();
    let _lives = store
        .create_rel_table("LivesIn", person, city, vec![])
        .unwrap();
    store.commit().unwrap();
    (person, city, knows)
}

#[test]
fn catalog_node_and_edge_round_trip_across_restart() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("graph.nodessa");
    let (person, city, knows, lives);
    let (alice_id, bob_id, paris_id, knows_id);
    {
        let mut store = GraphStore::open(&path).unwrap();
        (person, city, knows) = setup_schema(&mut store);
        // The helper above returned three tables; create the fourth one now.
        lives = TableId(3);
        assert_eq!(store.table_by_name("LivesIn").unwrap().id, lives);

        store.begin().unwrap();
        alice_id = store
            .create_node(person, &[Value::String("Alice".into()), Value::Int64(30)])
            .unwrap();
        bob_id = store
            .create_node(person, &[Value::String("Bob".into()), Value::Int64(41)])
            .unwrap();
        paris_id = store
            .create_node(city, &[Value::String("Paris".into())])
            .unwrap();
        knows_id = store
            .create_edge(knows, alice_id, bob_id, &[Value::Int64(2020)])
            .unwrap();
        let lives_id = store.create_edge(lives, alice_id, paris_id, &[]).unwrap();
        assert_eq!(lives_id.table_id, lives);
        store.commit().unwrap();

        assert_eq!(
            store
                .find_node_by_pk(person, &Value::String("Alice".into()))
                .unwrap(),
            Some(alice_id)
        );
        assert_eq!(store.table_by_name("Person").unwrap().columns.len(), 2);
    }

    // Reopen and verify catalog, rows, pk lookups and adjacency.
    let mut store = GraphStore::open(&path).unwrap();
    assert_eq!(store.tables().len(), 4);
    assert_eq!(
        store
            .find_node_by_pk(person, &Value::String("Bob".into()))
            .unwrap(),
        Some(bob_id)
    );
    let alice = store.get_node(alice_id).unwrap().unwrap();
    assert_eq!(
        alice.values,
        vec![Value::String("Alice".into()), Value::Int64(30)]
    );
    let edge = store.get_edge(knows_id).unwrap().unwrap();
    assert_eq!(edge.src, alice_id);
    assert_eq!(edge.dst, bob_id);
    assert_eq!(edge.values, vec![Value::Int64(2020)]);

    let out = store.neighbors(knows, Direction::Out, alice_id).unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].edge_id, knows_id);
    assert_eq!(out[0].neighbor, bob_id);
    assert!(
        store
            .neighbors(knows, Direction::Out, bob_id)
            .unwrap()
            .is_empty()
    );
    let incoming = store.neighbors(knows, Direction::In, bob_id).unwrap();
    assert_eq!(incoming.len(), 1);
    assert_eq!(incoming[0].neighbor, alice_id);
    let city_out = store.neighbors(lives, Direction::Out, alice_id).unwrap();
    assert_eq!(city_out.len(), 1);
    assert_eq!(city_out[0].neighbor, paris_id);

    assert_eq!(store.scan_nodes(person).unwrap().len(), 2);
    assert_eq!(store.scan_edges(knows).unwrap().len(), 1);
    assert_eq!(store.row_count(lives).unwrap(), 1);
}

#[test]
fn primary_key_uniqueness_and_abort_are_enforced() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("pk.nodessa");
    let mut store = GraphStore::open(&path).unwrap();
    store.begin().unwrap();
    let person = store
        .create_node_table("Person", person_schema(), Some(0))
        .unwrap();
    store
        .create_node(person, &[Value::String("Alice".into()), Value::Int64(30)])
        .unwrap();
    store.commit().unwrap();

    store.begin().unwrap();
    assert!(matches!(
        store.create_node(person, &[Value::String("Alice".into()), Value::Int64(99)]),
        Err(StorageError::Graph(_))
    ));
    // Abort the failed transaction: the table's rows must be unchanged.
    store.abort().unwrap();
    assert_eq!(store.scan_nodes(person).unwrap().len(), 1);
    assert_eq!(store.row_count(person).unwrap(), 1);

    store.begin().unwrap();
    let bob = store
        .create_node(person, &[Value::String("Bob".into()), Value::Int64(41)])
        .unwrap();
    store.abort().unwrap();
    assert_eq!(store.get_node(bob).unwrap(), None);
    assert_eq!(
        store
            .find_node_by_pk(person, &Value::String("Bob".into()))
            .unwrap(),
        None
    );

    // Catalog change rolled back together with data.
    store.begin().unwrap();
    store
        .create_node_table(
            "Temp",
            vec![ColumnSchema::new("id", DataType::Int64)],
            Some(0),
        )
        .unwrap();
    store.abort().unwrap();
    assert!(store.table_by_name("Temp").is_none());
}

#[test]
fn row_types_nulls_and_reopen_without_checkpoint() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("recover.nodessa");
    let mut store = GraphStore::open(&path).unwrap();
    store.begin().unwrap();
    let thing = store
        .create_node_table(
            "Thing",
            vec![
                ColumnSchema::new("id", DataType::Int64),
                ColumnSchema::new("active", DataType::Bool),
                ColumnSchema::new("ratio", DataType::Float64),
                ColumnSchema::new("note", DataType::String),
            ],
            Some(0),
        )
        .unwrap();
    let id = store
        .create_node(
            thing,
            &[
                Value::Int64(7),
                Value::Bool(true),
                Value::Float64(1.5),
                Value::Null,
            ],
        )
        .unwrap();
    store.commit().unwrap();
    drop(store);

    // No checkpoint happened: catalog, header, heap pages and pk index are all
    // recovered from the WAL.
    let mut store = GraphStore::open(&path).unwrap();
    let row = store.get_node(id).unwrap().unwrap();
    assert_eq!(
        row.values,
        vec![
            Value::Int64(7),
            Value::Bool(true),
            Value::Float64(1.5),
            Value::Null
        ]
    );
    assert_eq!(
        store.find_node_by_pk(thing, &Value::Int64(7)).unwrap(),
        Some(id)
    );
    assert!(matches!(
        store.create_node(
            thing,
            &[
                Value::Null,
                Value::Bool(true),
                Value::Float64(0.0),
                Value::Null
            ]
        ),
        Err(StorageError::NoActiveTransaction)
    ));

    store.begin().unwrap();
    assert!(matches!(
        store.create_node(
            thing,
            &[
                Value::Null,
                Value::Bool(true),
                Value::Float64(0.0),
                Value::Null
            ]
        ),
        Err(StorageError::Graph(_))
    ));
    store.abort().unwrap();
}

#[test]
fn uncommitted_graph_transaction_is_ignored_on_reopen() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("uncommitted.nodessa");
    {
        let mut store = GraphStore::open(&path).unwrap();
        store.begin().unwrap();
        let person = store
            .create_node_table("Person", person_schema(), Some(0))
            .unwrap();
        store
            .create_node(person, &[Value::String("Alice".into()), Value::Int64(30)])
            .unwrap();
        store.commit().unwrap();

        // Open transaction dropped without commit (simulates a crash).
        store.begin().unwrap();
        store
            .create_node(person, &[Value::String("Ghost".into()), Value::Int64(0)])
            .unwrap();
    }
    let mut store = GraphStore::open(&path).unwrap();
    let person = store.table_by_name("Person").unwrap().id;
    assert_eq!(store.scan_nodes(person).unwrap().len(), 1);
    assert_eq!(
        store
            .find_node_by_pk(person, &Value::String("Ghost".into()))
            .unwrap(),
        None
    );
}

#[test]
fn multi_page_heap_checkpoint_and_restart() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("bigheap.nodessa");
    let mut store = GraphStore::open_with_capacity(&path, 256).unwrap();
    store.begin().unwrap();
    let item = store
        .create_node_table(
            "Item",
            vec![
                ColumnSchema::new("id", DataType::Int64),
                ColumnSchema::new("payload", DataType::String),
            ],
            Some(0),
        )
        .unwrap();
    store.commit().unwrap();

    store.begin().unwrap();
    let payload = "x".repeat(80);
    for i in 0..500i64 {
        store
            .create_node(item, &[Value::Int64(i), Value::String(payload.clone())])
            .unwrap();
    }
    store.commit().unwrap();
    let pages_before = store.meta().next_page_id;
    assert!(pages_before > 6, "500 rows should span several pages");

    // Dump one more transaction and checkpoint; WAL should truncate.
    store.begin().unwrap();
    store
        .create_node(item, &[Value::Int64(500), Value::String(payload.clone())])
        .unwrap();
    store.commit().unwrap();
    let wal_path = {
        let mut p = path.clone().into_os_string();
        p.push(".wal");
        std::path::PathBuf::from(p)
    };
    assert!(std::fs::metadata(&wal_path).unwrap().len() > 0);
    store.checkpoint().unwrap();
    assert_eq!(std::fs::metadata(&wal_path).unwrap().len(), 0);
    drop(store);

    let mut store = GraphStore::open(&path).unwrap();
    assert_eq!(store.row_count(item).unwrap(), 501);
    let rows = store.scan_nodes(item).unwrap();
    assert_eq!(rows.len(), 501);
    assert_eq!(rows[0].values[0], Value::Int64(0));
    assert_eq!(rows[500].values[0], Value::Int64(500));
    assert_eq!(
        store.find_node_by_pk(item, &Value::Int64(500)).unwrap(),
        Some(rows[500].id)
    );
}

#[test]
fn adjacency_lookup_uses_adjacency_pages_not_edge_heap_scan() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("adj.nodessa");
    let mut store = GraphStore::open(&path).unwrap();
    let (person, city, knows) = setup_schema(&mut store);

    store.begin().unwrap();
    let ids: Vec<_> = (0..20i64)
        .map(|i| {
            store
                .create_node(person, &[Value::String(format!("p{i}")), Value::Int64(i)])
                .unwrap()
        })
        .collect();
    let city_id = store
        .create_node(city, &[Value::String("C".into())])
        .unwrap();
    for i in 0..19 {
        store
            .create_edge(knows, ids[i], ids[i + 1], &[Value::Int64(i as i64)])
            .unwrap();
    }
    let _ = city_id;
    store.commit().unwrap();

    store.reset_stats();
    let outgoing = store.neighbors(knows, Direction::Out, ids[5]).unwrap();
    assert_eq!(outgoing.len(), 1);
    assert_eq!(outgoing[0].neighbor, ids[6]);
    let stats = store.stats();
    assert!(stats.adjacency_page_reads > 0);
    assert!(stats.adjacency_entries_read > 0);
    assert_eq!(stats.edge_heap_rows_scanned, 0);

    let incoming = store.neighbors(knows, Direction::In, ids[6]).unwrap();
    assert_eq!(incoming.len(), 1);
    assert_eq!(incoming[0].neighbor, ids[5]);

    store.reset_stats();
    let edges = store.scan_edges(knows).unwrap();
    assert_eq!(edges.len(), 19);
    assert_eq!(store.stats().edge_heap_rows_scanned, 19);
}

#[test]
fn edge_endpoints_and_types_are_validated() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("validate.nodessa");
    let mut store = GraphStore::open(&path).unwrap();
    let (person, city, knows) = setup_schema(&mut store);
    store.begin().unwrap();
    let alice = store
        .create_node(person, &[Value::String("Alice".into()), Value::Int64(30)])
        .unwrap();
    let paris = store
        .create_node(city, &[Value::String("Paris".into())])
        .unwrap();
    // Wrong endpoint table type.
    assert!(matches!(
        store.create_edge(knows, alice, paris, &[Value::Int64(1)]),
        Err(StorageError::Graph(_))
    ));
    // Wrong property type.
    assert!(matches!(
        store.create_edge(knows, alice, alice, &[Value::String("x".into())]),
        Err(StorageError::RowEncoding(_))
    ));
    // Missing endpoint node.
    let missing = nodessa_types::NodeId {
        table_id: person,
        page_id: 999,
        slot_id: 0,
    };
    assert!(
        store
            .create_edge(knows, alice, missing, &[Value::Int64(1)])
            .is_err()
    );
    store.abort().unwrap();
    assert!(store.table_by_name("Person").is_some());
}
