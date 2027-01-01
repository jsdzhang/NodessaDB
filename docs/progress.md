# 开发进度记录

按 `PLAN.md` 第 4 节 Definition of Done 记录每个阶段的完成项、验收结果与验证命令。
失败日志目录为 `docs/failures/`（当前没有需要保留的失败日志）。

## 阶段 0：内存版竖切（2026-12-30）

- 状态：完成（初始提交 `ee1a824`）
- 交付：`nodessa-types` / `nodessa-parser` / `nodessa-executor` / `nodessa-cli` 的
  `CREATE` / `MATCH` 内存实现与表格 CLI
- 验收命令：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

- CLI 演示：

```text
$ cargo run -q -p nodessa-cli
nodessa> CREATE (n:Person {name: 'Alice', age: 30})
Created 1 node `Person` (node(0:0:0))
nodessa> MATCH (n:Person) RETURN n.name, n.age
| n.name | n.age |
|--------|-------|
| Alice  | 30    |
(1 row)
```

- 文档：ADR 0001/0002/0003，开发笔记 0001，`docs/backlog.md`
- 测试结果：28 个测试通过

## 阶段 1：存储引擎地基（2026-12-30）

- 状态：完成（尚未接入 `Session` / CLI）
- 交付：`nodessa-storage` 的页式存储层：
  - 4 KB 页、页头与 CRC32C 校验、meta / slotted / free-space map 页
  - `FileManager`：4 KB 对齐页读写、扩展文件、fsync、独占文件锁
  - `BufferPool`：frame/page 表、pin/unpin、脏页与未提交页标记、Clock 淘汰、write-ahead 检查
  - `WAL`：Begin/Update/Commit/Abort/Checkpoint 帧、CRC32C、fsync、尾部撕裂修复
  - 事务、redo 恢复 v1、checkpoint（刷脏页 → checkpoint 记录 → meta page → 截断 WAL）
  - 用于验收的 KV 门面（不是对外查询 API）
- 验收条目：

| 条目 | 结果 |
|---|---|
| `FileManager` 4 KB 页读写与 fsync | 完成，集成测试覆盖扩展文件与重启 |
| `Page` 页头与校验和 | 完成，页类型 / page_id / LSN / CRC32C / slot 数 / next_page |
| `BufferPool` pin/unpin、脏页、Clock 淘汰 | 完成，小 pool 强制淘汰测试通过 |
| meta / slotted / free-space map 页 | 完成 |
| slotted page 变长记录插删与整理 | 完成，10 万次随机插删测试通过 |
| WAL 格式、begin/commit/abort、fsync | 完成，`proptest` 帧编解码与尾部修复测试通过 |
| Write-ahead 规则（page LSN ≤ flushed LSN） | 完成，淘汰与 checkpoint 路径统一检查 |
| 恢复 v1：从最近 checkpoint 重放 redo | 完成，提交由 Commit 记录原子性决定 |
| checkpoint 顺序与日志截断 | 完成，meta checkpoint LSN 持久化 |
| 文件锁防止两个进程打开同一库 | 完成，`DatabaseLocked` 测试通过 |
| KV 风格测试：写入后重启可读 | 完成，`tests/storage.rs` 覆盖无 checkpoint 与 checkpoint 场景 |
| slotted page 10 万条随机记录 | 完成（`page::tests::slotted_page_100k_random_insert_delete`） |
| `proptest` 编码/解码往返 | 完成（meta page、slotted page、WAL 帧、KV 操作） |
| 崩溃测试至少 2000 轮 0 失败 | 完成，`tests/crash.rs` 默认 2000 轮（每 32 轮轮换一个新库以控制测试时长），见下方命令 |
| 页校验和检测损坏页 | 完成（整页字节翻转 + 数据文件页改坏读取返回 `CorruptPage`） |

- 验证命令：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p nodessa-storage --test crash          # 默认 2000 轮，耗时较长
NODESSA_CRASH_ROUNDS=200 cargo test -p nodessa-storage --test crash   # 短版
```

- 存储层演示（阶段 1 验收没有 CLI 命令；通过 KV 门面集成测试演示）：

```rust
let mut storage = nodessa_storage::Storage::open("demo.nodessa")?;
storage.set(b"hello", b"world")?;
drop(storage);

let mut storage = nodessa_storage::Storage::open("demo.nodessa")?;
assert_eq!(storage.get(b"hello")?.as_deref(), Some(&b"world"[..]));
```

- 文档：ADR 0004（`docs/adr/0004-wal-and-recovery.md`），开发笔记 0002
  （`docs/dev-notes/0002-stage1-storage-engine.md`）
- 测试结果：`cargo test --workspace` 共 52 个测试通过（其中 `nodessa-storage` 新增 24 个）；
  2000 轮崩溃测试 0 失败（开发机 debug 构建下约 74 秒）
- 已知限制：无 undo/steal、单写者、单页 FSM 容量上限、逻辑 redo 依赖幂等、checkpoint 同步阻塞；
  详见开发笔记 0002 第 7 节

## 阶段 2：Catalog、行编码与持久化图数据表（2027-01-01）

- 状态：完成
- 交付：
  - `nodessa-storage::row`：模式驱动的定长 + 变长行编码（null bitmap + 定长字段 + varint 字符串），
    主键类型化键编码，`proptest` 往返测试
  - `nodessa-storage::graph::GraphStore`：
    - 持久化 Catalog（page 1 页链 schema 记录）+ 每表表头页
    - 节点/关系堆文件（slotted 页链）；`NodeId`/`EdgeId` 物理 `(table_id, page_id, slot_id)`
      与 10 字节磁盘编码
    - 主键唯一性内存哈希索引（启动扫描堆重建，写事务 abort 回滚）
    - 入/出方向哈希桶邻接存储（每关系表每方向 16,384 桶，Directory 页 + slotted 桶链）
    - 页镜像/字节补丁 WAL + redo 恢复 + checkpoint
  - Parser / Executor / CLI：`CREATE NODE/REL TABLE`、关系创建、`MATCH` 节点全表扫描、
    单跳出/入路径扩展、`Session::open`、`Session::checkpoint`、CLI `--db <PATH>` 持久化
  - 文档：ADR 0005（行编码，含为什么不是 MessagePack）、开发笔记 0003
- 验收条目：

| 条目 | 结果 |
|---|---|
| Catalog：系统表记录 schema/列类型/主键/table_id，随事务持久化 | 完成（page 1 Catalog 页链 + 表头页，WAL/事务回滚覆盖） |
| 行编码：定长 + 变长字段紧凑格式，写 ADR | 完成（`row.rs`，ADR 0005） |
| `NodeId`/`EdgeId = (table_id, page_id, slot_id)`，8–12 字节 | 完成（10 字节磁盘编码，单元测试往返） |
| 节点表堆文件：插入、按 NodeId 取行、全表扫描 | 完成（`create_node/get_node/scan_nodes` + 跨重启测试） |
| 边表：`(src, dst, props)` 存堆文件 | 完成（`create_edge/get_edge/scan_edges`） |
| 邻接 v1：出边列表 + 入边列表，按方向取邻居 | 完成（`neighbors(rel, Out/In, node)`，哈希桶邻接） |
| 主键约束检查 | 完成（重复/空主键拒绝，重启后仍拒绝，abort 回滚索引） |
| 交付：DDL、CREATE、节点 MATCH、单跳路径 MATCH 跑通且重启数据仍在 | 完成（executor 集成测试 + CLI `--db` 跨进程测试） |
| 插入 100 万节点 + 500 万边，重启后正确点数 | 完成，见下方重负载测试（`1,000,000` 节点 / `5,000,000` 边） |
| 单跳扩展在 500 万边上不退化到 O(N) 全表扫（计数器/日志证明只读邻接） | 完成：全量单跳扩展 `edge_heap_rows_scanned == 0`，`adjacency_page_reads = 3,060,326`、`adjacency_entries_read = 310,146,340` |
| 写满后的 checkpoint + 重启测试 | 完成：重负载测试最后一次 checkpoint 后重启再次校验节点/边数；小规模 graph 测试与 CLI `--db` 亦覆盖 |
| 阶段 0 行为回归 | 完成（原有 Session/CLI 测试保留，NodeId 断言更新为物理 id） |

- 验证命令：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test --release -p nodessa-storage --test scale -- --ignored --nocapture
```

- CLI 演示：

```text
$ cargo run -q -p nodessa-cli -- --db demo.nodessa
nodessa> CREATE NODE TABLE Person (name STRING, age INT64, PRIMARY KEY (name))
Created node table `Person` (table 0)
nodessa> CREATE REL TABLE Knows (FROM Person TO Person, since INT64)
Created rel table `Knows` (table 1)
nodessa> CREATE (a:Person {name: 'Carol', age: 25})-[:Knows {since: 2021}]->(b:Person {name: 'Dave', age: 26})
Created 1 edge `Knows` (edge(1:39:0))
nodessa> MATCH (a:Person)-[r:Knows]->(b:Person) RETURN a.name, r.since, b.name
| a.name | r.since | b.name |
|--------|---------|--------|
| Carol  | 2021    | Dave   |
(1 row)
```

  注意：带内联节点的边 `CREATE` 同时创建两个端点节点，但当前只返回并打印边结果；上面的
  EdgeId 数字取决于当前页分配顺序，仅用于展示格式。`--db` 进程退出时会 checkpoint，重启
  `nodessa --db demo.nodessa` 后 `MATCH` 仍返回该行。

- 测试结果（开发机，2026-01-01）：

  - `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`：通过
  - `cargo test --workspace`：**76 个测试通过，1 个重负载测试 ignored**（其中 `nodessa-storage`
    单元测试 17、`tests/graph.rs` 7、`tests/scale.rs` smoke 1；`tests/crash.rs` 2000 轮约 99 秒）
  - 重负载 `stage2_acceptance_1m_nodes_5m_edges`（`cargo test --release ... -- --ignored`）：
    **通过，总耗时 358.16 秒（约 6 分钟）**
    - 1,000,000 节点加载约 0.9 秒；5,000,000 边（分批 8,000 边事务 + 每 500,000 边 checkpoint）
      加载至完成约 277 秒
    - 重新打开并 `row_count` 校验：节点 1,000,000、边 5,000,000（累计 289 秒）
    - 单跳扩展：单节点邻居度为 5；对全部 1M 起始节点做单跳扩展得到 5,000,000 条邻居记录，
      `edge_heap_rows_scanned == 0`，`adjacency_page_reads = 3,060,326`，
      `adjacency_entries_read = 310,146,340`（累计 350 秒）
    - 最终 `checkpoint` 后再次重启校验计数通过（累计 358 秒）
- 已知限制：暂无更新/删除（append-only 堆与邻接）、主键索引启动时 O(N) 重建、邻接固定
  16,384 桶且每关系表固定 34 个目录页（小库浪费、超大库桶链变长）、事务 no-steal 单事务
  dirty 页受 pool 限制、页镜像/补丁 WAL 提交开销较大；详见开发笔记 0003 第 7 节

## 下一步

- 阶段 3：Cypher 前端（更完整的 Lexer/AST/Parser、Pratt 表达式、行列号错误 snippet、
  语法文档 `docs/grammar.md`、脚本测试运行器）
