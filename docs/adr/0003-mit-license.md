# ADR 0003：采用 MIT 许可证

- 状态：接受
- 日期：2026-12-30
- 阶段：0

## 背景

项目以 MIT 许可证开源，需要确认仓库内的代码、文档与计划使用的依赖没有许可证冲突，
并把许可证信息写进仓库的固定位置。

## 决定

- 项目采用 **MIT** 许可证，根目录放置 `LICENSE`（Copyright (c) 2026 jsdzhang）
- `Cargo.toml` 的 `[workspace.package]` 设置 `license = "MIT"`，各 crate 继承 `license.workspace = true`
- README 增加“许可证”一节；代码与文档均按 MIT 发布

## 当前检查结果（2026-12-30）

- 运行时代码为从零编写，无第三方源码、资源文件、图片或字体；仓库内没有其它许可证声明
- 阶段 0 时 `Cargo.lock` 中只有 workspace 内的 8 个 crate；阶段 1 为了属性测试与崩溃测试临时文件，
  在 `dev-dependencies` 中启用了 `proptest` 与 `tempfile`（均为 MIT OR Apache-2.0），
  它们不进入运行时依赖；核心存储引擎仍只使用 `std` 手写 CRC32C、页缓存与 WAL
- 文档中提及 Kùzu / LadybugDB、Neo4j、SQLite、PostgreSQL、DuckDB 等同类项目仅作事实性
  介绍、对比与参考阅读链接，未复制其代码或大段文本
- `PLAN.md` 中列出的计划依赖均为 MIT 兼容的双许可证：

| Crate | 用途 | 许可证 |
|---|---|---|
| `thiserror` | 错误定义 | MIT OR Apache-2.0 |
| `clap` | CLI 参数解析 | MIT OR Apache-2.0 |
| `crc32c` | 页校验 | MIT OR Apache-2.0 |
| `proptest` | 属性测试 | MIT OR Apache-2.0 |
| `criterion` | 基准测试 | Apache-2.0 OR MIT |
| `tempfile` | 测试临时文件 | MIT OR Apache-2.0 |

## 后续约束

- 新增外部依赖优先选择 MIT 或 MIT/Apache-2.0 双许可；引入 Apache-2.0 代码时保留其许可证与
  NOTICE 要求；避免把 GPL / AGPL / SSPL 等不兼容许可证的代码并入本项目
- 如借用或参考外部实现，只学习思路并独立编写；确需复用代码时须确认来源许可证并保留声明
- 发布 Python 绑定等其它包时，同步声明 MIT 许可证并随包附带 `LICENSE`
