# 0001 阶段 0 竖切：内存版 CREATE / MATCH 与 CLI 表格输出

- 阶段：0
- 日期：2026-12-30
- 状态：完成
- 相关代码：`crates/nodessa-parser`、`crates/nodessa-executor`、`crates/nodessa-cli`

## 1. 背景与目标

开工前只有 workspace 骨架：`nodessa-types` 有 `Value` / `DataType` / id 类型，其余 crate 只有占位文档，
CLI 能启动 REPL 但任何输入都只打印 `not implemented yet`。

阶段 0 的目标是先走通一条最短的竖线，不追求性能和功能覆盖：

```text
输入 Cypher 文本 → 词法 → AST → 执行 → 结构化结果 → CLI 表格
```

验收标准是：

```text
CREATE (n:Person {name: 'Alice', age: 30})
MATCH (n:Person) RETURN n.name, n.age
```

在 `cargo run -p nodessa-cli` 中输出 `Alice` 和 `30`，且 `cargo test` 全绿。

明确不做：持久化、事务、Planner、关系（边）、`WHERE`、聚合、参数、多语句。这些分别属于后续阶段。

## 2. 完成的功能

### 2.1 查询语言子集

- `CREATE (variable:Label {prop: literal, ...})`
- `MATCH (variable:Label) RETURN variable.prop, ...`
- 字面量：`null`、`true`、`false`、整数、浮点数、单/双引号字符串（支持 `\\`、`\'`、`\"`、`\n`、`\t`）
- 关键字大小写不敏感；标签名、属性名、变量名大小写敏感
- 末尾可选 `;`

### 2.2 库 API

`Session` 是协议无关入口：

```rust
let mut session = Session::new();
session.execute("CREATE (n:Person {name: 'Alice', age: 30})")?;
let result = session.query("MATCH (n:Person) RETURN n.name, n.age")?;
assert_eq!(result.columns, ["n.name", "n.age"]);
assert_eq!(result.rows.len(), 1);
```

- `Session::execute(&mut self, input)`：解析并执行读写语句
- `Session::query(&self, input)`：解析并执行只读语句，遇到写语句返回 `ExecError::NotAQuery`
- `ExecutionResult::{Created, Rows}`：创建节点返回标签和 id，查询返回 `QueryResult { columns, rows }`
- 错误分为 `Parse`、`DuplicateProperty`、`UnknownVariable`、`NotAQuery`

### 2.3 CLI

```text
$ cargo run -q -p nodessa-cli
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

- `nodessa`：逐行 REPL，支持 `.help`、`.exit`、`.quit`；单条语句出错后继续下一行
- `nodessa <FILE>`：逐行执行脚本，跳过空行和 `//` 整行注释；遇到第一个错误时报告 `文件:行号` 并以非零状态退出
- 表格列左对齐，单元格中的换行、回车、制表符转义为 `\n`、`\r`、`\t`，避免破坏表格
- 所有数据都在当前进程内存中，退出即丢失

## 3. 实现过程

### 3.1 词法分析器（`nodessa-parser/src/lexer.rs`）

- 输入 `&str`，输出带字节区间 `Span { start, end }` 的 token 列表，末尾保证有 `Eof`
- 标点逐字符识别；数字支持可选负号、整数和小数；字符串支持转义，未闭合或未知转义返回带 span 的错误
- 词法层不保留关键字：所有单词都是 `Ident`，由 parser 用 `eq_ignore_ascii_case` 判断，这样关键字不占用标识符空间
- 数字负号只在 `-` 后紧跟数字时作为数字一部分；目前没有算术表达式，不会产生歧义

### 3.2 AST 与解析器（`nodessa-parser/src/ast.rs`、`parser.rs`）

- AST 保持最小：`Statement::{Create, Match}`、`CreateNode`、`MatchQuery`、`ReturnItem`、`Literal`
- 每个 token 带 span，`ParseError { message, span }` 定位到出错的 token
- 手写递归下降：先匹配语句关键字，再按各语句的固定结构逐项 `expect`
- 解析入口 `parse_statement` 只接受一条语句，可选吃掉末尾 `;`，其余 token 报 “unexpected trailing input”

### 3.3 执行器与会话（`nodessa-executor`）

- `store.rs`：私有的 `MemoryGraph`
  - `Vec<NodeRecord>` 保存节点，按插入顺序排列
  - 每个节点用 `BTreeMap<String, Value>` 保存属性
  - `MATCH` 通过 `nodes_with_label` 做线性扫描并按标签过滤
  - `insert_node` 返回合成 `NodeId`：把递增序号拆成 `page_id` / `slot_id`，仅用于阶段 0 展示，不代表真实页位置
- `session.rs`
  - `Session::execute`：解析后按 AST 分发到 `create_node` 或 `run_match`
  - `create_node`：先把所有字面量转成 `Value` 并检查重复属性；全部通过后才写入图，避免失败时留下半个节点
  - `run_match`：先检查 `RETURN` 中的变量是否是 `MATCH` 绑定的变量，再生成列名 `变量.属性`，逐节点取属性；属性不存在时返回 `Value::Null`
  - `Session::query` 复用 `run_match`，并显式拒绝 `CREATE`
- 存储结构完全私有，后续替换为真正的页式存储不会破坏公共 `Session` 接口

### 3.4 CLI（`nodessa-cli/src/main.rs`）

- CLI 只依赖 `nodessa-executor` 和 `nodessa-types`，不直接接触 parser 或存储
- REPL 与脚本执行共用 `print_result` / `write_table`
- `print_result` 直接向标准输出句柄写入并返回 `io::Result`，由调用方处理写入失败
- 表格渲染分三步：计算每列显示宽度（按 `chars().count()`）→ 输出表头与分隔线 → 输出每行与行数页脚
- 中文等全角字符未按终端显示宽度计算，是已知的小限制

## 4. 技术优缺点与取舍

### 4.1 手写词法 + 递归下降

**优点**

- 不引入外部 crate，符合阶段 0 核心只用 `std` 的约定
- 每个 token 自带 span，错误位置可控，为阶段 3 的行列号与高亮 snippet 打底
- 对学习而言，能直接体会 token 流、前瞻、递归下降的结构；后续表达式用 Pratt 解析也顺理成章
- 关键字由 parser 识别，加关键字不需要改词法规则

**缺点**

- 语法规则和解析函数需要手工保持同步，规则变多后容易遗漏分支
- 目前没有错误恢复，只报告第一个错误；也没有行/列号，只给出字节位置
- 完整 openCypher 有大量上下文相关语法，手写 parser 的维护成本会随子集扩大而上升；因此阶段 3 要补系统测试，并用 TCK 子集校验

### 4.2 AST 直接解释执行（阶段 0 不经过 Planner）

**优点**

- 用最少代码走通端到端链路，尽早暴露分层和 API 问题
- 执行路径短，调试时从 CLI 输入到内存写入一目了然
- 先固定 `Session` 边界，后续把 Binder/Planner 插在 parser 与 executor 之间时，CLI 不需要改动

**缺点**

- 少量语义检查（变量是否存在、重复属性）暂时放在执行器里，阶段 4 应迁到 Binder
- 没有逻辑计划，无法做选择下推、索引选择或 `EXPLAIN`
- 写法和解释逻辑耦合在 `run_match` / `create_node` 中，继续加 `WHERE`、`ORDER BY` 会很快失控；因此这只适合作为阶段 0 的实现，不应继续叠加语法

### 4.3 内存 `Vec<NodeRecord>` + `BTreeMap` 属性

**优点**

- 实现简单，无外部依赖；`Vec` 保证插入顺序，测试结果确定
- `BTreeMap` 按属性名查找稳定，不需要维护哈希；属性不暴露顺序，不影响输出
- 合成 id 单调递增，便于测试和阅读

**缺点**

- 按标签过滤是 O(N) 全表扫描，无标签索引、属性索引，节点多时退化明显
- 无 schema，不校验属性类型是否一致；同一个属性在不同节点上可以是不同类型
- 无主键约束，可以插入多个同名节点；只有重复属性名被拒绝
- 单线程、无持久化、无并发控制
- 合成 `NodeId` 的页/槽位含义是假的，阶段 2 必须替换

### 4.4 结构化结果与错误分类

**优点**

- CLI 只做展示，不解析错误字符串；未来网络协议或 GUI 可以直接使用 `QueryResult`
- 解析错误与执行错误分开，调用方可以按错误类型决定提示方式或协议错误码

**缺点**

- `ExecError` 目前种类很少，还没有错误码；错误映射到协议时需要补分类
- `QueryResult` 已物化为 `Vec<Vec<Value>>`，不是流式迭代器；大结果集会占内存，阶段 5 再引入算子迭代器

### 4.5 行式 CLI 与手写表格

**优点**

- 无外部依赖，行为可预测，便于端到端测试
- 表格渲染对控制字符做转义，不依赖终端宽度也能对齐 ASCII 数据
- 脚本模式在出错时给出行号并停止，适合当最小测试脚本入口

**缺点**

- 没有 readline、历史、补全和多行输入；一条语句必须在一行内
- 脚本按行切分，不能把一条语句拆成多行，也不支持行尾注释
- 按字符数而不是终端显示宽度对齐，含中文时可能错位
- 没有分页或流式输出

## 5. 同类数据库的其它可选方案及优缺点

### 5.1 查询语言前端

| 方案 | 代表系统 / 工具 | 优点 | 缺点 |
|---|---|---|---|
| 手写词法 + 递归下降（本项目选择） | 本项目；许多教学型引擎和自研 DSL 也采用这种方式 | 无生成代码，错误位置和 AST 形状完全可控，适合学习；便于逐步加入 Pratt 表达式 | 工作量随语法增长；需要自己维护语法一致性与错误恢复 |
| 解析器生成器（LR / LALR / ALL(*)） | Kùzu / LadybugDB 的 Cypher 前端由 ANTLR4 语法文件生成 parser，再转换为内部 AST；SQLite 使用 Lemon 生成 SQL parser；PostgreSQL 使用 Bison/Flex；Neo4j 的语言工具链也维护 ANTLR 的 Cypher 25 语法 | 语法声明紧凑，覆盖完整语言快，成熟工具链能处理复杂冲突 | 需要生成步骤和运行时依赖（ANTLR 通常需要额外工具链）；生成代码难调试；错误消息和 AST 往往还要手写转换层；复杂语法的冲突排查成本高 |
| 解析器组合子 | Rust 生态的 `nom`、`chumsky`，多用于小型 DSL 和原型 | 组合式、类型安全，无生成步骤；小语法写起来快 | 左递归、递归深度和错误恢复需要自己处理；trait 和泛型错误信息较重；大型语言的可维护性不如手写或生成器 |
| PEG / 解析表达式语法 | `pest` 等 | 规则声明式、接近 BNF，易读；适合教学和快速原型 | 有序选择语义容易产生意外；回溯有成本；错误恢复弱；完整 Cypher 的上下文相关部分不顺手 |

阶段 0 选手写路线，是因为当前语法只有两条固定结构，核心诉求是尽快理解“文本如何变成执行器认识的数据”，
同时为阶段 3 的 span、Pratt 表达式和错误恢复留出控制力。若之后要追求完整 openCypher 覆盖，可参考
Kùzu 的做法：用 ANTLR 语法做规范对照或生成前端，再手写一层到内部 AST 的转换，而不是把生成 AST 直接暴露给执行器。

### 5.2 执行模型

| 方案 | 代表系统 | 优点 | 缺点 |
|---|---|---|---|
| AST 直接解释（本项目阶段 0） | 教学型原型、脚本解释器 | 代码最少，端到端最快；适合验证接口 | 语义检查和执行耦合，无法优化；语法一变执行器就变；不适合继续扩展 |
| Binder + 逻辑/物理计划 + 迭代器（Volcano）执行 | PostgreSQL 执行器、Neo4j 的 pipelined Cypher runtime | 解析、绑定、计划、执行职责清晰；算子可组合、可优化、可 `EXPLAIN`；拉取式算子天然支持流式 | 每行一次虚调用/分支，有解释开销；迭代器生命周期、NULL 语义和类型转换细节多 |
| 向量化 / 因子化执行 | Kùzu / LadybugDB、DuckDB（向量化分析引擎） | 按批处理提升缓存局部性；因子化能避免多跳 join 的中间结果爆炸；适合图分析 | 批量大小、NULL 位图、更新和事务交互复杂；实现量远大于行式迭代器 |
| 字节码虚拟机 / 编译执行 | SQLite 的 VDBE 字节码；HyPer / Umbra 等编译查询系统 | 减少逐算子解释开销；编译执行可把表达式和类型特化进机器码 | 字节码设计或编译器工程量大，调试和可移植性成本高；需要先有稳定算子和基准证明热点 |

阶段 0 的直译只用来“走通”，下一步按 PLAN 的顺序：阶段 2–3 先把存储与查询前端做扎实，阶段 4 引入
Binder/逻辑计划，阶段 5 用 `Operator` trait 做行式迭代器，阶段 9 再评估批处理和向量化。JIT 留到基准证明
表达式和算子确实是热点之后（PLAN 第 10.6 节）。

### 5.3 阶段 0 的存储布局

| 方案 | 优点 | 缺点 |
|---|---|---|
| 插入有序 `Vec<NodeRecord>` + 每节点 `BTreeMap`（本项目选择） | 最简单；插入顺序稳定；属性查找稳定；无依赖 | 按标签查找 O(N)；无压缩；无索引；只适合内存原型 |
| `HashMap<Label, Vec<Node>>` | 按标签直接取列表，无需扫描所有节点 | 需要维护标签到列表的映射；删除/更新时要同步；迭代顺序不确定 |
| 按列存储 + CSR 邻接（Kùzu 路线） | 扫描和聚合局部性好，可压缩；邻接遍历不退化到全表扫描；适合大图分析 | 写入和更新复杂；需要 schema、页管理和列编码；远超阶段 0 范围 |

阶段 2 会按 PLAN 用页式堆文件 + 邻接存储替换 `MemoryGraph`，因此这里刻意不把 `MemoryGraph` 暴露到公共 API。

## 6. 测试与验证

实际执行并通过：

```text
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`cargo test --workspace` 共 28 个测试通过：

- `nodessa-types`：3 个（id Display、值类型、NULL）
- `nodessa-parser`：10 个（词法标点/数字/字符串、未闭合字符串 span、非法字符；CREATE、MATCH、大小写与可选分号、缺少冒号、尾随输入、未知关键字）
- `nodessa-executor`：10 个（CREATE 后 MATCH 保序、`execute` 返回行、标签过滤、空结果保留列、缺失属性为 NULL、五类字面量、重复属性拒绝且不写入、未知变量、`query` 拒绝写入、解析错误透传）
- `nodessa-cli` 单元测试：3 个（表格对齐、空结果表头、控制字符转义与复数页脚）
- `nodessa-cli` 端到端测试：2 个（管道输入跑 CREATE→MATCH 并打印表格；脚本错误报告行号并以非零退出）

此外手工在管道 REPL 中验证了验收语句，输出见第 2.3 节。

## 7. 已知限制与后续工作

- 数据只在 `Session` 生命周期内存在，没有落盘与恢复；下一步是阶段 1 的 `Page`、`FileManager`、WAL
- 无 Planner/Binder：语义检查临时放在执行器，阶段 4 迁移；目前未使用 `nodessa-planner` crate
- 不支持 `WHERE`、`ORDER BY`、`LIMIT`、`DISTINCT`、聚合、参数、多语句、关系模式；阶段 3 扩展前端、阶段 5 扩展执行
- `MATCH` 为 O(N) 标签扫描；无主键、schema、索引
- 错误只有字节 span，没有行列号和源码片段；只报告第一个语法错误
- CLI 为行式输入，无历史/补全/多行；脚本不支持行尾注释；中文表格对齐未按终端显示宽度处理
- `NodeId` 是合成编号，不代表物理页位置，阶段 2 会替换

## 8. 参考资料

- 项目计划：[`PLAN.md`](../../PLAN.md) 阶段 0、阶段 1、阶段 3、阶段 5、第 10 节
- Kùzu 官方文档 *Database internals*（Parser 使用 `src/antlr4/Cypher.g4` 生成 ANTLR4 AST 再转换）：<https://docs.kuzudb.com/developer-guide/database-internal>
- SQLite Lemon parser generator：<https://www.sqlite.org/lemon.html>
