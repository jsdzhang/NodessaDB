# NodessaDB

NodessaDB（简称 Nodessa）是一个从零开发的嵌入式属性图数据库（学习 / 研究项目），仓库地址
<https://github.com/jsdzhang/NodessaDB>。当前进度：**阶段 0–2 已完成**——
手写解析器、页式存储引擎（4 KB 页、Buffer Pool、WAL、redo 恢复、checkpoint、文件锁），
以及基于持久化 Catalog 的节点/关系表：支持 `CREATE NODE/REL TABLE`、节点与边写入、
节点全表扫描、单跳邻接扩展、主键唯一性检查和 `--db` 持久化 CLI；完整规划器与更完整的
Cypher 子集属于后续阶段。

完整开发计划见 [`PLAN.md`](PLAN.md)，阶段进度与验收记录见 [`docs/progress.md`](docs/progress.md)，
专有名词解释表见 [`docs/glossary.md`](docs/glossary.md)（WAL、LSN、FSM 等术语），
扩展方向路线见 [`docs/backlog.md`](docs/backlog.md)，命名决定见
[ADR 0002](docs/adr/0002-project-name-nodessa.md)，许可证见下文“许可证”一节。

## 快速开始

```bash
cargo run -q -p nodessa-cli -- --db demo.nodessa
```

```text
nodessa 0.0.1 - type .help for commands, .exit to quit
nodessa> CREATE NODE TABLE Person (name STRING, age INT64, PRIMARY KEY (name))
Created node table `Person` (table 0)
nodessa> CREATE REL TABLE Knows (FROM Person TO Person, since INT64)
Created rel table `Knows` (table 1)
nodessa> CREATE (n:Person {name: 'Alice', age: 30})
Created 1 node `Person` (node(0:38:0))
nodessa> MATCH (n:Person) RETURN n.name, n.age
| n.name | n.age |
|--------|-------|
| Alice  | 30    |
(1 row)
nodessa>
```

也可以执行逐行脚本并持久化到指定数据库文件：

```bash
cargo run -q -p nodessa-cli -- --db demo.nodessa path/to/script.cypher
```

不带 `--db` 时使用临时数据库文件，退出后丢弃；带 `--db` 时数据通过 WAL/checkpoint 持久化，
重启进程后可继续读取。目前支持的语法：

- `CREATE NODE TABLE Name (col TYPE, ..., PRIMARY KEY (col))`
- `CREATE REL TABLE Name (FROM Src TO Dst, col TYPE, ...)`
- `CREATE (n:Label {prop: literal, ...})`
- `CREATE (a:Label {..})-[r:Rel {..}]->(b:Label {..})`
- `MATCH (n:Label) RETURN n.prop, ...`
- `MATCH (a:Label)-[r:Rel]->(b:Label) RETURN a.prop, r.prop, b.prop, ...`
- `MATCH (a:Label)<-[r:Rel]-(b:Label) RETURN a.prop, b.prop, ...`
- 列类型：`BOOL`、`INT64`、`FLOAT64`、`STRING`；字面量：单/双引号字符串、整数、浮点数、
  `true`、`false`、`null`；关键字大小写不敏感，语句末尾可带 `;`
- 兼容阶段 0 的隐式建表：如果 `CREATE` 的标签没有先建表，会按首次出现的属性推断列类型

## 常用命令

```bash
cargo build
cargo run -p nodessa-cli          # 启动临时数据库 REPL，输入 .exit 退出
cargo test --workspace
cargo test -p nodessa-storage     # 含默认 2000 轮崩溃测试，耗时较长
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

重负载验收测试（1M 节点 + 5M 边）默认标记为 ignored，需要显式运行：

```bash
cargo test --release -p nodessa-storage --test scale -- --ignored --nocapture
```

崩溃测试可用环境变量跑短版：

```bash
NODESSA_CRASH_ROUNDS=200 cargo test -p nodessa-storage --test crash
```

## 存储引擎（阶段 1–2）

`nodessa-storage` 是一个单文件 + 独立 WAL 的页式存储层，核心只用 `std`（以及 workspace 内
`nodessa-types`）实现：

- 4 KB 固定页：meta page、slotted data page、free-space map page、directory page；
  页头含 page type、page_id、page LSN、CRC32C 校验和与下一页指针
- `FileManager`：4 KB 对齐读写、文件扩展、`fsync`、独占文件锁
- `BufferPool`：frame/page 表、pin/unpin、脏页与未提交页标记、Clock 淘汰；淘汰与刷盘前
  检查 write-ahead 规则（`page_lsn <= flushed_lsn`）
- `WAL`：`begin/update/commit/abort/checkpoint` 记录、CRC32C 帧、追加与 fsync、尾部撕裂修复
- 恢复 v1：从最近 checkpoint 重放已提交事务的 redo；未提交事务不出现
- checkpoint：刷脏页 → 写 checkpoint 记录 → 更新 meta page → 截断 WAL
- 阶段 1 的 KV 门面 `Storage` 继续保留用于存储层测试；阶段 2 新增 `GraphStore`：
  - 持久化 Catalog（page 1 页链中的表 schema 记录）+ 每表表头页
  - 模式驱动行编码（null bitmap + 定长字段 + varint 长度变长字段）
  - 节点/关系堆文件、按 `(table_id, page_id, slot_id)` 的物理 `NodeId`/`EdgeId`
  - 主键唯一性内存哈希索引（启动扫描重建）
  - 入/出方向哈希桶邻接存储，单跳扩展只读邻接页
  - 页镜像/字节补丁 WAL 与 redo 恢复

设计取舍见 [ADR 0004](docs/adr/0004-wal-and-recovery.md)、
[ADR 0005](docs/adr/0005-row-encoding.md)，实现笔记见
[开发笔记 0002](docs/dev-notes/0002-stage1-storage-engine.md) 与
[开发笔记 0003](docs/dev-notes/0003-stage2-persistent-graph-tables.md)。

## Workspace 结构

| Crate | 职责 | 当前状态 |
|---|---|---|
| `nodessa-types` | `Value`、`DataType`、`NodeId` / `EdgeId` / `TableId` | 值/类型/id 与 10 字节 id 编码 + 单元测试 |
| `nodessa-parser` | 词法、AST、手写递归下降解析器（阶段 3 扩展完整前端） | 阶段 2 子集：`CREATE` / `MATCH` / DDL / 单跳路径 + span 错误 |
| `nodessa-planner` | Binder、逻辑计划、优化器、`EXPLAIN`（阶段 4） | 占位 |
| `nodessa-executor` | 表达式、算子、聚合、`Session` API（阶段 5） | 阶段 2：`Session` 接入 `GraphStore`、`Session::open`、DDL/CREATE/MATCH、结构化结果 |
| `nodessa-storage` | 页式存储、Buffer Pool、WAL、恢复、堆文件（阶段 1–2） | 阶段 1–2 完成：页/slotted/Directory 页、Buffer Pool、WAL、恢复、checkpoint、文件锁、KV 门面、`GraphStore`（Catalog/行编码/堆/邻接/主键） |
| `nodessa-txn` | 事务管理、锁、`ReadView` / MVCC（阶段 6） | 占位 |
| `nodessa-index` | 邻接索引、B-Tree 属性索引（阶段 2、7） | 占位（邻接 v1 暂在 `nodessa-storage::graph`） |
| `nodessa-cli` | `nodessa` 可执行文件：REPL + 脚本入口 | 已接入 `Session`，支持 `--db` 持久化与表格输出 |

后续扩展 crate（`nodessa-server`、`nodessa-vector`、`nodessa-jit`、`nodessa-dist`）不在 v0.1 创建，
接口约定见 `PLAN.md` 第 1 节“为扩展预留的接缝”。

## 设计约定（阶段 0–2）

- 核心 crate 不引入外部运行时依赖，目前只使用 `std` 与 workspace 内 crate；测试使用
  `proptest` 与 `tempfile`（见 `PLAN.md` 第 0 节）
- 禁止 `unsafe`（workspace lint 已设置 `unsafe_code = "forbid"`）
- 所有语句从 `Session` API 进入，CLI 只是前端
- `Session::execute` 接受读写语句，`Session::query` 只接受只读语句；读路径面向单个 `ReadView` / 快照设计
- 阶段 2 仍由 `Session` 把 AST 直接交给执行器；Planner/Binder 在阶段 4 接入
- 存储层单文件 + 独立 WAL，提交只 fsync WAL（no-force），未提交脏页不淘汰（no-steal），
  恢复 v1 为 redo-only；节点/关系表有强类型 schema，行编码见 ADR 0005
- 阶段 1 的 KV 门面 `Storage` 与阶段 2 的 `GraphStore` 共享页/缓冲池/WAL 基础设施，但使用
  不同的 WAL payload 与文件语义（0.x 允许不兼容）

## 架构决策记录

- [ADR 0001：嵌入式、强类型属性图作为起点](docs/adr/0001-embedded-typed-property-graph.md)
- [ADR 0002：项目命名 NodessaDB](docs/adr/0002-project-name-nodessa.md)
- [ADR 0003：采用 MIT 许可证](docs/adr/0003-mit-license.md)
- [ADR 0004：页格式、WAL 与恢复 v1](docs/adr/0004-wal-and-recovery.md)
- [ADR 0005：模式驱动的定长 + 变长行编码](docs/adr/0005-row-encoding.md)

## 许可证

本项目采用 [MIT 许可证](LICENSE)，Copyright (c) 2026 jsdzhang。代码与文档均按 MIT 许可证发布。

## 开发笔记

每完成一个功能，在 `docs/dev-notes/` 新增一篇编号笔记，记录实现过程、完成的功能、技术优缺点，
以及同类数据库的其它可选方案及优缺点，并更新 [`docs/dev-notes/README.md`](docs/dev-notes/README.md) 的索引。

- [0001 阶段 0 竖切：内存版 CREATE / MATCH 与 CLI 表格输出](docs/dev-notes/0001-stage0-vertical-slice.md)
- [0002 阶段 1：页式存储引擎、Buffer Pool、WAL 与恢复 v1](docs/dev-notes/0002-stage1-storage-engine.md)
- [0003 阶段 2：Catalog、行编码与持久化图数据表](docs/dev-notes/0003-stage2-persistent-graph-tables.md)
