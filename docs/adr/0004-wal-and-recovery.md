# ADR 0004：页格式、WAL 与恢复 v1

- 状态：接受
- 日期：2026-12-30
- 阶段：1

## 背景

阶段 1 需要让 `nodessa-storage` 成为一个“能持久化、掉电不丢、可恢复”的页式存储层，
为阶段 2 的堆文件、邻接存储、Catalog 以及阶段 6 的 ACID 事务打底。

约束与目标：

- 只用 `std` 与 workspace 内 crate 实现核心逻辑（`proptest`、`tempfile` 仅用于测试）
- 单文件数据库 + 独立 WAL 文件；嵌入式场景，无服务端进程
- 固定 4 KB 页，页校验和能检测损坏
- 一条清晰的提交与崩溃恢复语义：`commit` 返回即持久，未提交的数据在崩溃后不出现
- 先做简单、可验证的 v1；ARIES 的 undo + CLR 与 steal 留作后续增强

阶段 2 会在此之上继续加节点表、边表、邻接页，因此页头与文件标识需要现在就冻结版本号。

## 备选方案

1. **单文件 + 独立 WAL（本项目选择，SQLite / PostgreSQL 风格）**
   - 数据文件按 4 KB 页读写，WAL 追加 `begin/update/commit/abort/checkpoint` 帧
   - 恢复只需重放 WAL 中的 redo 记录，必要时再考虑 undo
   - 优点：日志顺序写，提交只 fsync WAL；页写入可以延迟；崩溃语义容易推理
   - 缺点：需要自己维护 page LSN、WAL 截断、checkpoint 顺序与写入者单线程约束
2. **Rollback journal（SQLite 传统模式）**
   - 修改页前把旧页备份到 journal，提交时写回数据文件并删除 journal
   - 优点：数据文件就是最终状态，读多写少时结构直观
   - 缺点：提交时需要随机写多页并 fsync，写放大高；崩溃恢复要还原旧页
3. **ARIES：（steal/no-force + undo + CLR + fuzzy checkpoint）**
   - 允许未提交脏页落盘，恢复时按 analysis/redo/undo 三阶段处理
   - 优点：事务大小不受 buffer pool 容量限制，可以支持大事务与并发
   - 缺点：需要 undo 日志、CLR、事务表、脏页表、模糊 checkpoint，复杂度远超阶段 1
4. **Copy-on-write / Append-only B+Tree（LMDB、BoltDB、redb 一类）**
   - 提交时写新的页副本，根页原子切换；旧读者靠快照继续读
   - 优点：天然 MVCC/快照，崩溃后只需选择有效的根
   - 缺点：写放大、空间回收/GC 复杂，需要一棵树才能组织记录；本阶段要的是通用页与堆文件基础
5. **直接 mmap + 依赖操作系统回写**
   - 优点：读路径零拷贝，实现看似最短
   - 缺点：落盘顺序无法由本进程控制（`msync` 与写顺序细节依平台），难以满足教学与测试中对
     write-ahead 规则的明确验证；还引入 `unsafe`/平台细节，与 workspace lint 冲突

## 决定

采用方案 1，并明确以下 v1 语义：

### 页与文件格式（版本 1）

- 页大小固定 4096 字节；page 0 为 meta page，其余页按 page_id 线性寻址
- 页头 24 字节：`page_type (u8)`、保留字节、`count (u16)`、`page_id (u32)`、
  `page_lsn (u64)`、`checksum (u32)`、`next_page (u32)`；所有整数小端序
- 校验和：从零实现的 CRC32C（Castagnoli），覆盖除 checksum 字段自身外的整页；
  校验和放在页头，不依赖外部 crate
- 页类型：
  - `Meta`（page 0）：magic `NODESSA\0`、版本、页大小、checkpoint LSN、根页号、
    free-space map 页号、下一个 txn_id、下一个 page_id
  - `Slotted`：页头后是 slot 目录（`offset: u16, len: u16`），变长记录从页尾向下增长；
    删除只把 slot 置零，空间不够时页内 compact 整理空洞；slot 会被复用
  - `FreeSpaceMap`：按 `page_id` 排序的 `(page_id: u32, free_bytes: u16)` 条目，
    供插入时快速找候选页；表满时退化为扫描 slotted 页链
- 数据页之间用 `next_page` 串成单链表，`meta.root_page` 指向链头；阶段 2 会用真正的
  Catalog / 堆文件替换这个极简 KV 组织方式

### WAL 与事务

- WAL 帧：`magic (u32)` + `body_len (u32)` + body + CRC32C(body)；body 包含
  `lsn (u64)`、`txn_id (u64)`、`prev_lsn (u64)`、`kind (u8)`、`payload_len (u32)`、payload
- 记录类型：`Begin`、`Update`、`Commit`、`Abort`、`Checkpoint`；Update 的 payload 是
  KV 操作（put/delete），阶段 2 起会换成页级/记录级 redo 格式
- LSN 单调递增，跨 checkpoint 与重启不回退；`txn_id` 重启后取 WAL 中最大值 + 1，避免复用
- 每个页头记录最后一次修改它的 WAL LSN（`page_lsn`）；`WAL` 跟踪 `flushed_lsn`
- **Write-ahead 规则**：脏页写回数据文件前必须 `flushed_lsn >= page_lsn`，否则先 fsync WAL；
  页缓存/淘汰路径与 checkpoint 都走同一检查
- **提交语义**：`commit` 追加 `Commit` 记录并 fsync WAL 后才返回；数据页允许仍是内存脏页
  （no-force），提交后的脏页可被淘汰，淘汰前遵守 write-ahead 规则
- **No-steal**：当前事务修改/创建的页在 buffer pool 中标记为 uncommitted，事务结束前不允许
  淘汰；因此未提交数据不会进入数据文件，恢复只需要 redo，不需要 undo
- `abort`：按事务内保存的旧页镜像与旧 meta 在内存中回滚，并追加 `Abort` 记录；新分配的页直接从
  pool 移除，`next_page_id` 恢复
- 单写事务：阶段 1 一次只允许一个活动事务（`TransactionActive`），读路径能看到本事务的修改

### 恢复 v1

- 打开数据库时读取 meta page 得到 `checkpoint_lsn`，扫描 WAL：
  - 解析到首个损坏/不完整/未知帧为止，并把 WAL 截断到最后一个有效帧末尾（吞掉撕裂的尾帧）
  - 只重放 `lsn > checkpoint_lsn` 且对应事务存在 `Commit` 记录的 `Update`
  - 没有 `Commit` 的记录（包括只有 `Begin`/部分 `Update` 的事务、`Abort` 事务）全部忽略
- 重放是幂等的：put 采用“先删旧记录再插入”，delete 不存在则无操作；因此在 checkpoint
  写到一半崩溃、数据页已经部分刷新的场景下重复重放仍然得到同一逻辑状态
- 提交点完全由 `Commit` 记录的完整性（CRC32C）决定：半写的 commit 帧会被截断，视为未提交

### Checkpoint

顺序固定为：

1. 要求当前没有活动事务
2. `flush_all`：按 write-ahead 规则刷出所有脏页并 fsync 数据文件
3. 追加 `Checkpoint` 记录并 fsync WAL
4. 重写 meta page（更新 `checkpoint_lsn`、`next_txn_id`、`next_page_id` 等）并 fsync 数据文件
5. 清空/截断 WAL 文件；LSN 继续单调递增

任何一步崩溃，重启后要么从旧 checkpoint 重放 WAL（此时更新已刷盘，重放幂等），
要么看到新 meta 且 WAL 中已无待重放记录。

### 文件锁

- 打开数据库文件时使用 `std::fs::File::try_lock()` 获取独占 advisory lock；锁随文件句柄在
  drop 或进程退出时释放；第二个进程/句柄打开同一数据库返回 `DatabaseLocked`
- 该锁只保护单进程访问同一数据库；阶段 6 的并发事务与锁管理是另一层问题

### 存储层的 KV 门面

阶段 1 的验收需要一个“给 key/value，重启后可读”的独立测试，而阶段 2 的图模型尚未实现，
因此在 `Storage` 上提供一个很小的 KV 门面（`begin/commit/abort/put/delete/get/set/checkpoint`）。
它只用于验证存储引擎、崩溃恢复与页管理，不是对外查询 API，阶段 2 会由节点表/边表/Catalog
替换其上层组织。

## 后果

- 提交路径只顺序追加并 fsync WAL，不强制刷数据页；写延迟可控，读取已提交但未 checkpoint 的
  数据需要先经过恢复重放
- 单写者 + 进程级独占锁，天然排除并发写冲突，但也意味着阶段 1 不支持多线程并发写；
  阶段 6 需要引入锁/MVCC 和真正的日志管理
- No-steal 意味着一个事务能弄脏的页数不能超过 buffer pool 容量（且 checkpoint 不能在事务中
  进行）；阶段 1 的测试用小事务规避，大事务要等 ARIES-lite 的 steal + undo/CLR
- 恢复是 redo-only，没有 undo 日志、事务表、脏页表与 fuzzy checkpoint；崩溃后重放时间与
  自上次 checkpoint 以来的 WAL 长度成正比，checkpoint 会带来短暂停顿
- 恢复重放依赖逻辑操作（KV put/delete）的幂等性，这是一种简单实现；阶段 2 换成页级 redo
  后需要用 page LSN 判断页是否已经包含该记录来保持幂等
- 页格式与 meta 版本号从 1 开始冻结；后续改布局需要提升版本或声明 0.x 不兼容

## 何时重新评估

- 阶段 6 引入并发事务、大事务或需要在线热备时：评估升级到 steal/no-force + undo + CLR 的
  ARIES-lite、k-way 或 fuzzy checkpoint
- 阶段 2 引入堆文件/邻接页后，如果 WAL 逻辑记录无法覆盖页级重做，改为物理/生理 redo 并
  以页 LSN 去重
- WAL 截断与 checkpoint 若出现明显停顿或写放大，再评估环形 WAL、分段日志与后台 checkpoint
- 数据文件规模跨过单文件可管理范围、或需要快照读时，再评估多文件表空间与 copy-on-write 方案
