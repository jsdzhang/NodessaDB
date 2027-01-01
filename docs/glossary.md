# NodessaDB 专有名词解释表

本文档解释 NodessaDB 开发计划、源码和文档中出现的专业术语。解释以本项目当前阶段（阶段 0–1）
的实现为主，同时覆盖后续阶段会遇到的常见数据库/图数据库概念。

> 说明：表中的“本项目”指 `NodessaDB`；带“阶段 2/3/6…”的条目目前尚未实现或只存在于
> [`PLAN.md`](../PLAN.md) 规划中。

## 1. 存储与页面

| 术语 | 英文 / 全称 | 解释 | 在本项目中 |
|---|---|---|---|
| 页 | Page | 数据库文件读写的最小固定大小单位。磁盘按页组织，内存中也以页为缓存单位。 | 固定 4096 字节（4 KB），page 0 是 meta page，其余按 `page_id` 线性寻址。 |
| 页头 | Page Header | 每页开头存放的元数据，用来描述页的类型、位置、修改状态和完整性。 | 24 字节：类型、保留字节、`count`、`page_id`、`page_lsn`、`checksum`、`next_page`。 |
| page_id / 页号 | Page ID | 页在数据库文件中的逻辑编号，也是定位磁盘偏移的依据。 | `u32`，文件偏移为 `page_id * 4096`；0 保留给 meta page。 |
| checksum / 校验和 | Checksum | 对一段数据计算出的短摘要，用于发现数据损坏。 | 从零实现的 CRC32C，覆盖除校验和字段自身外的整页；不匹配返回 `CorruptPage`。 |
| CRC32C | CRC-32C (Castagnoli) | 使用 Castagnoli 多项式的 32 位循环冗余校验，常用于存储和网络校验。 | 手写查表法实现，标准测试向量 `123456789 -> 0xE3069283`。 |
| meta page / 元数据页 | Metadata Page | 存放整个数据库全局信息的特殊页，通常固定在第 0 页。 | 保存 magic `NODESSA\0`、格式版本、页大小、`checkpoint_lsn`、根页号、FSM 页号、`next_txn_id`、`next_page_id`。 |
| 页类型 | Page Type | 标记页的用途，读取页后据此解释页体内容。 | `Meta`（元数据）、`Slotted`（slotted 数据页）、`FreeSpaceMap`（空闲空间映射页）。 |
| slotted page | Slotted Page | 一种支持变长记录的页布局：页头后有 slot 目录，记录从页尾向页头方向生长。 | `page.rs` 中 `Page::{insert_record, read_record, delete_record, compact}`。 |
| slot / 槽位 | Slot | slotted page 中指向一条记录的目录项，通常保存记录在页内的偏移和长度。 | 每项 `(offset: u16, len: u16)`；`offset == 0` 表示已删除或空闲。 |
| slot 复用 | Slot Reuse | 插入新记录时优先使用已删除的 slot，避免 slot 目录无限增长。 | `free_slot()` 查找第一个 `offset == 0` 的 slot。 |
| compaction / 页内整理 | Page Compaction | 把页内仍存活的记录重新紧凑排列，回收删除留下的空洞。 | `Page::compact()` 按 slot 顺序把 live 记录压紧到页尾，slot 编号保持不变（偏移会更新）。 |
| 页链 | Page Chain | 用每页的 `next_page` 指针把多个数据页串成单向链表。 | 阶段 1 的 KV 门面用 `meta.root_page` + `next_page` 组织数据页；阶段 2 的堆文件页链、Catalog 页链、邻接桶链也使用同一机制。 |
| FSM | Free Space Map，空闲空间映射 | 记录各数据页还有多少空闲空间的辅助结构，用来快速找到能插入记录的页。 | 单独的 `FreeSpaceMap` 页，条目为 `(page_id: u32, free_bytes: u16)`，按 `page_id` 排序；单页容量约 1012 条，满后回退扫描页链。 |
| free space / 连续空闲空间 | Free Space | 页内尚未被 slot 目录或记录占用的空间。 | `free_contiguous()` 返回 slot 目录末端到最低 live 记录偏移之间的连续字节数。 |
| heap file / 堆文件 | Heap File | 以页/槽位组织、不保证记录排序的表数据文件，记录通过 RID 定位。 | 阶段 2 实现节点表/边表时使用。 |
| RID | Record Identifier，记录标识 | 一条记录在存储中的物理位置，通常为 `(page_id, slot_id)`。 | 阶段 2 的 `NodeId = (table_id, page_id, slot_id)` 采用这一思路。 |
| Catalog / 目录 | Catalog / Data Dictionary | 存放表结构、列类型、主键、table_id 等系统元数据的机制。 | 阶段 2 已实现：page 1 的页链中保存每张表的 schema 记录，随事务/WAL 持久化。 |
| 行编码 | Row Encoding | 把一行属性值按表 schema 序列化为紧凑二进制字节串的格式。 | `row.rs`：null bitmap → 定长字段 → varint 长度变长字符串，设计见 ADR 0005。 |
| MessagePack | MessagePack 序列化格式 | 一种自描述、跨语言的二进制序列化格式，每个值带类型 tag。 | 行编码的对比方案（未采用，见 ADR 0005）。 |
| 目录页 | Directory Page | 页体为固定宽度 `u32` 数组的页，用于保存大量页号映射。 | `PageType::Directory`，每页 1018 项；阶段 2 用作邻接哈希目录页。 |
| 邻接桶 | Adjacency Hash Bucket | 按节点哈希把同一类邻接分桶，每个桶保存若干邻接项，用于快速按节点定位边列表。 | 阶段 2 邻接 v1：每个关系表出/入方向各 16,384 个桶，桶内为 slotted 页链。 |
| 页镜像 / 页补丁 | Page Image / Page Patch | WAL 重做记录中保存整页内容或相对旧页的最小字节差异。 | 阶段 2 `GraphStore` 对新页写全页镜像、对已有页写字节补丁，恢复时套回页面并校验 checksum。 |

## 2. WAL、事务与恢复

| 术语 | 英文 / 全称 | 解释 | 在本项目中 |
|---|---|---|---|
| WAL | Write-Ahead Log，预写日志 | 在修改数据页落盘之前，先把修改操作按顺序写入日志文件。提交时只需保证日志落盘，数据页可以稍后刷回。 | `wal.rs` 实现 WAL 文件与帧；数据库文件旁的 `<数据库文件名>.wal` 保存日志。 |
| WAL 帧 | WAL Frame | WAL 文件中一次记录写入的完整单元，包含头部、正文与校验和。 | 格式：`magic ("NDWA")` + `body_len` + body + `CRC32C(body)`；body 内含 LSN、txn_id、prev_lsn、kind、payload 长度和 payload。 |
| LSN | Log Sequence Number，日志序列号 | 单调递增的日志记录编号，用来给每次修改排序并判断页是否已包含某条日志的修改。 | `u64`，重启和 checkpoint 后继续递增；每条 WAL 记录和每个被修改的页头都记录 LSN。 |
| page_lsn | Page LSN | 页头中记录的最后一次修改该页的 WAL 记录 LSN。 | 用于 write-ahead 检查：`page_lsn <= flushed_lsn` 才允许把脏页写回数据文件。 |
| flushed_lsn | Flushed LSN | 已经通过 `fsync` 确认落盘的 WAL 最大 LSN。 | `Wal::flushed_lsn()` / `Wal::ensure_flushed(lsn)` 在写数据页前检查并必要时 fsync WAL。 |
| checkpoint_lsn | Checkpoint LSN | 最近一次 checkpoint 对应的日志位置，恢复时从这里之后开始重放 WAL。 | 保存在 meta page；`Storage::open` 读取后只重放 `lsn > checkpoint_lsn` 的记录。 |
| LSN 单调性 | Monotonic LSN | LSN 一旦分配就只增不减，即使 WAL 被截断或重启也不回退。 | 保证 checkpoint 位置、页 LSN 与恢复范围可以持续比较。 |
| txn_id | Transaction ID，事务 ID | 唯一标识一个事务的编号；同一事务的 begin/update/commit/abort 记录共享该编号。 | `u64`，重启后取 WAL 中最大值 + 1，避免复用。 |
| prev_lsn | Previous LSN | 同一事务上一条 WAL 记录的 LSN，用于把事务的日志记录串成链。 | 每条 WAL 记录体中都包含 `prev_lsn`；阶段 1 主要由日志格式与恢复链路使用。 |
| WAL 记录类型 | WAL Record Kind | 区分日志记录语义的字段。 | `Begin`、`Update`、`Commit`、`Abort`、`Checkpoint`。 |
| Write-Ahead 规则 | Write-Ahead Rule / WAL Rule | 写数据页之前，对应的日志修改必须先落盘；提交返回前，commit 日志必须落盘。 | 淘汰脏页、`flush_all`、checkpoint 和 `commit` 都执行该规则。 |
| 事务 | Transaction | 一组要么全部生效、要么全部不生效的操作，是 ACID 的基本单位。 | 阶段 1 支持单写事务：`begin` / `put` / `delete` / `commit` / `abort`。 |
| ACID | Atomicity, Consistency, Isolation, Durability | 事务四大特性：原子性、一致性、隔离性、持久性。 | 阶段 1 保证单事务原子性与提交持久性；隔离性与并发控制留到阶段 6。 |
| begin / commit / abort | Begin / Commit / Abort | 事务的开始、提交、中止三种操作。 | `Storage::{begin, commit, abort}`；`commit` 追加 Commit 并 fsync WAL 后才返回。 |
| 提交点 | Commit Point | 事务正式被视为已提交的时刻。 | 完整且 CRC 校验通过的 `Commit` 记录写入并 fsync 的时刻；没有有效 Commit 的记录在恢复时被忽略。 |
| 原子性 | Atomicity | 事务的操作要么全部生效，要么完全不生效。 | 依赖 WAL 的 Commit 记录与恢复时忽略未提交事务实现。 |
| rollback / 回滚 | Rollback | 撤销事务已经做出的修改，恢复到事务开始前的状态。 | 阶段 1 的 `abort` 用事务内保存的整页快照与旧 meta 在内存中恢复，并追加 `Abort` 记录。 |
| redo / 重做 | Redo | 恢复时重新执行已提交事务在日志中的修改，使数据页达到最新状态。 | 恢复 v1 从 `checkpoint_lsn` 之后按 LSN 顺序重放已提交事务的 Update。 |
| undo / 撤销 | Undo | 恢复时撤销未提交事务已经写入数据页的修改。 | 阶段 1 采用 no-steal，未提交页不落盘，因此**不需要 undo**；阶段 6 的 ARIES-lite 进阶项才会引入。 |
| CLR | Compensation Log Record，补偿日志记录 | ARIES 中记录 undo 动作本身的日志，防止恢复过程中再次崩溃时重复撤销。 | 阶段 1 未实现；属于 PLAN 进阶替换项。 |
| ARIES | Algorithm for Recovery and Isolation Exploiting Semantics | 经典的 steal/no-force + undo + CLR + fuzzy checkpoint 恢复算法，恢复分 analysis/redo/undo 三阶段。 | 阶段 1 采用简化的 redo-only 方案；ARIES-lite 作为后续增强。 |
| steal / no-steal | Steal / No-Steal | 是否允许在事务提交前把它的脏页写回磁盘。允许叫 steal（需 undo），不允许叫 no-steal。 | 阶段 1 是 **no-steal**：当前事务的脏页标记为 `uncommitted`，提交/abort 前不可淘汰。 |
| force / no-force | Force / No-Force | 提交时是否强制把所有脏页刷到磁盘。强制叫 force，不强制叫 no-force。 | 阶段 1 是 **no-force**：`commit` 只 fsync WAL，数据页留在 buffer pool 中延迟写回。 |
| write-back / 刷盘 | Flush / Write Back | 把内存中的脏页写入数据文件并调用 `fsync`。 | `BufferPool::flush_all`、脏页淘汰与 `Storage::checkpoint` 会刷盘；所有页写入前先满足 write-ahead 规则。 |
| fsync | File Sync / `sync_all` | 要求操作系统把文件数据和元数据真正写到稳定存储（在 Rust 中为 `File::sync_all` / `flush` 等）。 | `FileManager::sync`、`Wal::sync`、checkpoint 写 meta 后都会调用。 |
| torn write / 撕裂写 | Torn Write / Partial Write | 崩溃时只写入了页或日志记录的一部分，留下不完整数据。 | WAL 扫描遇到不完整/CRC 错误帧会截断到最后一个有效帧；数据页由校验和发现损坏。 |
| 恢复 v1 | Recovery v1 | 阶段 1 的简化恢复方案：启动时从最近 checkpoint 之后重放已提交事务的 redo 日志。 | `Storage::open` 中扫描 WAL、收集已提交事务并重放 Update，未提交/Abort 事务跳过。 |
| 幂等重放 | Idempotent Replay | 同一条日志记录执行一次或多次，最终逻辑结果相同。 | 阶段 1 的 KV redo 中 put 先删旧记录再插入，delete 不存在则无操作，重复重放安全。 |
| checkpoint / 检查点 | Checkpoint | 把内存中的脏页刷到数据文件，记录一个可开始恢复的日志位置，并截断旧日志。 | 顺序：`flush_all` 刷脏页并 fsync → 追加 Checkpoint 记录并 fsync → 更新 meta page 并 fsync → 截断 WAL。 |
| 日志截断 | Log Truncation | checkpoint 后删除已经不再需要的旧 WAL 记录以回收空间。 | `Wal::truncate_after_checkpoint` 把 WAL 文件长度清为 0，但 LSN 继续递增。 |
| fuzzy checkpoint | Fuzzy Checkpoint | 不阻塞事务、允许在 checkpoint 期间继续写日志和刷页的检查点。 | 阶段 1 的 checkpoint 要求没有活动事务，不是 fuzzy；后续可演进。 |
| WAL 尾部修复 | Torn Tail Repair | 打开 WAL 时把最后一个不完整/损坏帧之后的垃圾数据截掉。 | `Wal::open` 扫描到第一个无效帧后 `set_len` 截断并 fsync。 |
| 文件锁 | File Lock / Advisory Lock | 操作系统提供的文件互斥机制，防止多个进程同时修改同一个数据库。 | `FileManager` 使用 `std::fs::File::try_lock()` 获取独占锁，第二个打开者返回 `DatabaseLocked`。锁随句柄关闭或进程退出释放。 |

## 3. Buffer Pool 与缓存

| 术语 | 英文 / 全称 | 解释 | 在本项目中 |
|---|---|---|---|
| Buffer Pool / 缓冲池 | Buffer Pool | 内存中的页缓存管理组件，按页号缓存磁盘页，并为并发/事务提供 pin、脏页和淘汰控制。 | `buffer_pool.rs` 的 `BufferPool`，默认 64 个 frame，可自定义容量。 |
| frame / 帧 | Buffer Frame | 缓冲池里存放一个页的内存槽位及其元数据。 | `Frame { page, page_id, pinned, dirty, uncommitted, ref_bit }`。 |
| page table / 页表 | Page Table | 页号到缓冲池 frame 的映射表，相当于缓存索引。 | `HashMap<u32, usize>`，查找已缓存页时使用。 |
| pin / unpin | Pin / Unpin | 使用某页时把其 pin 计数加一，表示“正在使用，不能被淘汰”；用完减一。 | `fetch_page` / `create_page` 返回已 pin 的 frame，操作结束后 `unpin`；`pinned > 0` 不会被选中淘汰。 |
| 脏页 | Dirty Page | 内容已被修改但尚未写回磁盘的页。 | `mark_dirty` / `touch_page` 设置 `dirty = true`；淘汰或 `flush_all` 时按 write-ahead 规则写回。 |
| dirty flag | Dirty Flag | 标记页是否有未落盘修改的布尔位。 | `Frame::dirty`。 |
| uncommitted flag | Uncommitted Flag | 标记页是否包含当前活动事务的未提交修改的布尔位。 | `Frame::uncommitted`；为 true 时禁止淘汰（no-steal 的实现）。 |
| CPU 缓存友好性 / Clock | Clock Replacement（时钟淘汰算法） | 一种近似 LRU 的淘汰算法：循环扫描 frame，引用位为 1 则清零并给第二次机会，否则选为淘汰者。 | `BufferPool` 用 `clock_hand` + `ref_bit` 实现，最多扫描 `2 * capacity` 步。 |
| LRU | Least Recently Used，最近最少使用 | 淘汰最久没有被访问过的页。精确实现需要维护访问顺序链表/时间戳。 | 未直接使用精确 LRU；阶段 1 用更简单的 Clock 近似。 |
| 按需刷盘 | Flush on Demand | 只在需要腾出 frame、checkpoint 或关闭时把脏页写回，而不是每次修改都写。 | `evict_frame` 淘汰脏页时写回；`flush_all` 在 checkpoint 时统一写回。 |
| buffer pool exhausted | 缓冲池耗尽 | 没有可用 frame（全部被 pin 或包含不可淘汰的未提交脏页）时无法再加载页的错误。 | `StorageError::BufferPoolExhausted`；阶段 1 的大事务可能触发。 |
| mmap | Memory-Mapped I/O，内存映射 | 把文件直接映射到进程地址空间，通过普通内存访问读写文件。 | 本项目未使用（禁止 `unsafe`，且要显式控制写顺序）；作为备选方案在 ADR 0004 中讨论。 |

## 4. 事务并发、索引与存储结构

| 术语 | 英文 / 全称 | 解释 | 在本项目中 |
|---|---|---|---|
| 单写者 | Single Writer | 同一时刻只允许一个写事务的简化并发模型。 | 阶段 1 的 `Storage` 一次只允许一个活动事务，违反返回 `TransactionActive`。 |
| MVCC | Multi-Version Concurrency Control，多版本并发控制 | 为数据保留多个版本，让读事务看到一致快照而不阻塞写、写也不阻塞读。 | 阶段 6 计划在 `nodessa-txn` 中实现，参考 `ReadView`。 |
| 2PL / 锁管理器 | Two-Phase Locking / Lock Manager | 用锁保证事务隔离级别，两阶段锁要求事务先加锁后释放。 | 阶段 6 计划内容。 |
| 隔离级别 | Isolation Level | 事务之间可见性与并发异常的规则集合（如读已提交、可重复读、快照隔离、可串行化）。 | 阶段 6 目标。 |
| 索引 | Index | 加速按属性或主键查找的辅助数据结构，以额外空间和写维护成本换取查询速度。 | 阶段 7 的 B+Tree 属性索引；阶段 2 邻接存储类似专用索引。 |
| B+Tree | B+ 树 | 平衡多路查找树，所有记录在叶子节点，叶子之间有链表，适合范围查询和点查，是关系/图数据库常见索引结构。 | 计划在阶段 7 实现属性索引；阶段 2 的堆文件先不做。 |
| LSM-Tree | Log-Structured Merge Tree，日志结构合并树 | 写内存表+顺序日志，后台合并有序文件；写吞吐高，读可能需要查多层，删除用 tombstone。 | 本项目的对比方案之一（见 ADR 0004），当前未采用。 |
| Copy-on-Write / COW | 写时复制 | 修改时不覆盖旧页，而是写新页并原子切换根指针，天然保留旧快照。 | 作为恢复/存储备选方案在 ADR 0004 中讨论（LMDB、redb 等采用类似思路）。 |
| Rollback Journal | 回滚日志 | 修改数据库文件前先把旧页备份到 journal，提交时写回数据文件，崩溃时用 journal 还原。 | 与 WAL 对立的传统方案，在 ADR 0004 中比较。 |
| 主键约束 | Primary Key Constraint | 保证表中主键列的值唯一且非空。 | 阶段 2 计划先通过排序检查或简单哈希实现唯一性检查。 |
| 邻接存储 | Adjacency Storage | 图数据库中专门保存边以加速邻居遍历的结构，通常按 `(rel_table, src)` 和 `(rel_table, dst)` 组织。 | 阶段 2 的邻接存储 v1；阶段 9 才考虑 CSR/列存优化。 |
| CSR | Compressed Sparse Row，压缩稀疏行 | 用偏移数组+邻接数组紧凑表示图，适合静态大图的全图扫描和算法计算。 | 阶段 9 列存可选方向；阶段 2 先做简单页链/排序数组。 |
| 表空间 / 页大小 | Page Size / Tablespace | 数据库文件的组织方式与页的固定大小。 | 本项目阶段 1 为单文件 + 独立 WAL，页大小固定 4 KB。 |

## 5. 图数据模型与查询语言

| 术语 | 英文 / 全称 | 解释 | 在本项目中 |
|---|---|---|---|
| 属性图 | Property Graph | 节点和边都可以带标签/类型与键值属性的图数据模型。 | NodessaDB 的总体数据模型。 |
| 节点 / 边 | Node / Edge | 图中的顶点与连接两个节点的关系。 | `nodessa-types` 的 `NodeId` / `EdgeId`；阶段 0 只支持内存节点。 |
| 标签 | Label | 节点或边的类型名，例如 `:Person`。 | 阶段 0 的 `CREATE (n:Person ...)`；阶段 2 起节点表/关系表有 schema。 |
| 属性 | Property | 附在节点或边上的键值对。 | 阶段 0 用 `BTreeMap<String, Value>` 存在 `MemoryGraph` 中。 |
| Cypher / openCypher | Cypher Query Language | 面向属性图的声明式查询语言，用 `(n:Label)`、`-[r:TYPE]->` 等模式描述图。 | NodessaDB 的语言子集基于 openCypher 风格；阶段 3 扩展前端。 |
| GQL | ISO/IEC 39075 Graph Query Language | ISO 标准图查询语言，思想与 Cypher 相近。 | 长期参考标准之一。 |
| DDL / DML | Data Definition / Data Manipulation Language | 定义 schema 的语句（CREATE TABLE 等）与操作数据的语句（增删改查）。 | 阶段 2 加入节点表/关系表 DDL；阶段 6 加入完整 DML/事务。 |
| AST | Abstract Syntax Tree，抽象语法树 | 用树结构表示解析后的语法结构。 | `nodessa-parser` 输出 `Statement::{Create, Match}` 等 AST。 |
| span | Source Span | 源码中的字节区间 `[start, end)`，用于错误定位和源码高亮。 | 词法 token 与解析错误都带 span。 |
| 词法分析器 | Lexer / Tokenizer | 把输入文本切分成 token 流（标识符、数字、字符串、标点等）。 | `nodessa-parser/src/lexer.rs`。 |
| 递归下降 | Recursive Descent | 为每条语法规则写一个递归函数的手写解析方法。 | 阶段 0 的 parser 使用手写递归下降。 |
| Pratt 解析 | Pratt Parsing / Operator-Precedence Parsing | 用“绑定能力（binding power）”处理表达式优先级和结合性的解析技术。 | 阶段 3 计划用于表达式解析。 |
| Binder | Semantic Binder / 语义绑定 | 把 AST 中的名称解析到 Catalog 中的表、列、类型，并做语义检查。 | 阶段 4 的 `nodessa-planner`；阶段 0 的少数语义检查暂放在执行器。 |
| 逻辑计划 | Logical Plan | 与执行算法无关的关系/图代数计划树，例如 Scan、Filter、Join、Project。 | 阶段 4 引入；`nodessa-planner` 目前为占位。 |
| 物理计划 | Physical Plan | 逻辑计划经过优化与算子选择后的可执行计划。 | 阶段 4–5 引入，配合 `EXPLAIN` 输出。 |
| 查询优化器 | Query Optimizer | 对逻辑/物理计划做等价变换或代价选择，例如谓词下推、索引选择。 | 阶段 4/7。 |
| `EXPLAIN` / `EXPLAIN ANALYZE` | Explain / Explain Analyze | 展示查询计划；`ANALYZE` 还会执行并显示实际耗时/行数。 | 阶段 4 起计划支持。 |
| 算子 | Operator | 查询执行计划中的一个处理单元（Scan、Filter、Project、Expand 等）。 | 阶段 5 用 `Operator` trait 实现迭代器执行。 |
| Volcano / 迭代器模型 | Volcano Iterator Model | 每个算子实现 `next()` 拉取一行或一批数据，父算子驱动子算子。 | 阶段 5 的行式执行模型。 |
| 向量化执行 | Vectorized Execution | 一次处理一批（如 1024 行）数据，提升 CPU 缓存局部性并减少逐行开销。 | 阶段 9 可选优化方向。 |
| 因子化执行 | Factorized Execution | 将多跳 join/扩展的中间结果按变量分解存储，避免中间结果组合爆炸。 | Kùzu/DuckDB 类系统的思路，阶段 9 以后评估。 |

## 6. 测试、构建与工程术语

| 术语 | 英文 / 全称 | 解释 | 在本项目中 |
|---|---|---|---|
| 单元测试 | Unit Test | 测试单个函数/模块行为的测试。 | 各 crate 内 `#[cfg(test)] mod tests`。 |
| 集成测试 | Integration Test | 通过 crate 公共 API 测试多个模块协作的测试。 | `crates/nodessa-storage/tests/storage.rs` 等。 |
| 属性测试 | Property Testing | 自动生成大量随机输入验证某个性质（如编码解码往返）是否总成立。 | 使用 `proptest` 测试 meta/slotted page、WAL 帧与 KV 操作编解码。 |
| 往返测试 | Round-trip Test | 验证“编码后再解码得到原值”的性质。 | `proptest` 测试中的主要断言形式。 |
| 崩溃测试 | Crash Test | 反复启动子进程执行操作并强制杀死，检查重启后已提交数据存在、未提交数据不出现。 | `tests/crash.rs`，默认 2000 轮，每轮轮换新库并强杀子进程。 |
| 差分测试 | Differential Testing | 将本项目结果与参考实现（如 Python/NetworkX）逐行比较。 | 阶段 5 起计划引入。 |
| 基准测试 | Benchmark | 测量查询/写入性能并跟踪回归。 | 计划用 `criterion`，阶段 7 起记录到 `docs/benchmarks.md`。 |
| CI | Continuous Integration，持续集成 | 每次提交自动运行格式检查、静态检查与测试。 | PLAN 要求 CI 跑 `fmt + clippy + test` 与短版崩溃测试。 |
| `fmt` / `clippy` | `rustfmt` / `clippy` | Rust 官方代码格式化工具与静态检查器。 | 常用命令：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`。 |
| `unsafe` | Unsafe Rust | Rust 中绕过借用检查/内存安全保证的代码块。 | 项目设置 `unsafe_code = "forbid"`，全部代码禁止 `unsafe`。 |
| workspace | Cargo Workspace | 一个仓库中管理多个相关 crate 的 Cargo 机制。 | 根 `Cargo.toml` 定义 `members = ["crates/*"]`、共享 lints 与依赖。 |
| crate | Rust Crate | Rust 的编译与依赖单元（库或可执行文件）。 | 例如 `nodessa-storage`、`nodessa-parser`、`nodessa-cli`。 |
| ADR | Architecture Decision Record，架构决策记录 | 记录重要技术选择、备选方案、后果与重新评估条件的短文档。 | `docs/adr/0001`–`0004`。 |
| Dev Note | Development Note，开发笔记 | 记录一个功能/阶段的实现过程、取舍、同类方案与测试结果。 | `docs/dev-notes/0001`–`0002`。 |
| 验收 / DoD | Definition of Done，完成定义 | 一个阶段必须满足的交付与检查清单。 | 见 `PLAN.md` 第 4 节与 `docs/progress.md`。 |
| 契约 / API | Application Programming Interface | 对外暴露的稳定调用接口与行为约定。 | 例如 `Session`、`Storage` 的公开方法；内部 KV 门面不是对外查询 API。 |

## 7. 常见缩写速查

| 缩写 | 全称 | 中文 |
|---|---|---|
| WAL | Write-Ahead Log | 预写日志 |
| LSN | Log Sequence Number | 日志序列号 |
| FSM | Free Space Map | 空闲空间映射 |
| CRC32C | Cyclic Redundancy Check 32-bit Castagnoli | Castagnoli 32 位循环冗余校验 |
| ACID | Atomicity, Consistency, Isolation, Durability | 原子性、一致性、隔离性、持久性 |
| MVCC | Multi-Version Concurrency Control | 多版本并发控制 |
| ARIES | Algorithm for Recovery and Isolation Exploiting Semantics | 经典恢复算法（analysis/redo/undo） |
| CLR | Compensation Log Record | 补偿日志记录 |
| LSM | Log-Structured Merge | 日志结构合并（树） |
| CSR | Compressed Sparse Row | 压缩稀疏行 |
| RID | Record Identifier | 记录标识 |
| AST | Abstract Syntax Tree | 抽象语法树 |
| DDL / DML | Data Definition / Manipulation Language | 数据定义 / 数据操作语言 |
| I/O | Input / Output | 输入/输出 |
| DB | Database | 数据库 |
| API | Application Programming Interface | 应用程序接口 |
| ADR | Architecture Decision Record | 架构决策记录 |
| DoD | Definition of Done | 完成定义 |

## 8. 相关文档

- 项目计划与术语初次出现：[`PLAN.md`](../PLAN.md)
- 阶段 1 存储设计与 WAL/恢复取舍：[`docs/adr/0004-wal-and-recovery.md`](adr/0004-wal-and-recovery.md)
- 阶段 1 实现细节：[`docs/dev-notes/0002-stage1-storage-engine.md`](dev-notes/0002-stage1-storage-engine.md)
- 阶段进度与验收记录：[`docs/progress.md`](progress.md)
