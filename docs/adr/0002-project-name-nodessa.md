# ADR 0002：项目命名 NodessaDB

- 状态：接受
- 日期：2026-12-30
- 阶段：0

## 背景

工作区最初以占位名 `gdb` 创建（crate 前缀 `gdb-`、可执行文件 `gdb`）。这个名称既与 GNU Debugger
冲突，也过于通用，不利于检索、发布和长期维护。项目需要一个简短、易拼写、与图/节点相关且不与
现有数据库或软件重名的正式名称。

## 决定

项目与产品命名为 **NodessaDB**（简称 **Nodessa**）：

- 可执行文件：`nodessa`
- Crate 前缀：`nodessa-`（如 `nodessa-types`、`nodessa-parser`、`nodessa-executor`、`nodessa-cli`）
- 仓库地址：<https://github.com/jsdzhang/NodessaDB>
- 工作目录：`D:\work\NodessaDB`

命名依据：

- 取自 `node`（节点）加后缀 `-essa`，读音 /noʊˈdɛsə/，简短、易读易写，与图数据库主题直接相关
- 2026-12-30 检索时，crates.io 上 `nodessa`、`nodessa-types`、`nodessa-parser`、`nodessa-executor`、
  `nodessa-cli`、`nodessa-db` 均未占用；PyPI、npm 上 `nodessa`、`nodessadb` 未占用；GitHub 与公开
  网页未发现同名数据库或软件项目
- 域名可用性尚未核验（检索环境无法完成 DNS 查询）

## 考虑过但否决的名称

| 名称 | 否决原因 |
|---|---|
| Graft / GraftDB | 已有 orbitinghail Graft 存储引擎 crate；GraftDB 已有 2026 年论文及 PyPI/npm 包 |
| CairnDB | PyPI 上已有同名无服务器数据库 |
| SkeinDB | GitHub 上已有同名 Rust 数据库项目 |
| NodusDB | PyPI 上已有同名图/授权项目，另有 nodusgraph.com |
| GraphletDB | 已有 JSON-LD 属性图项目 |
| HyphaeDB / MycelDB | 已有同名 Rust 图/记忆数据库 |
| Jingwei | 已有分布式 RDF 数据服务器（Jingwei / Jingwei+） |
| Arcloom | 已有使用 FalkorDB 的图应用及多家同名公司 |
| Gralix | 已有同名公司 |
| Copse | crates.io 的 `copse` 已被占用，另有 copse-agents、copse.dev |
| Sedge | 与 NethermindEth/sedge、sedge.app 等重名 |
| Norn | crates.io 已占用，另有 Norn-cloud、同名 MCP 服务 |

## 后果

- 工作区 crate 名、模块导入路径、可执行文件名、测试、README、PLAN 与 dev-notes 统一由 `gdb`
  改为 `nodessa`，项目目录迁移到 `D:\work\NodessaDB`
- 后续新增 crate 沿用 `nodessa-` 前缀；`PLAN.md` 中预留的 `nodessa-server`、`nodessa-vector`、
  `nodessa-jit`、`nodessa-dist`、`nodessa-python` 等名称保持同一命名空间
- 对外以 NodessaDB 作为项目/产品全称，以 Nodessa 作为简称与命令名
