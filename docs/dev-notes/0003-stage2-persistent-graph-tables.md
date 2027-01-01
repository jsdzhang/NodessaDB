# 0003 阶段 2：Catalog、行编码与持久化图数据表

- 阶段：2
- 日期：2027-01-01
- 状态：完成
- 相关代码：`crates/nodessa-storage`、`crates/nodessa-types`、`crates/nodessa-parser`、`crates/nodessa-executor`、`crates/nodessa-cli`
- 相关决策：[ADR 0005：模式驱动的定长 + 变长行编码](../adr/0005-row-encoding.md)

## 1. 背景与目标

阶段 0 的 `Session` 使用私有 `MemoryGraph`，数据只存在内存且没有 schema；阶段 1 的
`nodessa-storage` 实现了页、Buffer Pool、WAL、恢复与 checkpoint，但只提供了验证用的线性 KV
门面。阶段 2 的目标是把内存图替换成真正落盘、带 schema 的节点表和关系表，让以下链路跑通并在
重启后保留数据：

```text
CREATE NODE TABLE / CREATE REL TABLE
        ↓ Catalog + 表头页 + 堆文件 + 邻接目录
CREATE 节点 / 边  →  持久化写入（事务 + WAL）
MATCH (n:T) 全表扫描  /  MATCH (a)-[r:R]->(b) 单跳扩展
        ↓
Session / CLI（--db 持久化数据库文件）
```

本阶段还要完成：`NodeId`/`EdgeId = (table_id, page_id, slot_id)` 的物理含义与紧凑磁盘编码、
行编码（定长 + 变长，写 ADR 说明为什么不是 MessagePack）、主键唯一性检查、邻接存储 v1
（按 `(rel_table, src)` 的出边列表 + 按 `(rel_table, dst)` 的入边列表）、checkpoint 后重启
验证，以及 1M 节点 + 5M 边规模的验收测试。

## 2. 完成的功能

### 2.1 存储层新增模块

- `crates/nodessa-storage/src/row.rs`：模式驱动的行编码与主键键编码
  - 行布局：null bitmap → 非空定长字段（BOOL 1、INT64/FLOAT64 8 字节 LE）→ 非空变长字段
    （varint 长度 + UTF-8），解码严格校验边界/类型/尾部多余字节
  - `encode_key` 给主键值加类型标签；`NULL` 不能作为主键
  - `proptest` 覆盖任意 schema/值组合的编码解码往返
- `crates/nodessa-storage/src/graph.rs`：持久化图存储 `GraphStore`
  - **Catalog**：固定 page 1 作为 catalog 页链，每个表一条 schema 记录（表类型、表名、列名/
    类型、主键列、关系端点表、表头页号）；表头页记录堆文件首页/尾页与关系表邻接目录首页
  - **堆文件**：每个表一条 slotted 页链；节点记录是行字节，关系记录是 `src NodeId (10B) +
    dst NodeId (10B) + 行字节`；插入走尾部页，满页后分配新页并链接
  - **主键唯一性**：每个带主键的节点表维护内存哈希索引 `HashMap<encoded_key, NodeId>`，
    启动时扫描堆文件重建；插入时先查重，重复返回错误；`abort` 用 pending 列表回滚索引
  - **邻接存储 v1**：每个关系表分配出边/入边两个哈希目录（各 17 个 Directory 页，
    16,384 个桶）；每个桶挂一条 slotted 页链，页内记录
    `key 本地 id (6B) + edge 本地 id (6B) + neighbor 本地 id (6B)`；插入使用头插页
    （头页满则分配新页并更新目录项）；`neighbors(rel, direction, node_id)` 通过目录直接定位
    桶并只读邻接页，不扫描关系堆
  - **统计计数器** `StoreStats`：`heap_page_reads`、`adjacency_page_reads`、
    `adjacency_entries_read`、`edge_heap_rows_scanned`，用于证明单跳扩展只读邻接结构
  - **事务与 checkpoint**：`begin/commit/abort/checkpoint`；写事务 no-steal（未提交页不能
    淘汰），提交时对新建页写全页镜像、对已存在改动页写紧凑字节补丁，然后 Commit 记录 fsync；
    启动时重放已提交事务的镜像/补丁，忽略未提交事务；checkpoint 顺序仍为刷脏页 → checkpoint
    记录 → 更新 meta → 截断 WAL
  - `GraphStore::open_with_capacity` 可配置 Buffer Pool 大小（默认 512 帧；重负载测试可开更大）
- 新增页面类型 `PageType::Directory`：页体为 `u32` 数组（每页 1018 项），用于邻接哈希目录
- 页面 `append_record_unsealed` 快速路径：heap/邻接/catalog 页只追加不删除，O(1) 计算页尾偏移，
  避免每次插入扫描 slot 目录与无谓 compaction；提交时统一 seal 校验和
- `NodeId::to_bytes/from_bytes`、`EdgeId::to_bytes/from_bytes`：固定 10 字节磁盘编码

### 2.2 查询语言与执行器

- Parser / AST 扩展（`nodessa-parser`）：
  - Lexer 新增 `[ ] - < >` token
  - `CREATE NODE TABLE Name (col TYPE, ..., PRIMARY KEY (col))`
  - `CREATE REL TABLE Name (FROM Src TO Dst, col TYPE, ...)`（允许零属性关系表）
  - 列类型别名：`BOOL/BOOLEAN`、`INT64/INT/INTEGER`、`FLOAT64/FLOAT/DOUBLE`、
    `STRING/VARCHAR/TEXT`
  - `CREATE (a:L {..})-[r:R {..}]->(b:L {..})` 关系创建
  - `MATCH (a:L)-[r:R]->(b:L)` / `MATCH (a:L)<-[r:R]-(b:L)` 单跳路径模式
  - 节点模式属性映射可省略 `{}`；节点类型/路径错误仍带 span
- Executor（`nodessa-executor`）：
  - `Session` 改为持有 `RefCell<GraphStore>`，移除 `MemoryGraph`
  - `Session::new()` 创建临时数据库文件（退出/释放时删除），`Session::open(path)` 打开持久化
    数据库；`Session::checkpoint()` 暴露检查点
  - DDL 建表、节点/边创建都通过单个事务：出错 `abort`，成功 `commit`
  - 兼容阶段 0 写法：未显式建表时按属性首次出现推断 schema 自动建表（无主键）；显式建表时
    严格检查列存在与类型
  - `MATCH` 节点查询：扫表堆，按 schema 列号取属性（缺失属性返回 `NULL`，未知标签返回空结果）
  - `MATCH` 路径查询：根据关系表 schema 确定左/右节点表，按箭头方向用邻接 `neighbors` 展开；
    返回项可来自左节点、右节点（必要时按 NodeId 点查）与关系记录（必要时按 EdgeId 点查）
  - `ExecutionResult` 新增 `CreatedEdge`、`TableCreated`；`ExecError` 新增 `Storage(String)`
- CLI（`nodessa-cli`）：
  - 新 `--db <PATH>` 选项用于持久化 REPL/脚本；不带 `--db` 仍用临时数据库
  - 支持 `nodessa [--db <PATH>] <FILE>` 脚本模式，退出/结束时 checkpoint
  - 输出 `Created node table ...`、`Created rel table ...`、`Created 1 edge ...`
  - 帮助文本更新为阶段 2 支持的语法和列类型

## 3. 实现过程

1. **先定标识与行格式**：在 `nodessa-types` 增加 NodeId/EdgeId 10 字节编码；实现
   `row.rs` 的 `ColumnSchema`、行编码/解码与主键键编码，补 `proptest` 往返测试与错误边界测试。
2. **扩展页设施**：`Page` 增加 `Directory` 页类型、目录项读写、原始字节补丁 `apply_patch`、
   追加式记录插入 `append_record_unsealed`；为 GraphStore 的页日志与快速追加做准备。
3. **实现 GraphStore**：
   - 先实现 Catalog 页链、表头页、堆文件插入/扫描/按 id 点查与主键哈希索引，验证重启可恢复
   - 再实现邻接哈希目录 + 桶链 + 入/出方向插入与查询，并加统计计数器测试
   - WAL 采用页镜像（新页）与字节补丁（已有页）：提交时对每个 dirty 页设置 LSN 并 seal，
     与事务开始时的旧页镜像做 diff；恢复时应用 patch/image 后重新校验页校验和
4. **扩展语法与执行器**：修改 lexer/parser/AST，增加 DDL、边创建和路径 MATCH 测试；重写
   Session 使用 GraphStore 并保持阶段 0 行为测试（缺失属性返回 NULL、重复属性拒绝、只读
   `query` 拒绝写语句等）。为兼容旧写法增加自动建表规则。
5. **CLI**：加 `--db` 参数与新的结果打印，补跨进程持久化 CLI 测试。
6. **规模与性能**：
   - 增加默认 `scale_smoke`（小规模）与 `#[ignore]` 的
     `stage2_acceptance_1m_nodes_5m_edges` 大测试（1M 节点 + 5M 边、重启计数、checkpoint、
     邻接统计证明）
   - 修复了默认 Buffer Pool 过小导致一个关系表创建（17×2 个目录页）就 `BufferPoolExhausted`
     的问题：图数据库默认池改为 512 帧，并支持 `open_with_capacity`
   - 优化热路径：`snapshot_existing` 只在页第一次被当前事务修改时克隆；heap/邻接/catalog 用
     O(1) 追加插入替代带 slot 扫描的通用插入；`create_node/create_edge/get_node/get_edge`
     避免每条记录克隆整个 `TableSchema`；提交编码补丁时不复制当前整页

实现中值得记录的坑：

- 邻接固定桶数的权衡：桶多（16,384）查找链短但小数据量时为每个非空桶各分配一页，
  小规模 smoke 会产生大量页；桶少则 5M 边时单桶页链变长、单跳扩展读放大。当前阶段先固定
  16,384 桶换取可预测的 O(1) 平均查找，后续规模测试如果显示小库空间浪费严重再引入动态
  桶数/多级目录。
- `proptest` 最初用 `Union` 组合按列不同的 `Value` 策略导致生成值与列类型不匹配，改为
  先生成 schema，再生成统一随机原料按列类型构造值。
- 持久化图数据库与阶段 1 的 KV 门面都复用 `Page`/`BufferPool`/`Wal`/`FileManager`，但 WAL
  Update payload 格式不同（KV 操作 vs 页镜像/补丁）；两者分别打开各自的文件格式，互不混用。

## 4. 技术优缺点与取舍

### 4.1 模式驱动行编码（详见 ADR 0005）

**优点**：紧凑（一列 INT64 行仅 9 字节）、无自描述 tag 开销、类型校验在写入侧完成、实现小。
**缺点**：单行离不开 schema、不支持 schema 演进/嵌套类型；`NaN`、浮点主键等边界需后续明确。

### 4.2 Catalog 页 + 表头页 + slotted 堆文件

**优点**：
- 单文件内即可看到完整 schema；Catalog 随事务/WAL 持久化，DDL 与数据一致
- 表头页记录首页/尾页，堆表只追加时插入 O(1)，全表扫描按页链顺序读，点查 `(page, slot)` O(1)
- 记录物理位置直接进入 `NodeId`/`EdgeId`，没有额外的间接映射

**缺点**：
- 只支持追加，尚未实现更新/删除（阶段 6 DML 需要记录移动/空闲页回收/墓碑）
- 单表一条页链，跨页范围扫描需要顺序遍历；没有按主键排序或二次索引
- 表头记录更新通过删除+重新插入 slot 0，频繁新增页时会有少量页内整理开销

### 4.3 内存主键哈希索引

**优点**：插入查重与按主键找 NodeId 为 O(1) 平均；实现简单，无需先做持久化 B-Tree；重启时
扫描堆重建，数据本身不需要存索引页。
**缺点**：索引不持久化，打开 1M 节点库需要扫描全堆重建（时间/内存随节点数增长）；进程崩溃
后未提交插入不会进索引（正确），但大表单进程内存占用高；阶段 7 应用持久化 B-Tree/唯一索引替代。

### 4.4 哈希桶邻接存储 v1

**优点**：
- 入边/出边目录分离，按 `(rel_table, direction, node_id)` 直接定位桶，邻居查询只读目录和
  邻接桶链，不碰关系堆；统计计数器可直接验证 `edge_heap_rows_scanned == 0`
- 邻接项只存 6 字节本地 page/slot id（表类型由关系 schema 决定），每条边每方向 18 字节，
  比完整 NodeId/EdgeId 更省空间
- 头插页使插入 O(1)，不需要遍历桶链尾

**缺点**：
- 每个关系表固定 34 个目录页（约 136 KB），表很多或小图时空间浪费明显
- 桶数固定：5M 边时平均每桶约 2 页，单跳全表扩展会访问大量随机桶页；更大规模需要动态
  桶/更密集组织或 CSR/列存
- 邻接项与关系堆是两份数据，写放大（每条边写堆页 + 出边页 + 入边页），尚无删除/更新
  时的邻接清理
- 固定页目录直接用 `dir_first + bucket / 1018`，依赖目录页连续分配；若未来分配器有空洞
  需要改成显式目录链

### 4.5 页镜像 + 补丁 WAL

**优点**：
- 复用阶段 1 WAL 帧/CRC/提交点语义，恢复无需重放业务逻辑，直接把页镜像/补丁套回即可
- 新页只写一次全页镜像，已有页只写 diff（通常几十到几百字节），比每事务整库刷页小得多
- 恢复时对每个补丁后的页重新校验 checksum，能发现 WAL 数据或补丁应用错误
- no-steal 保证未提交页不落盘，因此仍不需要 undo

**缺点**：
- 提交需要遍历/克隆/比较所有 dirty 页（快照克隆、seal 校验和、diff 扫描），事务越小、
  随机页越分散，写放大和 CPU 开销越高；重负载下 Release 构建仍需数分钟
- 单事务不能弄脏超过 Buffer Pool 容量的页（no-steal 限制）；大事务/长时间批量写入需要
  手动分批提交与 checkpoint
- 页镜像/补丁记录是物理层格式，与新页分配 id 绑定；未来做逻辑/生理 redo 时需要重构
- 与阶段 1 的 KV WAL 格式不同，两套 store 不能互相打开同一个文件（0.x 允许不兼容）

### 4.6 自动建表兼容层

**优点**：阶段 0 的 `CREATE (n:Person {..})`、CLI 示例和测试不需要先写 DDL 就能继续工作；
学习和演示门槛低。
**缺点**：同一标签首次创建时按属性推断类型，后续列集合/类型不能扩展；未显式声明主键；
自动 schema 与显式 DDL 并存增加语义分支，阶段 3/4 Binder 成熟后应把自动建表限制到显式
兼容模式或移除。

## 5. 同类数据库的其它可选方案及优缺点

### 5.1 行/记录编码

| 方案 | 代表系统/库 | 优点 | 缺点 |
|---|---|---|---|
| 模式驱动定长+变长紧凑编码（本项目） | 许多自研行存引擎、Kùzu 的列/行页编码思路 | 空间省、按 schema 直接定位、类型校验清晰、无外部依赖 | 不自描述；schema 演进要迁移；嵌套类型要扩展 |
| MessagePack / CBOR | 嵌入式 KV、日志、跨语言 RPC 常见 | 自描述、schema-less 灵活、生态成熟、跨语言 | 每值 tag 开销；字段名/顺序重复或需约定；解码动态类型慢 |
| Protocol Buffers / FlatBuffers | gRPC/游戏/跨语言对象 | IDL、向后兼容、FlatBuffers 零拷贝 | 需生成代码/运行时；小行有 tag/对齐开销；学习存储布局价值低 |
| JSON/JSONB | PostgreSQL JSONB、文档数据库 | 可读、灵活 | 空间大、解析慢、类型/精度弱 |
| 列存编码/Arrow | DuckDB、Kùzu 列存、分析引擎 | 扫描/压缩/向量化性能强 | 行级写/点查/更新复杂；需要批次与列元数据；阶段 9 才规划 |

阶段 2 选择紧凑行编码并在 ADR 0005 中记录了理由；阶段 9 若做列存，可保持同一套 `Value`
语义另设列页格式。

### 5.2 邻接存储

| 方案 | 代表系统 | 优点 | 缺点 |
|---|---|---|---|
| 哈希桶链表（本项目 v1） | 简单图存储/教学实现 | 插入 O(1)、按节点直接查桶、实现短；入/出方向分离 | 固定目录和桶开销；桶链随机读；删除维护复杂 |
| 每节点邻接页链（节点记录带 head 指针） | 早期图数据库/邻接表文件实现 | 每节点独立链，遍历局部性好；无哈希目录 | 每节点至少一页或需要在节点/目录页存 head；节点多时页浪费或需压缩 |
| 排序数组页 / B-Tree 邻接索引 | Kùzu 邻接存储、传统图数据库 | 按节点有序，范围/方向扫描顺序好；可压缩 | 插入/分裂维护复杂；需要页目录和事务并发控制 |
| 列存 CSR / 压缩邻接 | Kùzu、GraphBLAS、分析型图系统 | 全图扫描极快、压缩率高、缓存局部性好 | 批量构建后难以增量更新；不适合 OLTP 写；阶段 9 可选 |
| 边表 + 通用属性索引（按 src/dst 建 B-Tree） | 关系数据库图模拟 | 复用现有 B-Tree/事务，一致性简单 | 每边两份索引写放大；遍历需索引查表；不如专用邻接紧凑 |

当前 v1 选哈希桶，是因为阶段 2 要先证明“按方向取邻居不扫边表”，同时实现量可控；后面阶段
7 的 B-Tree 和阶段 9 的 CSR 可作为更成熟替代。

### 5.3 持久化 Catalog 与主键检查

| 方案 | 优点 | 缺点 |
|---|---|---|
| 系统页/页链存 schema 记录 + 内存哈希重建主键（本项目） | Catalog 与用户数据同一文件/WAL；主键查重 O(1) 且实现短 | 重启重建 O(N)；内存随表增长；无持久化唯一索引 |
| Catalog 作为普通系统表（多页堆/B-Tree） | 统一存储抽象、可查询系统表、可扩展大 schema | 需要自举（catalog 自己要存位置）和更完整的表管理；实现更重 |
| 独立 schema 文件 + 启动加载 | 简单、可读、易工具化 | 与事务/WAL 原子性难保证；DDL 崩溃一致性另做；不符合单文件目标 |
| 排序检查/全表扫描主键 | 不需要索引结构，绝对正确 | 每次插入 O(N) 或至少 O(N log N) 扫描，1M/5M 不可接受 |

### 5.4 事务恢复与大批量写入

| 方案 | 优点 | 缺点 |
|---|---|---|
| 页镜像+补丁 WAL + no-steal 分批提交（本项目） | 恢复直接套页、实现短、复用阶段 1 WAL；小/中事务稳定 | 提交 CPU/写放大随 dirty 页数增长；大事务受 pool 限制；物理日志耦合页布局 |
| 逻辑 WAL（记录级 redo/undo）+ ARIES | 日志小、可支持大事务/steal/并发；成熟的恢复理论 | undo/CLR/事务表/脏页表/并发控制复杂；阶段 6 才计划 |
| 批量导入专用路径（旁路事务/排序构建 CSR） | 1M/5M 级别加载极快、空间紧凑 | 绕过 ACID/WAL 要单独设计崩溃标记和增量合并；属于后续优化/扩展 |
| Copy-on-Write 树/文件（LMDB/redb） | 提交原子切换、快照读简单 | 写放大与回收复杂，需要树结构；与当前页+WAL 路线不同 |

## 6. 测试与验证

实际执行并通过：

```text
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

新增与更新测试（测试数量以 `docs/progress.md` 记录为准）：

- `nodessa-types`：NodeId/EdgeId 10 字节编码往返
- `nodessa-storage` 单元测试：行编码/解码 `proptest`（任意列类型、NULL、varint 字符串）、
  类型不匹配/截断/尾随字节错误、空行、主键类型标签
- `tests/graph.rs`：Catalog + 节点/边 + 邻接跨重启；主键重复与 abort 回滚（数据、目录、表）；
  无 checkpoint 重启恢复；未提交事务忽略；多页堆 + checkpoint + 重启计数与主键查找；
  邻接查询统计证明不扫边表；端点表/类型/缺失节点校验
- `tests/scale.rs`：
  - `scale_smoke`：小规模节点+边加载、重启计数、全量邻接扩展（`edge_heap_rows_scanned == 0`）
  - `stage2_acceptance_1m_nodes_5m_edges`（`#[ignore]` 重负载）：1M 节点 + 5M 边、分批事务 +
    周期性 checkpoint、重启后计数、单节点与全量单跳扩展只读邻接结构、最终 checkpoint 再重启；
    实测结果与耗时记录在 `docs/progress.md`
- `nodessa-parser`：DDL 节点/关系表、关系创建、路径 MATCH（出/入方向）、未知列类型/缺失
  FROM TO 错误
- `nodessa-executor`：原有阶段 0 行为保持；新增 DDL/边创建/跨 `Session::open` 重启、
  路径出/入方向、主键重复拒绝、自动建表兼容
- `nodessa-cli`：阶段 0 REPL/脚本行为（NodeId 期望更新为物理 id）、`--db` 跨进程持久化测试

验证结果（2026-01-01，开发机）：

- `cargo test --workspace`：76 个测试通过，1 个重负载测试 ignored
- `cargo test --release -p nodessa-storage --test scale -- --ignored --nocapture`：
  `stage2_acceptance_1m_nodes_5m_edges` 通过，总耗时约 358 秒；1,000,000 节点 + 5,000,000 边
  重启后计数正确，最终 checkpoint 后再次重启计数正确；单节点与全量单跳扩展得到 5,000,000 条
  邻居记录，`edge_heap_rows_scanned == 0`，`adjacency_page_reads = 3,060,326`
- 默认 smoke 测试 debug 构建约 1.3 秒；2000 轮存储崩溃测试仍通过（本次约 99 秒）

## 7. 已知限制与后续工作

- **无更新/删除**：堆文件与邻接都是 append-only；阶段 6 DML 需要 `SET`/`DELETE`、空闲页回收、
  邻接项删除、过期引用与事务并发控制
- **无持久化主键索引**：重启全表扫描重建哈希；后续阶段 7 用 B-Tree 属性索引替代
- **邻接哈希固定桶/固定 34 目录页**：小库空间浪费、超大库桶链变长；后续考虑动态桶/多级目录/
  B-Tree/CSR；且邻接项按方向各存一份，存在写放大
- **事务/恢复 v1 限制**：no-steal + 页镜像/补丁 WAL，单事务 dirty 页不能超过 pool；大事务
  需要分批；提交时 seal/diff 全 dirty 页开销大；没有 ARIES undo/CLR
- **查询语言仍是阶段 2 最小子集**：路径只支持单跳、无 `WHERE`/`LIMIT`/`COUNT`/多跳；返回项
  只支持 `var.prop`；路径语义要求返回右侧属性时才点查右节点；没有关系多重性/变量重复检查等
- **自动建表兼容层**：推断 schema 不可演进，阶段 3/4 Binder 成熟后收敛
- **CLI**：行式脚本仍不支持多行语句/行尾注释；`--db` 每次退出 checkpoint；无导出/导入命令
- **性能验收**：重负载 1M/5M 测试在 release 下约 6 分钟通过，加边过程约占 277 秒，主要耗时在
  no-steal 页快照/seal/补丁 WAL 与每批并发脏页比较多；全量单跳扩展扫描了 3.06M 个邻接页、
  3.1 亿条桶内邻接项，仍未访问关系堆（`edge_heap_rows_scanned == 0`）。默认 `cargo test` 只跑
  smoke 与小规模测试，重负载测试用
  `cargo test --release -p nodessa-storage --test scale -- --ignored`

## 8. 参考资料

- 项目计划：[`PLAN.md`](../../PLAN.md) 阶段 2、第 4 节、第 5 节
- 行编码决策：[ADR 0005](../adr/0005-row-encoding.md)
- 存储设计与 WAL/恢复：[ADR 0004](../adr/0004-wal-and-recovery.md)
- 阶段 1 开发笔记：[0002-stage1-storage-engine.md](0002-stage1-storage-engine.md)
- Alex Petrov, *Database Internals*：行存页布局、堆文件、邻接/索引章节
- Kùzu 论文与文档关于节点/关系表、邻接存储与列存演进的介绍
- openCypher / ISO GQL 参考语法（节点/关系模式与 `CREATE`/`MATCH` 语义）
