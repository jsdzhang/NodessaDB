# 0002 阶段 1：页式存储引擎、Buffer Pool、WAL 与恢复 v1

- 阶段：1
- 日期：2026-12-30
- 状态：完成
- 相关代码：`crates/nodessa-storage`
- 相关决策：[ADR 0004：页格式、WAL 与恢复 v1](../adr/0004-wal-and-recovery.md)

## 1. 背景与目标

阶段 0 只有内存版的 `Session` / `MemoryGraph`，退出即丢失。阶段 1 的目标是在
`nodessa-storage` 里从零实现一个可以持久化、掉电不丢、可崩溃恢复的页式存储层，为阶段 2
的 Catalog、节点表/边表堆文件、邻接存储和阶段 6 的 ACID 事务打地基。

阶段 1 开始前 `crates/nodessa-storage/src/lib.rs` 只有一段模块规划注释，没有任何实现，
也没有依赖。按 `PLAN.md` 阶段 1 的任务清单，本阶段需要完成：

- `FileManager`：打开/扩展数据库文件、4 KB 对齐页读写、`fsync`
- `Page`：页头（类型、page_id、LSN、校验和、slot 数）+ 页体
- `BufferPool`：frame 表、page 表、pin/unpin、脏页标记、Clock 淘汰、按需刷盘
- 页类型：meta、slotted data、free-space map
- slotted page 变长记录插入/读取/删除与页内空闲空间整理
- `WAL` 记录格式、begin/commit/abort、append + fsync、write-ahead 规则
- 恢复 v1（从最近 checkpoint 重放 redo，提交点由 commit 记录决定）
- checkpoint（刷脏页 → 写 checkpoint 记录 → 更新 meta page → 截断日志）
- 文件锁，防止两个进程打开同一个库

验收要求：slotted page 10 万次随机插删、`proptest` 编解码往返、至少 2000 轮子进程强杀崩溃
测试 0 失败、页校验和能检出损坏页，以及一个独立的 KV 风格测试（写入后重启可读）。

## 2. 完成的功能

### 2.1 模块结构

```text
crates/nodessa-storage/src/
├── checksum.rs      从零实现的 CRC32C（Castagnoli）
├── error.rs         StorageError 分类错误
├── page.rs          4 KB 页布局：Page、Meta、slotted page、free-space map
├── file.rs          FileManager：页读写、扩展文件、fsync、独占文件锁
├── buffer_pool.rs   BufferPool：frame、page table、pin、dirty/uncommitted、Clock
├── wal.rs           WAL 帧编解码、追加、fsync、尾部撕裂修复
├── storage.rs       事务、write-ahead 规则、redo 恢复、checkpoint、KV 门面
└── lib.rs           模块导出
```

测试位于 `page.rs` / `wal.rs` / `storage.rs` 的单元测试、`tests/storage.rs` 集成测试和
`tests/crash.rs` 崩溃测试。运行时依赖只有 `std`；dev-dependencies 启用了 `proptest` 与
`tempfile`（均为 MIT/Apache-2.0 双许可）。

### 2.2 页格式与校验和

- 固定 4 KB 页，page 0 是 meta page；页头 24 字节，小端序：
  `type (u8)`、保留字节、`count (u16)`、`page_id (u32)`、`page_lsn (u64)`、
  `checksum (u32)`、`next_page (u32)`
- 校验和为 CRC32C，覆盖除 checksum 自身外的整页；`Page::from_bytes` 校验失败返回
  `StorageError::CorruptPage { page_id, reason }`
- CRC32C 用查表法手写，标准测试向量 `123456789 -> 0xE3069283` 通过单元测试验证
- meta page 保存 magic `NODESSA\0`、格式版本 1、页大小、checkpoint LSN、根页号、FSM 页号、
  下一个 txn_id 与 page_id；`parse_meta` 校验 magic、版本与页大小
- slotted page：slot 目录从页头后向下增长，每个 slot 是 `(offset: u16, len: u16)`；变长记录
  从页尾向上分配；删除只把 slot 置零，插入时优先复用已删除的 slot，连续空闲空间不够时先
  `compact` 把 live 记录压紧到页尾再重试；`PageFull` 时返回错误且不留下部分修改
- free-space map 页：按 `page_id` 排序的 `(page_id, free_bytes)` 条目，插入优先查 FSM
  候选页；FSM 满时回退为扫描 slotted 数据页链

### 2.3 FileManager 与文件锁

- `FileManager::open` 用 `OpenOptions` 创建/打开数据文件，并调用 `std::fs::File::try_lock()`
  获取独占 advisory lock，失败返回 `StorageError::DatabaseLocked`
- 页读写按 `page_id * 4096` 定位；写入超出当前文件长度时先 `set_len` 再写整页；
  `sync` 调用 `sync_all`
- 文件长度不是 4096 整数倍时 `page_count` 返回 `InvalidFormat`
- WAL 文件位于 `<data_path>.wal`，数据库文件锁覆盖整个过程生命周期

### 2.4 BufferPool

- 固定容量 frame 数组 + `HashMap<u32, usize>` page table；`fetch_page` / `create_page`
  返回被 pin 的 frame，读完后 `unpin`
- 脏页标记 `dirty`；另有一个 `uncommitted` 标记，表示该页包含当前事务的未提交修改
- Clock 淘汰：维护每个 frame 的引用位 `ref_bit`，优先使用空闲 frame，否则扫描两圈 clock hand；
  `pinned > 0` 或 `dirty && uncommitted` 的 frame 不会被淘汰（no-steal）
- 淘汰脏页前调用 `wal.ensure_flushed(page_lsn)`，保证 `flushed_lsn >= page_lsn`；
  提交后 `clear_uncommitted` 让已提交脏页可被淘汰（no-force）
- `flush_all` 刷出全部脏页后 fsync 数据文件，供 checkpoint 使用
- 空 frame 用 `Page::blank()` 占位（全零、不算校验和），避免初始化整个 pool 时对每个空页做
  CRC32C

### 2.5 WAL 与事务

- WAL 帧：`magic ("NDWA")` + `body_len` + body + `CRC32C(body)`；body 含
  `lsn`、`txn_id`、`prev_lsn`、`kind`、`payload_len`、payload
- 记录类型：`Begin`、`Update`、`Commit`、`Abort`、`Checkpoint`；阶段 1 的 Update payload
  是 KV 操作编码（put/delete + key/value）
- `Wal::open` 从头扫描帧，遇到损坏 magic/长度/CRC 或截断帧就停止，并把文件截断到最后一个
  有效帧末尾；LSN 与 txn_id 在重启后继续单调递增
- `Wal::append` 只写文件不 fsync；`Wal::sync` 更新 `flushed_lsn`；`ensure_flushed(lsn)`
  在需要时 fsync；`truncate_after_checkpoint` 清空 WAL 但保留 LSN 递增
- `Storage` 事务接口：
  - `begin`：追加 Begin 记录，分配 txn_id，保存当前 meta 与按页快照
  - `put` / `delete`：先追加 Update 记录并更新 `prev_lsn`，再在内存页上应用
  - `commit`：追加 Commit 记录并 fsync WAL，清除 uncommitted 标记后返回
  - `abort`：用快照恢复被修改的页与 meta，移除事务中新建的页，追加 Abort 记录
  - `get` / `set`：读取（可见本事务修改）与自动提交便利接口
- 只允许一个活动写事务；事务中弄脏的页不能被淘汰，避免未提交数据写盘

### 2.6 恢复 v1 与 checkpoint

- 启动时读取 meta page 的 `checkpoint_lsn`，扫描 WAL：
  - 统计 `lsn > checkpoint_lsn` 的 `Commit` 集合（`Abort` 会移除对应 txn）
  - 按 LSN 顺序重放已提交事务的 Update（`apply_kv_op`），未提交/已中止事务完全跳过
  - 重放操作幂等：put 先删旧记录再插入，delete 不存在则无操作，因此 checkpoint 中途崩溃后
    重复重放不会改变最终逻辑状态
- checkpoint 严格按顺序执行：确认无活动事务 → `flush_all` 刷脏页并 fsync → 追加 Checkpoint
  记录并 fsync WAL → 写新 meta page 并 fsync → 截断 WAL
- 页头的 `page_lsn` 在每次修改页时更新为当前 WAL LSN；恢复重放也写入对应的 LSN

### 2.7 KV 门面

阶段 2 的图数据模型还没有实现，因此 `Storage` 上提供最小 KV 接口用于验收：`set` /
`get` / `delete` / `begin` / `put` / `commit` / `abort` / `checkpoint`。记录格式是
`key_len (u16) + key + value`，按 key 线性扫描 slotted 页链查找。这个门面不是查询 API，
阶段 2 会用 Catalog + 节点/边堆文件替换它的上层组织。

## 3. 实现过程

1. 先实现 `checksum.rs` 与 `error.rs`，确定 CRC32C 测试向量和统一错误类型。
2. 设计并实现 `page.rs`：先写页头/校验和/meta，再写 slotted 页与 FSM；随后补上 10 万次
   随机插删、meta 与 slotted 页的 `proptest` 往返测试。
3. 实现 `file.rs`：用 `File::try_lock` 提供跨进程独占锁；页写入按 4 KB 对齐。
4. 实现 `wal.rs`：帧编解码、追加、fsync、重启扫描与尾部截断；用 `proptest` 验证帧编解码
   往返，并测试追加垃圾尾巴后的截断修复。
5. 实现 `buffer_pool.rs`：frame 表、pin/unpin、Clock 淘汰；在事务支持时补上 `uncommitted`
   标记，把 no-steal 语义放进淘汰判定里。
6. 实现 `storage.rs` 的 KV 门面、事务、恢复与 checkpoint；再补集成测试和崩溃测试。
7. 加 `tests/crash.rs`：父进程每轮启动子进程测试入口（同一个测试二进制 + 环境变量 +
   `--exact crash_child_entry`），子进程打开数据库、执行随机数量的已提交事务（其中夹杂
   abort 事务），把已完成提交的 key/value 和“必须不存在”的 key 写入 ack 文件并 flush，随后
   开始一个写入了数据但未提交的事务，打印 `READY` 后等待；父进程读到 `READY` 后用
   `Child::kill()` 强杀子进程，再重启数据库检查：ack 中已提交的 key 全部存在且值一致，
   abort 与未提交事务的 key 全部不存在。默认 2000 轮；可用环境变量
   `NODESSA_CRASH_ROUNDS` 跑短版。

实现过程中修掉的两个问题：

- **零长度记录叠写**：最初 slotted page 的空间判断用
  `free_end.saturating_sub(slots_end) >= needed`。当 slot 目录已经越过最低 live 记录
  偏移时，`saturating_sub` 得到 0，而 `needed == 0` 仍为真，导致空记录插入后新 slot 目录
  写进了已有记录的数据区。`proptest` 的随机操作序列（其中包含大量 `Insert([])` 与
  `PageFull`）很快复现了该问题。改为 `free_end >= slots_end && free_end - slots_end >= needed`
  后修复，并补了确定性的“空记录不得覆盖 live 记录”测试。
- **BufferPool 初始化开销**：空 frame 起初用 `Page::new(PageType::Slotted, 0)` 初始化，
  会对每个 4 KB 空页计算一次 CRC32C；在 debug 构建下 256 个 frame 的池初始化要消耗约
  35 ms，拖慢崩溃测试每次重启。改成不算校验和的 `Page::blank()` 后开销消失。

## 4. 技术优缺点与取舍

### 4.1 手写 CRC32C 与固定 4 KB 页

**优点**

- 核心 crate 无外部运行时依赖，符合 `PLAN.md` 的依赖约定；查表法实现短小、可验证
- 固定页大小和显式页头便于教学、调试、按页校验与后续演化为堆文件页
- 页校验和能发现整页任意单字节损坏；损坏时错误带 `page_id` 便于定位

**缺点**

- 查表法 CRC32C 比硬件指令或 SIMD 实现慢，当前阶段数据量小不是瓶颈
- 校验和只覆盖单页，不覆盖跨页结构一致性（如页链环路由运行时步数上限防御）
- 所有读写经过 `seek + read_exact/write_all`，没有批量 I/O、直接 I/O 或 mmap

### 4.2 Slotted page + 页内 compaction + 单页 FSM

**优点**

- 支持变长记录；slot 复用与 compaction 让删除后的空间可回收
- FSM 把“哪页还有空间”的查找从全链扫描降到一次 FSM 查询，候选页选择简单确定
- 页格式不依赖记录语义，阶段 2 的节点/边记录可以直接复用

**缺点**

- 线性扫描页内 slot 与 compaction 是 O(页内记录数)，大记录/大量更新下有开销
- 单个 FSM 页约能记录 1012 个数据页；超过后退化为扫描页链，阶段 2 需要多级/分页 FSM
- 删除只置零 slot，页面长期处于“有空洞但连续空闲不足”的状态，需要靠后续 compaction
- `Storage` 的 KV 查找按 key 线性扫描整条页链，没有排序或索引，只适合阶段 1 的验证

### 4.3 Clock + no-steal/no-force 的 BufferPool

**优点**

- Clock 只用引用位，不需要维护链表指针；pin/unpin 与淘汰路径短
- `uncommitted` 标记直接表达 no-steal：未提交脏页绝不落盘，恢复因此只需要 redo
- 提交只 fsync WAL，已提交脏页留在内存，减少随机写；淘汰或 checkpoint 时才写数据页
- write-ahead 检查集中在淘汰与刷盘路径，容易验证

**缺点**

- 大事务可能把 pool 塞满未提交页并得到 `BufferPoolExhausted`；阶段 1 没有 undo/steal 来解决
- 单线程 `&mut self` 设计，没有 latch、锁或并发缓冲池
- Clock 近似 LRU，不保证最优淘汰；脏页淘汰时同步写+按需 fsync 会阻塞调用线程
- 页缓存在淘汰时需要整页 4 KB 拷贝/写入，没有页面压缩或预写

### 4.4 WAL 与 redo-only 恢复、checkpoint 截断

**优点**

- WAL 顺序追加，Commit 记录 CRC 校验决定提交点，崩溃语义简单清晰
- 尾部损坏只截断最后不完整帧，不会因为半写 commit 把事务误判为已提交
- 逻辑操作幂等使恢复重复重放安全，实现量远小于 ARIES
- checkpoint 顺序固定为“刷页 → checkpoint 记录 → meta → 截断 WAL”，每一步中断都有可恢复状态
- 恢复实现独立于具体页布局，阶段 2 可以逐步换成页级/生理 redo

**缺点**

- 没有 undo：不支持 steal，大事务受 buffer pool 容量限制；`abort` 依赖内存中整页快照，
  大事务或长事务占用内存，进程崩溃时未提交修改不会落盘
- 恢复重放全部自上次 checkpoint 以来的已提交 update，checkpoint 间隔越长启动越慢；
  checkpoint 本身会阻塞并刷全部脏页
- 单条 WAL 帧最大 16 MiB；帧头 magic/length 不在 CRC 保护范围内，头部损坏会被当成日志尾
  并截断后续记录（适合崩溃尾帧，不针对任意磁盘位翻转）
- WAL 截断通过清空文件实现，没有分段轮转、保留策略或归档
- 无常驻后台线程；checkpoint 与 fsync 都在调用线程同步执行

### 4.5 文件锁与单写事务

**优点**

- `std::fs::File::try_lock()` 是标准库接口，无平台分支，跨进程互斥，进程被杀后锁由 OS 释放
- 单写者模型使阶段 1 不需要处理并发写冲突，崩溃测试和恢复更容易推理

**缺点**

- advisory lock 只约束同样调用该接口的进程；不能防止其它程序绕过锁直接改文件
- 同进程多线程共享一个句柄时没有内部同步；阶段 6 需要锁管理器/MVCC
- 读路径也要求独占打开数据库，阶段 1 不支持只读并发打开

### 4.6 KV 门面与页链组织

**优点**

- 用最小代码把页、buffer pool、WAL、恢复、checkpoint 串起来，满足独立 KV 验收
- 页链 + FSM 的结构足够简单，便于测试崩溃恢复；阶段 2 可以保留页层、替换上层

**缺点**

- 按 key 操作是 O(数据页数)，不适合真实图数据规模；没有 B-Tree/哈希索引
- 覆盖写会先删除旧记录再插入，可能产生额外页和 FSM 更新
- 这是阶段 1 的脚手架，不能被 CLI / Session 直接依赖，避免固化错误抽象

## 5. 同类数据库的其它可选方案及优缺点

### 5.1 页组织与记录存储

| 方案 | 代表系统 | 优点 | 缺点 |
|---|---|---|---|
| 固定页 + slotted page + 页链/堆文件（本项目选择） | PostgreSQL heap page、SQLite table b-tree page 的 cell 区、许多教学存储引擎 | 变长记录直观；页内整理简单；便于按页校验、空间管理与后续堆文件 | 页内碎片与 compaction 成本；随机查找依赖索引；需要自己维护 FSM/空闲页 |
| 日志结构 / LSM-Tree | RocksDB、LevelDB、Badger（Go）、早期 Bitcask 类 KV | 写放大低、顺序写多、压缩友好；适合写密集 KV | 读放大与 compaction 后台开销；删除以 tombstone 表达；图遍历需要额外排序/邻接结构 |
| Copy-on-write B+Tree | LMDB、BoltDB、redb 的持久化设计 | 提交切换根页，天然快照读；崩溃恢复简单（选择旧/新根） | 写放大；页面回收与长读事务管理复杂；需要先实现树结构，不适合作为阶段 1 的唯一页层 |
| 列存 / CSR 邻接页 | Kùzu、DuckDB 类分析引擎 | 扫描和聚合局部性好；压紧编码；图邻接遍历高效 | 更新与点查复杂；需要 schema、向量/列编码；查询执行也完全不同 |

本项目阶段 1 选 slotted page，是为了先得到通用、可校验、可恢复的页式基础；阶段 9 才会在
基准证明需要时评估列存/CSR。

### 5.2 Buffer Pool 与缓存策略

| 方案 | 代表系统 | 优点 | 缺点 |
|---|---|---|---|
| 自管 Clock/LRU buffer pool + pin（本项目选择） | CMU 15-445 BusTub、PostgreSQL shared buffers 的时钟清扫、多数自研存储 | 显式控制 pin、脏页、淘汰和 write-ahead；可精确测试崩溃语义；不依赖 mmap 行为 | 需要实现锁/淘汰/回写；单线程简单版无法并发；淘汰策略影响命中率 |
| mmap 数据文件依赖 OS 页缓存 | LMDB、早期 SQLite/部分嵌入式 KV | 读路径零拷贝，代码少；OS 负责缓存与回写 | 落盘顺序和崩溃一致性难由应用控制；需要 `unsafe`/平台细节；`msync` 语义与 SIGBUS 等问题 |
| 分段 LRU / LRU-K / ARC 等高级替换 | 部分商业/研究型数据库缓冲池 | 更好适应扫描与热点混合的负载 | 维护历史队列/链表成本高、实现复杂；在阶段 1 的可验证性收益低 |
| 无缓存直写 + 依赖 OS page cache | 极简原型或某些日志结构引擎 | 实现最短；顺序写页面时吞吐尚可 | 读放大、重复页淘汰与 write-ahead 控制弱；每次读取系统调用 |

阶段 1 明确选择显式 Clock pool：复杂度适中，最重要的是能把 pin/脏页/no-steal/write-ahead
规则写清楚并测清楚；后续若基准显示淘汰热点有问题，再评估 LRU-K 或分片锁。

### 5.3 崩溃恢复与提交协议

| 方案 | 代表系统 | 优点 | 缺点 |
|---|---|---|---|
| 独立 WAL + redo-only + no-steal/no-force（本项目 v1） | 教学/自研存储、简化版的 PostgreSQL/SQLite WAL 思路 | 提交只 fsync WAL；恢复只需扫日志重放；实现与测试成本可控；规则清晰 | 不支持 steal，大事务受缓冲池限制；checkpoint 停顿；没有 undo/CLR/并发事务表 |
| Rollback journal | SQLite 默认 DELETE/TRUNCATE journal 模式 | 数据文件即最终状态；读多写少结构简单 | 提交需要写回多页并 fsync；崩溃后要还原旧页；写放大 |
| ARIES：steal/no-force + undo + CLR + fuzzy checkpoint | IBM DB2、SQL Server、PostgreSQL 等成熟数据库恢复理论 | 支持大事务、并发、不强制提交刷页；恢复后可继续处理 | 需要 undo 日志、CLR、事务表、脏页表、分析/重做/撤销三阶段，工程量与边界情况多 |
| Copy-on-write / shadow paging | LMDB、BoltDB、部分 ZFS/Btrfs 思路 | 提交原子切换；天然旧快照；无需 undo | 写放大和空间回收难；长读事务阻止回收；结构强绑定树/文件系统 |
| WAL + 周期性全量 snapshot（无 redo） | 某些简单嵌入式 KV/缓存持久化 | 实现非常直接；恢复只需加载快照 | 两次快照之间的已提交数据会丢；不满足“已返回提交不能丢” |

阶段 1 的验收强调可推理的原子性和最小实现，所以用 redo-only v1；`PLAN.md` 也把
“升级到 steal/no-force + undo + CLR 的 ARIES-lite”列为阶段 1 的进阶替换项，而不是
本阶段硬性要求。

### 5.4 并发与文件互斥

| 方案 | 代表系统 | 优点 | 缺点 |
|---|---|---|---|
| 进程级独占文件锁 + 单写事务（本项目选择） | 嵌入式存储的常见起点（打开即独占） | 无并发冲突、恢复简单；OS 在进程退出时自动释放 | 不支持同进程多写线程；读也不能并发打开；advisory lock 可被绕过 |
| 文件锁 + 页级 latch + 事务锁管理器 | SQLite WAL、PostgreSQL、InnoDB | 支持并发读写；事务隔离级别可控 | 锁顺序、死锁检测、锁升级、并发崩溃恢复等复杂度急剧上升 |
| MVCC + 快照隔离 | SQLite WAL、PostgreSQL、LMDB、Kùzu 事务层 | 读不阻塞写、写不阻塞读；快照与恢复结合紧密 | 版本元数据、垃圾回收/清理、事务 id 与可见性判断复杂；需要并发事务管理 |
| 单进程独占 + 多线程读写锁（无持久化锁） | 部分嵌入库 / 应用自行串行化 | 实现比完整锁管理器小，读可并发 | 无法防止多进程同时写；仍要处理 latch 与崩溃恢复中的并发 |

阶段 6 才会引入 `nodessa-txn` 的锁/MVCC；阶段 1 用标准库文件锁先把“两个进程不能同时
打开同一数据库”这一条验收项固定下来，避免过早引入不成熟的并发设计。

## 6. 测试与验证

实际执行并通过：

```text
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`nodessa-storage` 新增 24 个测试：

- 单元测试（13 个）
  - CRC32C 标准向量、空输入、分段拼接
  - slotted page 10 万次随机插入/删除（记录长度 0–159 字节，包含 `PageFull`、slot 复用、
    compaction 与最终页解析往返）
  - slotted page 空记录不覆盖 live 记录、页满 + 删除后复用 slot
  - 页校验和：翻转页头、slot 区域、数据区、页尾字节都被检测为 `CorruptPage`
  - `proptest`：meta page 编码/解码往返；slotted page 随机操作序列 + 编码/解码往返
  - `proptest`：WAL 帧编码/解码往返（随机 LSN、txn_id、prev_lsn、kind、payload）；
    WAL 尾部撕裂修复与重启后继续追加
  - `proptest`：KV 操作编码/解码往返；超长 key 拒绝
- 集成测试 `tests/storage.rs`（9 个）
  - 无 checkpoint 重启后 KV 仍可读（依赖 WAL 恢复）；覆盖写、删除、空值
  - `abort` 恢复旧状态；崩溃后未提交事务不出现
  - checkpoint 更新 meta、截断 WAL，之后继续写入并重启
  - 数据页被改坏后读取返回 `CorruptPage`
  - WAL 文件追加垃圾尾巴后恢复不丢已提交数据
  - 小 buffer pool 强制淘汰后的数据完整性
  - 文件锁阻止第二个打开者（`DatabaseLocked`）
  - 300 步随机 KV 操作与内存模型对比，期间随机 checkpoint 与重开
  - 独立 WAL API 的 begin/update/commit 追加与扫描
- 崩溃测试 `tests/crash.rs`（2 个，其中父测试默认 2000 轮）
  - 子进程每轮执行随机 1–2 个已提交事务（每事务 1–2 个随机 key/value，含空 value），
    部分轮次执行 abort 事务，定期 checkpoint；随后写 ack 文件、开始未提交事务写入 key，
    打印 `READY` 后被父进程 `kill()` 强杀
  - 父进程每轮重新打开数据库，验证本轮已提交 key 全部存在且值正确、abort 与未提交 key
    全部不存在；每 32 轮换用一个新的数据库文件（避免 2000 轮后页链过长拖慢测试，同时覆盖
    大量独立数据库的创建与恢复），每个库结束时对该库的全部历史 key 做全量核对
  - 通过环境变量 `NODESSA_CRASH_ROUNDS` 可跑短版（例如 200 轮）；CI 可以用短版，默认
    `cargo test` 运行完整 2000 轮（开发机 debug 构建下约 74 秒）

完整 `cargo test --workspace` 通过：共 52 个测试（其中 `nodessa-storage` 新增 24 个）。
崩溃测试与各阶段验收结果记录在 `docs/progress.md`。

## 7. 已知限制与后续工作

- **KV 门面是脚手架**：`Storage` 目前只提供按 key 线性扫描的 KV API；阶段 2 需要在其上
  实现 Catalog、节点表/边表堆文件、邻接存储，不能把 KV API 暴露为查询接口
- **单个 FSM 页容量有限**：约 1012 个数据页后新页无法被 FSM 追踪，插入退化到全链扫描；
  阶段 2 需要分页 FSM 或更合适的数据结构
- **无 undo / steal**：大事务可能因 buffer pool 被未提交脏页占满而返回
  `BufferPoolExhausted`；abort 依赖内存整页快照，事务很大时内存开销高；后续按 PLAN
  进阶项评估 ARIES-lite（undo + CLR + steal/no-force）
- **逻辑 redo 依赖操作幂等**：阶段 2 的记录/页操作变复杂后，需要页级/生理 redo 与按
  `page_lsn` 跳过已应用页的机制
- **单写者、单线程**：`Storage` API 都要求 `&mut self`；并发读写、MVCC、锁管理器留给阶段 6；
  文件锁是 advisory lock，只防协作进程
- **checkpoint 与恢复开销**：checkpoint 同步刷全部脏页与 meta，期间阻塞；恢复重放时间与
  上次 checkpoint 后的 WAL 长度成正比；暂无后台 checkpoint、WAL 分段轮转与归档
- **持久化损坏边界**：页级校验和能检测页损坏；WAL 帧头 magic/长度不在 CRC 内，损坏会被
  当成日志尾；文件扩展/掉电造成的非 4 KB 整数倍文件目前直接报格式错误，尚未做截断修复
- **无压缩、无直接 I/O、无批量预取**：所有页读写都是单页同步 `seek + read/write`
- **阶段 1 未接入 `Session`**：CLI 与 `Session` 仍使用阶段 0 的内存图；阶段 2 才会把
  `nodessa-storage` 接入图数据持久化路径

## 8. 参考资料

- 项目计划：[`PLAN.md`](../../PLAN.md) 阶段 1、第 4 节 DoD、第 5 节测试策略
- 架构决策：[`docs/adr/0004-wal-and-recovery.md`](../adr/0004-wal-and-recovery.md)
- CMU 15-445/645 Database Systems：Buffer Pool、WAL、ARIES 相关讲义
- Alex Petrov, *Database Internals*：第 3–4 章（文件与页布局）、第 11–13 章（日志与恢复）
- Mohan et al., *ARIES: A Transaction Recovery Method Supporting Fine-Granularity Locking and Partial Rollbacks Using Write-Ahead Logging* (1992)
- SQLite *Write-Ahead Logging*：<https://www.sqlite.org/wal.html>
- SQLite *Database File Format*：<https://www.sqlite.org/fileformat2.html>
- LMDB 设计说明：<http://www.lmdb.tech/doc/>；redb：<https://github.com/cberner/redb>
