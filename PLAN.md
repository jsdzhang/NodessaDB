# 从零开发一个图数据库：24 周学习型项目计划

> 目标：用 Rust 从零实现一个**嵌入式属性图数据库**（单机、单文件、支持 Cypher 子集），
> 在造轮子的过程中把数据库内核的存储、索引、查询编译、执行、事务与恢复完整走一遍。
> 定位是**学习与研究**，不是生产级产品。
>
> 预计投入：每周 10–15 小时，共约 24 周（约 6 个月）。全职约 10–12 周可完成。
> 最终形态：`cargo add nodessa` 可作为库嵌入，也带一个 `nodessa` REPL/CLI；性能目标是对标
> 现代列存图数据库（Kùzu/LadybugDB）的**架构**，不追求追平性能。
>
> 范围策略：**v0.1 只交付嵌入式单机核心**；分布式、多模型、向量检索、完整 Cypher、
> 网络协议、JIT 等不是"不做"，而是 **v0.2+ 的扩展方向**——v0.1 就要在接口与分层上留好接缝
> （见第 1 节"扩展接缝"与第 10 节"扩展路线图"）。

---

## 0. 先定边界（第一周就要写进 README）

### 做什么

- 数据模型：**强类型属性图**（typed property graph）
  - 节点表 `Person(id INT64, name STRING, age INT64, PRIMARY KEY(id))`
  - 边表 `knows(FROM Person TO Person, since INT64)`，边可以有属性
  - 初期一个节点一个标签（Kùzu 风格），多标签放到最后再说
- 查询语言：**openCypher 子集**
  - DDL：`CREATE NODE TABLE` / `CREATE REL TABLE`
  - 查询：`MATCH`（定长路径、方向、边类型）、`WHERE`、`RETURN`、`DISTINCT`、`ORDER BY`、`SKIP/LIMIT`、`WITH`、`OPTIONAL MATCH`（后期）、聚合 `count/sum/avg/min/max/collect`
  - 写入：`CREATE`、`SET`、`DELETE`、`DETACH DELETE`、`MERGE`（基础）
  - 后期：变长路径 `*1..k`、`shortestPath`、参数 `$param`
- 存储：单文件页式存储 + 独立 WAL 文件；4 KB 页；带 buffer pool、checkpoint、崩溃恢复
- 事务：ACID、单写多读；先做 WAL + 锁，MVCC 作为进阶
- 形态：Rust 库 + CLI REPL；Python 绑定放到最后
- 扩展算法：PageRank、WCC、BFS 作为内置过程

### v0.1 不做、但作为扩展方向保留的能力

以下能力不进入 24 周的 v0.1 范围，但**不是永远不做**，而是 v0.2+ 的扩展路线。
现在的架构与接口必须为它们留好接缝（详见第 1 节与第 10 节）：

| 扩展方向 | 为什么 v0.1 不做 | 现在就要留的扩展点 |
|---|---|---|
| 分布式、复制、分片、Raft | 先有正确的单机存储、事务和恢复，分布式才有意义 | 存储走 `Storage` trait；LSN、事务号贯穿页格式；读路径面向快照/`ReadView` 设计；写入走单一日志流 |
| 多模型（向量/全文/文档/时序）与向量索引 | 先把图模型和查询引擎做扎实，多模型是 Planner/索引层的横向扩展 | `Value` 用可扩展枚举；索引做成可插拔 trait；Scan 节点不绑定单一索引类型 |
| 完整 Cypher / GQL、子查询、存储过程、触发器、视图 | 现有子集已覆盖核心执行路径，一次做全语言面会掩盖内核问题 | AST 保留 span 与扩展位；Parser、Binder、Planner 解耦；函数/过程用注册表 |
| 网络协议（pgwire / Bolt / HTTP）、权限、认证、多租户 | 先把库内 `Session` API 稳定下来 | 所有查询走统一 `Session` API，CLI 只是它的一个前端；错误分类可映射到协议错误码 |
| JIT、GPU、异步运行时 | 先用基准量化表达式与算子的热点，再决定是否值得编译/卸载 | 表达式走独立求值接口；执行算子实现 `Operator` trait，后端可替换而不改逻辑计划 |
| GUI | 纯外围，任何时候都能做 | 结果集与元数据接口保持稳定 |

> 任何"顺手加一个"的想法先进 `docs/backlog.md` 的扩展路线里，不挤占当前阶段；
> v0.1 只做本计划明确列出的功能，扩展方向按第 10 节的顺序在 v0.2+ 逐条启动。

### 语言与关键依赖

- **Rust**（stable，edition 2024），核心库只用 `std`
- 允许的非核心依赖：`thiserror`（错误）、`clap`（CLI）、`crc32c`（页校验，或自己写查表实现）
- 开发依赖：`proptest`（属性测试）、`criterion`（基准）、`tempfile`
- **解析器手写**（不用 nom/pest/chumsky），这是学习重点之一

---

## 1. 总体架构

```
             nodessa-cli (REPL / 脚本执行)
                    │
        ┌───────────▼────────────┐
        │       nodessa-parser       │  字符串 → Token → AST
        ├────────────────────────┤
        │       nodessa-planner      │  Binder(名字/类型/作用域) → 逻辑计划 → 优化器 → 物理计划
        ├────────────────────────┤
        │      nodessa-executor      │  表达式求值 + 算子（迭代器 → 批式/向量化）
        ├────────────────────────┤
        │  nodessa-storage / nodessa-txn │  Catalog、堆文件、邻接存储、索引、Buffer Pool、WAL、恢复、事务
        └───────────┬────────────┘
                    ▼
             磁盘：db 文件 + WAL 文件
```

### 分层原则

1. 每层只调用下一层，不跨层偷懒（Parser 不碰存储，Executor 不拼 SQL 字符串）。
2. 每层有自己的数据类型与错误类型，边界处显式转换。
3. 先竖切再横切：每个阶段都以"能从 CLI 跑通一条查询"为终点。

### 为扩展预留的接缝（v0.1 阶段就要遵守，不额外实现功能）

1. **入口统一**：CLI 不直接调用执行器内部，所有语句通过协议无关的
   `Session::{execute, query}`（放在 `nodessa-executor` 或独立的 `nodessa-api`）进入。
   将来加 Bolt / pgwire / HTTP 只是新增前端 crate，不改内核。
2. **存储抽象**：`nodessa-storage` 对外只暴露 `Storage` / `Catalog` 级 trait 与页、日志接口；
   页式单文件是默认后端，未来可替换为对象存储或 LSM 后端。
3. **快照语义**：事务从第一天就带 `ReadView`/snapshot 概念（v1 可以只是锁 + 快照号），
   为 MVCC 和副本读铺路；所有读路径只接受一个 `ReadView`。
4. **索引可插拔**：定义 `Index` trait（等值/范围/邻接，以及未来的向量/全文），
   Planner 通过能力描述（支持哪些谓词、是否有序、代价）选择索引。
5. **表达式与算子可替换**：表达式走 `Expr` 求值接口，执行走 `Operator` trait；
   向量化（阶段 9）或未来的 JIT 后端替换实现，不改逻辑计划。
6. **类型系统可扩展**：`DataType` / `Value` 是枚举，后续加 `Vector`、`Json`、`Timestamp`
   等类型不破坏分层。
7. **扩展 crate 不混入核心**：v0.2+ 的 `nodessa-server`、`nodessa-vector`、`nodessa-jit`、`nodessa-dist`
   都放 `crates/`，v0.1 不创建，但接口按上面的约定设计。

### Cargo workspace

```
NodessaDB/
├── Cargo.toml                  # [workspace]
├── docs/
│   ├── adr/                    # 架构决策记录（每个重要取舍一篇）
│   ├── grammar.md              # 支持的 Cypher 子集语法
│   └── backlog.md
├── crates/
│   ├── nodessa-types/              # Value、DataType、LogicalType、Row、NodeId、EdgeId、错误
│   ├── nodessa-storage/            # pager、page、buffer_pool、heap、wal、recovery、catalog
│   ├── nodessa-parser/             # lexer、AST、parser
│   ├── nodessa-planner/            # binder、逻辑计划、优化器、explain
│   ├── nodessa-executor/           # 表达式、算子、聚合、函数
│   ├── nodessa-txn/                # 事务管理、锁、MVCC（后期）
│   ├── nodessa-index/              # 属性索引、邻接索引（后期）
│   ├── nodessa-cli/                # REPL、脚本测试运行器
│   └── nodessa-python/             # PyO3 绑定（最后）
├── testdata/                   # 小型图数据集、脚本测试用例
└── benches/
```

> v0.2+ 扩展 crate 预留给 `nodessa-server`（网络协议与多租户）、`nodessa-vector`（向量/全文索引）、
> `nodessa-jit`（JIT 后端）、`nodessa-dist`（分布式/复制）。v0.1 不创建，但接口按"扩展接缝"设计。

---

## 2. 分阶段计划

每个阶段都有：**目标 / 任务 / 交付物 / 验收标准（Definition of Done）/ 参考阅读**。
验收标准写不出来或过不了的，不进入下一阶段。

### 阶段 0：走通一条竖线（第 1 周）

**目标**：先有"感觉"，用最笨的方式让一条查询从输入走到输出。

- [x] `cargo new` 建 workspace 与 `nodessa-types`、`nodessa-parser`、`nodessa-executor`、`nodessa-cli` 空壳
- [x] `Value` 枚举：`Null, Bool, Int64, Float64, String, Node(id), Edge(id)`；`DataType` 枚举
- [x] 只支持两条语句的内存版实现：
  - `CREATE (n:Person {name: 'Alice', age: 30})`
  - `MATCH (n:Person) RETURN n.name, n.age`
- [x] CLI：逐行读入，打印表格结果
- [x] 建立 ADR 目录，写第 1 篇：为什么是嵌入式 + 强类型属性图
- [x] 写下 v0.1 范围与扩展方向清单（`docs/backlog.md`，扩展方向见第 10 节）

**验收**：`cargo run -p nodessa-cli` 输入两条语句，输出 `Alice | 30`；`cargo test` 全绿。
**参考**：CMU 15-445 Lecture 1–2（数据库 vs 文件系统、关系模型）。

---

### 阶段 1：存储引擎地基（第 2–4 周）

**目标**：一个能持久化、掉电不丢、可恢复的页式存储层。这是整门课最硬的部分。

**任务**

- [x] `FileManager`：打开/扩展数据库文件；读/写 4 KB 对齐页；`fsync` 封装
- [x] `Page`：页头（页类型、page_id、LSN、校验和、slot 数）+ 页体
- [x] `BufferPool`：frame 表、page 表、pin/unpin、脏页标记、LRU/Clock 淘汰、按需刷盘
- [x] 页类型：meta page（根页号、版本、页大小、checkpoint LSN）、slotted data page、free-space map
- [x] slotted page：变长记录的插入/读取/删除（页内空闲空间整理）
- [x] `WAL`：记录格式（LSN、txn_id、type、payload、prev_lsn）、`begin/commit/abort`、append + `fsync`
- [x] **Write-Ahead 规则**：提交前日志落盘；脏页落盘前对应日志必须已落盘（page LSN ≤ flushed LSN）
- [x] 恢复 v1（简单版）：启动时从最近 checkpoint 重放 redo 日志；提交点由 commit 记录原子性决定
- [x] checkpoint：刷脏页 → 写 checkpoint 记录 → 更新 meta page；日志截断
- [x] 文件锁，防止两个进程打开同一个库

**交付物**：`nodessa-storage` 通过独立的 KV 风格测试（给一个 key/value，重启后可读）；`docs/adr/0004-wal-and-recovery.md`（ADR 0002/0003 已用于命名与许可证，WAL 决策顺延为 0004）。

**验收**

- [x] 单元测试：slotted page 插删 10 万条随机记录，编码/解码用 `proptest` 往返验证
- [x] **崩溃测试**：子进程循环"开库→随机事务提交→随机被强杀"，父进程检查重启后：已返回的提交全部存在，未提交的完全不出现。至少 2000 轮 0 失败
- [x] 页校验和能检测出被改坏的页

**参考**：CMU 15-445（Buffer Pool、WAL、ARIES 部分）；《Database Internals》第 3–4、11–13 章；SQLite WAL 文档；ARIES 论文（Mohan et al., 1992，先读思想，不必一次做全 undo + CLR）。

> 进阶替换项：把 v1 的"commit 时整页刷盘"逐步升级为 steal/no-force + undo + CLR 的 ARIES-lite，作为阶段 1 的追加练习，不影响后续阶段。

---

### 阶段 2：目录、图数据模型与持久化表（第 5–6 周）

**目标**：把阶段 0 的内存图换成真正落盘、带 schema 的节点表与边表。

**任务**

- [x] Catalog：系统表记录 node/rel table 的 schema、列类型、主键列、table_id；持久化在系统页中，随事务更新
- [x] 行编码：定长 + 变长字段的紧凑二进制格式（自己设计，写 ADR：为什么不是 MessagePack）
- [x] NodeId = (table_id, page_id, slot_id)，8–12 字节；EdgeId 同理
- [x] 节点表堆文件：插入、按 NodeId 取行、全表顺序扫描
- [x] 边表：边记录 `(src NodeId, dst NodeId, props...)` 存堆文件
- [x] **邻接存储 v1**：按 `(rel_table, src)` 组织的出边列表 + 按 `(rel_table, dst)` 的入边列表；先做简单实现（每节点邻接页链或排序数组页），支持按方向取邻居
- [x] 主键约束检查（唯一索引可先用排序检查或简单哈希）

**交付物**：`CREATE NODE/REL TABLE`、`CREATE` 写入、`MATCH (n:T)` 全表扫、`MATCH (a)-[r:R]->(b)` 单跳扩展跑通，重启后数据仍在。

**验收**

- [x] 插入 100 万节点 + 500 万边，重启后可正确点数
- [x] 单跳扩展在 500 万边上不退化到 O(N) 全表扫（用计数器/日志证明只读了邻接结构）
- [x] 写满后的 checkpoint + 重启测试通过（重负载验收测试 `tests/scale.rs`，结果见 `docs/progress.md`）

**参考**：Kùzu VLDB 论文（列存 + CSR 邻接 + 因子化执行，先看架构图）；Dgraph 的 posting list 设计文档；《Database Internals》B-Tree 章节（为索引做准备）。

---

### 阶段 3：Cypher 前端（第 7–8 周）

**目标**：手写词法 + 递归下降 + Pratt 表达式解析，产出带 span 的 AST 和像样的错误信息。

**任务**

- [ ] Lexer：关键字（大小写不敏感）、标识符、数字、字符串（单/双引号与转义）、参数 `$name`、注释、所有运算符与标点；记录 byte span
- [ ] AST：`Query`、`Clause`（MATCH/WHERE/RETURN/WITH/CREATE/SET/DELETE/MERGE）、`Pattern`、`NodePattern`、`RelPattern`、`Expr`、`OrderItem` 等
- [ ] Parser：语句 → 子句序列；表达式用 Pratt 解析处理优先级（`OR < NOT < AND < 比较 < 加减 < 乘除 < 幂 < 一元 < 属性访问/函数调用`）
- [ ] 错误消息：行列号 + 下划线高亮的 snippet（参考 rustc 风格）
- [ ] 语法文档 `docs/grammar.md`，用 EBNF 写出支持的子集
- [ ] 脚本测试运行器：读 `.gql` 文件（`statement` 与 `----` 期望结果），`cargo test` 逐条比对

**交付物**：`nodessa-parser` 可解析 40+ 条覆盖所有子句的测试语句；`--explain-ast` 调试打印。

**验收**

- [ ] 解析测试集全部通过；错误用例给出精确位置
- [ ] `proptest`：随机合法 AST → pretty-print → 再解析，结构与语义不变

**参考**：openCypher 官方 grammar（`openCypher` CIP / grammars 仓库）；Crafting Interpreters 的 Pratt 章节；`sqlparser-rs` / `datafusion-sql` 的 AST 设计（只看结构，不照抄）。

---

### 阶段 4：语义分析与逻辑计划（第 9–10 周）

**目标**：让查询"想清楚再执行"——名字、类型、作用域全部在编译期解决。

**任务**

- [ ] Binder：变量作用域、节点/边变量绑定、标签解析（节点变量能否匹配类型）、属性存在性与类型检查、聚合合法性检查
- [ ] 逻辑计划代数：`Scan(node_table)`、`ScanRel`、`Filter`、`Project`、`Extend`（计算列）、`Expand`（沿边扩展，带方向/边类型）、`Join`、`Aggregate`、`Sort`、`Limit`、`Distinct`、`Create`、`Set`、`Delete`
- [ ] 模式匹配的翻译：`MATCH (a:Person)-[r:knows]->(b) WHERE ...` → `Scan(a) → Expand(r) → Filter → Project`
- [ ] 优化器 v1（基于规则）：常量折叠、谓词下推（过滤尽量靠近扫描）、投影裁剪、简单的索引选择
- [ ] `EXPLAIN` 与 `EXPLAIN ANALYZE`（显示计划树与每算子行数/耗时）

**交付物**：`EXPLAIN MATCH ...` 输出可读的计划树；未绑定的变量/未知标签/类型错误都有明确报错。

**验收**

- [ ] 对 15 条代表性查询手写期望计划并比对
- [ ] 非法查询测试集全部在绑定阶段被拒绝且消息准确

**参考**：Red Book（Readings in Database Systems）查询优化章节；Selinger 1979 "Access Path Selection"；CMU 15-445 查询计划与优化两讲。

---

### 阶段 5：执行引擎 v1（第 11–13 周）

**目标**：火山模型迭代器跑通所有查询子句。**这一阶段是里程碑：图数据库真正能用了。**

**任务**

- [ ] `Operator` trait：`next() -> Option<Row>`（或 `Result<Option<Row>>`）+ `EXPLAIN ANALYZE` 统计
- [ ] 算子：TableScan、IndexScan（先用邻接）、Filter、Project、Expand（出/入/双向）、HashJoin（或 IndexNestedLoopJoin）、Aggregate（HashAgg，含 count/sum/avg/min/max/collect）、Sort（外部归并排序可选）、Limit、Distinct
- [ ] 表达式求值器：字面量、列引用、属性访问、比较/逻辑/算术、`IS NULL`、`IN`、`STARTS WITH`、`CONTAINS`、`CASE`、函数调用
- [ ] 三值逻辑（NULL 语义）认真实现
- [ ] `WITH` 作为作用域边界（投影 + 重新绑定）
- [ ] 多跳模式：`(a)-[:knows]->(b)-[:knows]->(c)` 的展开与去重语义
- [ ] 结果集格式化（表格输出、列名、类型）

**交付物**：可执行约 30 条查询的集成测试集（结果与手写期望一致）。

**验收**

- [ ] 30 条查询测试全绿；空结果、NULL、重复边、双向边等边界用例正确
- [ ] **差分测试**：随机生成小图（50 节点 / 200 边）+ 随机只读查询，与 Python 暴力参考实现结果完全一致，至少 1000 组

**参考**：Graefe, "Volcano—An Extensible and Parallel Query Evaluation System"；CMU 15-445 查询执行两讲；Neo4j Cypher 手册（语义细节）。

---

### 阶段 6：DML 与事务（第 14–15 周）

**目标**：写入正确、事务 ACID、崩溃后写入不丢不错。

**任务**

- [ ] `CREATE`：节点/边插入，返回创建的元素（`RETURN` 新变量）
- [ ] `SET`：属性更新（更新索引/邻接需一致）；`REMOVE`
- [ ] `DELETE` / `DETACH DELETE`：先删边再删节点，或报错
- [ ] `MERGE` 基础版：匹配不到则创建（`ON CREATE SET` / `ON MATCH SET` 可选）
- [ ] 事务管理：`BEGIN` / `COMMIT` / `ROLLBACK`；单写多读的锁（库级写锁起步，逐步细化）
- [ ] 写路径接入 WAL：所有 DML 的修改先生成日志记录，提交时原子落盘
- [ ] 语句级原子性：一条 DML 失败，该语句的全部修改回滚
- [ ] 约束：主键唯一、边两端节点存在且类型匹配
- [ ] 自动提交模式 + 显式多语句事务

**交付物**：`docs/adr/0006-transactions.md`；DML 测试集；崩溃测试升级为"带写入的随机事务负载"。

**验收**

- [ ] 并发：1 写线程 + 2 读线程跑 60 秒无死锁、无脏读
- [ ] 崩溃测试 5000 轮：已提交事务全部在、未提交事务无痕
- [ ] `MERGE` 幂等：重复执行不会产生重复节点

**参考**：CMU 15-445 并发控制与恢复；《Database Internals》事务与恢复章节；PostgreSQL 文档中 MVCC 的章节（为进阶铺路）。

---

### 阶段 7：索引与优化器 v2（第 16–17 周）

**目标**：让查询不只"能跑"，还"跑得对路"。

**任务**

- [ ] 属性索引：B+Tree（或先做持久化哈希索引）支持等值查询与范围查询；`CREATE INDEX` 语法
- [ ] 索引维护：插入/更新/删除时同步；建索引对已有数据回填
- [ ] 优化器 v2：
  - 谓词下推 + 索引选择（等值/范围走 IndexScan，否则全表扫）
  - 连接顺序：贪心或基于简单代价的 join reorder（先小表驱动）
  - `Expand` 的方向/标签条件下推，避免无谓邻居读取
- [ ] `EXPLAIN ANALYZE` 完善，输出每个算子实际行数与耗时
- [ ] 统计信息（表行数、NDV 简单版），供代价估算用

**交付物**：在 500 万边数据集上，等值查询从全表扫降为索引查（日志或计时证明）；`EXPLAIN` 能看出选择。

**验收**

- [ ] 索引正确性：随机增删改后索引查询结果 == 全表扫过滤结果（差分测试 1000 组）
- [ ] 有/无索引的耗时对比记录在 `docs/benchmarks.md`
- [ ] 优化器规则单测：同一查询在加索引前后计划发生变化且结果一致

**参考**：CMU 15-445 Indexing 两讲；《Database Internals》B-Tree 实现细节；DuckDB 的索引/过滤下推博客。

---

### 阶段 8：变长路径与图算法（第 18–19 周）

**目标**：开始具备"图数据库味道"的高级查询。

**任务**

- [ ] 变长路径 `-[r:knows*1..3]->`：BFS/DFS 展开、去重、环检测、最大深度限制
- [ ] `shortestPath((a)-[:knows*]->(b))`（无权重 BFS）与加权最短路（Dijkstra 过程化）
- [ ] 内置过程：`CALL pagerank('Person', 'knows')`、`CALL wcc(...)`、`CALL bfs(...)`；结果写回临时关系或返回行
- [ ] `OPTIONAL MATCH`（左外语义）
- [ ] 路径值类型与 `nodes(path)` / `relationships(path)` / `length(path)`

**交付物**：在 LDBC SNB 子集或 SNAP 小图上运行算法的演示脚本。

**验收**

- [ ] 随机小图上与 NetworkX 对比：最短路长度、PageRank 排序（误差容忍）、WCC 划分完全一致
- [ ] 变长路径的边界：深度 0、自环、重复边、无路径返回 NULL 均正确
- [ ] 深路径查询可被超时/行数上限打断（避免无限展开）

**参考**：CozoDB 图算法实现；GRAIL / EmptyHeaded 等因子化执行论文（选读）；LDBC SNB 规范。

---

### 阶段 9：列存与向量化 v2（第 20–22 周，弹性阶段）

**目标**：对标现代图数据库（Kùzu）的核心架构，把"教学实现"升级为"现代实现"的一小块。

**任务**

- [ ] 节点表列存：按 node group 组织，每列一个 `ColumnChunk`，带 null 位图
- [ ] 边表 CSR：按 type + 方向构建压缩稀疏行邻接，支持增量维护（delta + 重建）
- [ ] 批量执行：`Batch = (selection vector, columns)`；算子改为 `next_batch()`；morsel-driven 并行（rayon 可选）
- [ ] 至少 3 个关键算子向量化：Filter、Project、Expand；与 v1 行式实现做性能对比
- [ ] 基准测试 `benches/`：数据加载吞吐、1/2/3 跳遍历延迟、点查 QPS、内存占用、库文件大小

**交付物**：`docs/benchmarks.md` 含 v1 行式 vs v2 列式对比表；架构图更新。

**验收**

- [ ] 所有阶段 5/6/7 的测试在 v2 上仍然全绿（两套引擎可切换，或 v1 退役）
- [ ] 2 跳遍历、全表聚合比 v1 明显更快（至少一项 ≥ 3×，记录环境与数据规模）
- [ ] 内存占用不超过数据文件大小的一个合理倍数（记录观察）

**参考**：Kùzu 两篇 VLDB 论文（columnar storage + CSR + factorized query processing）；DuckDB 向量化执行论文与博客；CMU 15-445 列存一讲。

> 如果进度落后：**直接砍掉本阶段**，把阶段 7/8 打磨好即可交付 v0.1。列存是锦上添花。

---

### 阶段 10：包装与发布 v0.1（第 23–24 周）

**目标**：成为一个别人能装上试用的小项目；给自己一个收尾。

- [ ] CLI：`nodessa`（REPL、`--file` 执行脚本、`--explain`、输出格式 csv/table）
- [ ] Python 绑定：PyO3 + maturin，`pip install` 后 `import nodessa` 可建库/查询
- [ ] 错误体系整理：所有用户可见错误都有建议性提示
- [ ] README：定位、支持的 Cypher 子集、限制、快速开始、架构图、基准结果
- [ ] 发布：crates.io（可选）、GitHub Release 二进制（Windows/Linux/macOS）
- [ ] 项目复盘：`docs/retro.md`（哪些设计后来后悔、如果重来怎么做）
- [ ] 从第 10 节扩展路线中挑选 1–2 条作为 v0.2 的起点（推荐：网络协议、MVCC 快照读、或向量索引）

**验收**：一个没看过代码的人按 README 能在 5 分钟内跑通示例；CI 跑 fmt + clippy + test + 崩溃测试（短版）。

---

## 3. 时间线总览

| 周 | 阶段 | 核心里程碑 |
|---|---|---|
| 1 | 0 | 竖切跑通：内存版 CREATE + MATCH |
| 2–4 | 1 | 页式存储 + Buffer Pool + WAL + 崩溃恢复 |
| 5–6 | 2 | 节点表/边表/邻接持久化，单跳扩展 |
| 7–8 | 3 | Cypher 子集解析器 + 错误提示 |
| 9–10 | 4 | Binder + 逻辑计划 + EXPLAIN |
| 11–13 | 5 | 迭代器执行引擎，30 条查询 + 差分测试 |
| 14–15 | 6 | DML + ACID 事务 + 崩溃测试 5000 轮 |
| 16–17 | 7 | B+Tree 索引 + 谓词下推/索引选择 |
| 18–19 | 8 | 变长路径、最短路、PageRank/WCC |
| 20–22 | 9（可选） | 列存 CSR + 向量化执行 + 基准 |
| 23–24 | 10 | CLI、Python 绑定、v0.1 发布 |

**里程碑节点（建议打 tag）**
- `v0.0.1`（第 1 周末）：walking skeleton
- `v0.0.2`（第 4 周末）：crash-safe storage
- `v0.0.3`（第 13 周末）：query engine works
- `v0.0.4`（第 15 周末）：ACID DML
- `v0.0.5`（第 19 周末）：paths & algorithms
- `v0.1.0`（第 24 周末）：public release

---

## 4. 每阶段的通用工作流（Definition of Done）

一个阶段只有同时满足以下条件才算完成：

1. `cargo fmt --check`、`cargo clippy -- -D warnings`、`cargo test` 全绿
2. 该阶段所有验收条目逐条打勾，结果记录在 `docs/progress.md`
3. 新增了至少 1 篇 ADR 或在现有 ADR 里补充取舍
4. 通过 CLI 可演示本阶段能力（命令粘贴进 `docs/progress.md`）
5. 崩溃/并发/差分类测试按阶段要求跑过，失败日志保留在 `docs/failures/`

**ADR 模板**（`docs/adr/NNNN-title.md`）：背景 / 备选方案 / 决定 / 后果 / 何时重新评估。

---

## 5. 测试策略（贯穿全程）

| 类型 | 工具/方式 | 覆盖 |
|---|---|---|
| 单元测试 | `cargo test` 内联测试 | 页编解码、记录编解码、表达式、单个算子 |
| 属性测试 | `proptest` | 编解码往返、AST pretty-print 往返、随机页操作 |
| 脚本测试 | 自写 `.gql` 运行器 | 每条语法/语义规则至少 1 条语句，期望结果逐字比对 |
| 差分测试 | Python/NetworkX 参考实现 | 随机图 + 随机查询，结果逐行一致 |
| 崩溃测试 | 子进程 + 随机强杀循环 | 阶段 1 起 2000 轮，阶段 6 起 5000 轮 |
| 并发测试 | 多线程读写 + `loom`（可选） | 阶段 6，60 秒无死锁无脏读 |
| 性能回归 | `criterion` + 基准脚本 | 阶段 7 起，写入 `docs/benchmarks.md` |

**数据集**：自造小图（1000 节点）→ LDBC SNB SF0.1（约 300 万节点/1700 万边，后期）→ SNAP 小图（soc-LiveJournal 子集、email-Enron）。
**基线对比（可选）**：SQLite 递归 CTE、LadybugDB、KyuGraph；只用于给自己定位，不做营销式结论。

---

## 6. 常见坑与对策

| 坑 | 对策 |
|---|---|
| 范围蔓延（想一次做全 Cypher / 加向量） | 扩展方向写进 `docs/backlog.md` 路线图，但每个阶段只做本计划列出的功能；新想法先记 backlog，不在 v0.1 动手 |
| 提前优化：先纠结列存/并行/JIT | 先做行式 + 迭代器，阶段 9 才动列存；JIT 属于扩展期，且必须先有基准证明热点；每阶段结束都有可运行产物 |
| 存储格式反复推翻重写 | 第一阶段冻结页格式并写 ADR；之后用版本号 + 迁移或直接声明不兼容（0.x 允许） |
| 跳过崩溃测试 | 当成必修课，脚本化，CI 里跑短版 |
| 照着某开源项目抄架构 | 只读论文与文档，接口自己定；卡住时读 Cozo/Kùzu 源码作为参考而非模板 |
| 单周任务过大导致放弃 | 每周日晚上花 10 分钟更新 `docs/progress.md`，把未完项拆到下周 |
| 只看不写 | 每个阶段必须产出可演示的 CLI 能力，"读完"不算完成 |

---

## 7. 学习资源清单

**系统课（配合阶段 1–7）**
- CMU 15-445/645 Database Systems（Andy Pavlo）视频 + 作业：存储、索引、并发、恢复、查询处理、优化全覆盖，和本计划几乎一一对应
- 《Database Internals》Alex Petrov：存储引擎与分布式系统
- 《Readings in Database Systems》（Red Book，第 5 版在线版）：查询优化与执行经典论文导读

**论文**
- Graefe, *Volcano: An Extensible and Parallel Query Evaluation System* (1993)
- Selinger et al., *Access Path Selection in a Relational Database Management System* (1979)
- Mohan et al., *ARIES: A Transaction Recovery Method...* (1992)
- Feng et al., *Kùzu: A Unified Graph Database Management System* / Kùzu 相关 VLDB 论文（列存、CSR、因子化执行）
- Raasveldt & Mühleisen, *DuckDB: an Embeddable Analytical Database* (2019)

**开源参考（按需查阅，不要通读）**
- 存储/WAL：SQLite WAL 文档、`redb`、`sled`、Badger（Go）
- 查询前端：`sqlparser-rs`、CockroachDB / DuckDB 的 parser 结构
- 执行：DuckDB 向量化算子、Cozo 的查询编译
- 图存储：Kùzu/LadybugDB、Dgraph posting list 文档
- 规范：openCypher grammar、ISO GQL 概览、LDBC SNB

**建议的固定节奏（每周 10–15 小时）**
- 周一/周三晚上各 1.5 小时：读资料 + 设计
- 周六 3–4 小时：写核心代码
- 周日 2–3 小时：测试、补文档、更新进度、拆下周任务

---

## 8. 最终交付物清单

- [ ] `nodessa` Rust workspace（8 个左右 crate，约 8k–15k 行有效代码）
- [ ] 可执行文件 `nodessa`：REPL + 脚本执行 + `EXPLAIN ANALYZE`
- [ ] Python 包 `nodessa`（PyO3）
- [ ] 文档：README、`docs/grammar.md`、10+ 篇 ADR、`docs/progress.md`、`docs/benchmarks.md`、`docs/retro.md`、`docs/backlog.md`（含第 10 节扩展路线）
- [ ] 测试：单元 + 属性 + 脚本 + 差分 + 崩溃 + 并发，CI 全绿
- [ ] 基准数据：行式 v1 与列式 v2 的对比，以及一次与参考实现的对照
- [ ] tag `v0.1.0` 与 GitHub Release

---

## 9. 开工第一天的具体命令

```powershell
# 在 D:\work\database 下
git init
cargo new --lib crates/nodessa-types
cargo new --lib crates/nodessa-parser
cargo new --lib crates/nodessa-executor
cargo new --bin crates/nodessa-cli
# 根 Cargo.toml 写 [workspace] members = ["crates/*"]
cargo run -p nodessa-cli
```

第一天结束前要有的东西：`Value` 枚举、一条 `CREATE (n:Person {name:'Alice', age:30})` 被解析、存进 `Vec`、再用 `MATCH (n:Person) RETURN n.name` 打印出来。

---

## 10. 扩展方向路线图（v0.2+，v0.1 只留接缝、不实现）

v0.1 发布后，按下面顺序挑方向逐条推进。**每次只启动一条**，先写 ADR，完成后 v0.1 的全部测试仍须全绿。
顺序原则：先做成本低、能放大现有能力的（协议、事务增强），再做需要新子系统的（向量、分布式），最后做优化型技术（JIT、GPU）。

### 10.1 网络协议与多租户（建议第一个做）

- **做什么**：新增 `nodessa-server` crate，把 `Session` API 暴露为 Bolt 5.x（复用 Neo4j 驱动生态）和/或
  pgwire / HTTP JSON；加认证、权限、租户隔离、连接级超时与取消。
- **前置**：第 1 节的 `Session` 入口已稳定，错误类型可映射为协议错误码。
- **任务**：协议编解码 → 会话与连接管理 → 认证/授权 → 并发连接与背压 → 协议级集成测试。
- **验收**：官方 Neo4j 驱动（或 psql）能连上并跑通阶段 5–8 的查询测试集；100 并发连接压测稳定。
- **参考**：HydraDB 的 Bolt/HTTP 边界与"单语句事务"取舍；Neo4j Bolt 协议文档。

### 10.2 事务增强：MVCC 快照读

- **做什么**：在 `ReadView` 基础上引入版本链或 undo，实现快照隔离，可选 SSI；为只读副本和分布式一致性读打底。
- **任务**：事务 ID 与提交时间戳、可见性判断、版本回收（GC）、写写冲突检测；升级崩溃测试覆盖并发事务。
- **验收**：快照隔离下读写并发无脏读/不可重复读；崩溃测试仍通过；提供隔离级别开关。

### 10.3 完整 Cypher / GQL 与可编程性

- **做什么**：补齐子查询、`EXISTS`、`UNION`、`UNWIND`、`CALL` 子查询、`shortestPath` 变体；
  自定义函数/存储过程注册、触发器、视图；可选 ISO GQL 语法 facade。
- **任务**：扩充 AST 与 Binder；实现相关子查询与去相关；接入 openCypher TCK 做子集跑分。
- **验收**：TCK 目标子集通过率记录在 `docs/`；每新增语法都有脚本测试与差分测试。

### 10.4 多模型与向量 / 全文检索

- **做什么**：新增 `nodessa-vector` crate：`Vector(f32[dim])` 类型、HNSW 索引、`VectorSearch` 逻辑/物理算子；
  全文索引（倒排 + BM25）；文档用 `Json`/`Map` 类型；Planner 支持"向量召回 + 图扩展"混合查询。
- **任务**：索引 trait 扩展（近似最近邻能力）；HNSW 构建与增量维护；混合查询的代价与召回测试。
- **验收**：HNSW 在标准数据集上 recall@10 达标并记录构建/查询耗时；混合查询结果可复现；
  向量索引不影响 v0.1 全部回归测试。
- **参考**：HelixDB、LadybugDB/Kùzu 的向量索引；Cozo/mnestic 的 HNSW。

### 10.5 分布式与对象存储

- **做什么**：先把 `Storage` trait 抽干净，再做单写多读复制（日志复制到副本、副本快照读）；
  然后按表/点分片；共识选主（Raft）放最后。可选：对象存储后端（S3 兼容）。
- **研究点**：对象存储上的写者租约与防脑裂（CAS + writer epoch 思路）、不可变索引代 + WAL 尾部叠加、
  快照一致性读。HydraDB 的 `architecture.md` 是很好的对照材料（注意它是 ELv2，只读思路）。
- **验收**：3 节点混沌测试（杀节点、断网、重复写）通过；单节点宕机不丢已提交写；
  对象存储后端跑通同一套测试集。

### 10.6 JIT 与执行加速

- **做什么**：先有基准，确认表达式求值、过滤、投影是热点；再新增 `nodessa-jit` crate，用 Cranelift
  编译热点表达式或部分算子，保留解释执行作为后备与对照。
- **验收**：至少一类查询有可量化提速；开关切换结果一致；编译开销计入端到端数据。
- **参考**：KyuGraph 的 Cranelift JIT 用法；DuckDB 表达式编译。

### 10.7 更远的方向

- **GPU / 稀疏矩阵执行**：图算法批处理（PageRank、WCC、多源最短路）可尝试 GraphBLAS 式稀疏线性代数，
  参考 HydraDB 的 SuiteSparse 用法。
- **异步运行时**：只在外围 IO/网络层引入，不污染核心存储与执行路径。
- **GUI 与可视化**：建立在稳定的结果集与元数据接口之上。

### 10.8 每启动一条扩展方向的固定动作

1. 写 ADR：目标、对现有接口的影响、是否要改逻辑计划/存储格式、回滚方案。
2. 确认不破坏第 1 节"扩展接缝"的约定（不把扩展逻辑反向塞进核心 crate）。
3. 先补测试（脚本/差分/混沌按需），再实现。
4. 完成后更新 `docs/backlog.md`、`docs/progress.md`、`docs/benchmarks.md` 与本计划第 10 节的状态。
