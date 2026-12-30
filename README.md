# NodessaDB

NodessaDB（简称 Nodessa）是一个从零开发的嵌入式属性图数据库（学习 / 研究项目），仓库地址
<https://github.com/jsdzhang/NodessaDB>。当前进度：**阶段 0 竖切已跑通**——
手写解析器、内存版 `CREATE` / `MATCH`、`Session` API 和 CLI 表格输出；尚未实现持久化存储、事务与规划器。

完整开发计划见 [`PLAN.md`](PLAN.md)，扩展方向路线见 [`docs/backlog.md`](docs/backlog.md)，
命名决定见 [ADR 0002](docs/adr/0002-project-name-nodessa.md)，许可证见下文“许可证”一节。

## 快速开始

```bash
cargo run -q -p nodessa-cli
```

```text
nodessa 0.0.1 - type .help for commands, .exit to quit
nodessa> CREATE (n:Person {name: 'Alice', age: 30})
Created 1 node `Person` (node(0:0:0))
nodessa> MATCH (n:Person) RETURN n.name, n.age
| n.name | n.age |
|--------|-------|
| Alice  | 30    |
(1 row)
nodessa>
```

也可以执行逐行脚本：

```bash
cargo run -q -p nodessa-cli -- path/to/script.cypher
```

阶段 0 的数据只存在当前进程的内存里，退出即丢失。目前支持的语法：

- `CREATE (n:Label {prop: literal, ...})`
- `MATCH (n:Label) RETURN n.prop, ...`
- 字面量：单/双引号字符串、整数、浮点数、`true`、`false`、`null`；关键字大小写不敏感，语句末尾可带 `;`

## 常用命令

```bash
cargo build
cargo run -p nodessa-cli          # 启动 REPL，输入 .exit 退出
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

## Workspace 结构

| Crate | 职责 | 当前状态 |
|---|---|---|
| `nodessa-types` | `Value`、`DataType`、`NodeId` / `EdgeId` / `TableId` | 最小实现 + 单元测试 |
| `nodessa-parser` | 词法、AST、手写递归下降解析器（阶段 3 扩展完整前端） | 阶段 0 子集：`CREATE` / `MATCH` + span 错误 |
| `nodessa-planner` | Binder、逻辑计划、优化器、`EXPLAIN`（阶段 4） | 占位 |
| `nodessa-executor` | 表达式、算子、聚合、`Session` API（阶段 5） | 阶段 0：内存图、`Session::{execute, query}`、结构化结果 |
| `nodessa-storage` | 页式存储、Buffer Pool、WAL、恢复、堆文件（阶段 1–2） | 占位 |
| `nodessa-txn` | 事务管理、锁、`ReadView` / MVCC（阶段 6） | 占位 |
| `nodessa-index` | 邻接索引、B-Tree 属性索引（阶段 2、7） | 占位 |
| `nodessa-cli` | `nodessa` 可执行文件：REPL + 脚本入口 | 已接入 `Session`，打印表格结果 |

后续扩展 crate（`nodessa-server`、`nodessa-vector`、`nodessa-jit`、`nodessa-dist`）不在 v0.1 创建，
接口约定见 `PLAN.md` 第 1 节“为扩展预留的接缝”。

## 设计约定（阶段 0）

- 核心 crate 不引入外部依赖，目前只使用 `std` 与 workspace 内 crate；外部依赖需要理由（见 `PLAN.md` 第 0 节）
- 禁止 `unsafe`（workspace lint 已设置 `unsafe_code = "forbid"`）
- 所有语句从 `Session` API 进入，CLI 只是前端
- `Session::execute` 接受读写语句，`Session::query` 只接受只读语句；读路径面向单个 `ReadView` / 快照设计
- 阶段 0 由 `Session` 把 AST 直接交给执行器；Planner 在阶段 4 接入，届时语义检查移入 Binder

## 架构决策记录

- [ADR 0001：嵌入式、强类型属性图作为起点](docs/adr/0001-embedded-typed-property-graph.md)
- [ADR 0002：项目命名 NodessaDB](docs/adr/0002-project-name-nodessa.md)
- [ADR 0003：采用 MIT 许可证](docs/adr/0003-mit-license.md)

## 许可证

本项目采用 [MIT 许可证](LICENSE)，Copyright (c) 2026 jsdzhang。代码与文档均按 MIT 许可证发布。

## 开发笔记

每完成一个功能，在 `docs/dev-notes/` 新增一篇编号笔记，记录实现过程、完成的功能、技术优缺点，
以及同类数据库的其它可选方案及优缺点，并更新 [`docs/dev-notes/README.md`](docs/dev-notes/README.md) 的索引。

- [0001 阶段 0 竖切：内存版 CREATE / MATCH 与 CLI 表格输出](docs/dev-notes/0001-stage0-vertical-slice.md)
