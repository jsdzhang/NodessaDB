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

## 下一步

- 阶段 2：Catalog、行编码、节点表/边表堆文件、邻接存储 v1、主键约束，把 `nodessa-storage`
  接入 `Session` 与 CLI，使数据真正落盘并重启可读
