# MemTrace Personal（个人版）文档索引

- 定位：面向个人电脑本地运行的轻量记忆产品（SQLite + FTS5 + 向量检索，无需 PostgreSQL 或 Kubernetes），与 PG Server 共享纯记忆内核与 `.mtrace` 契约；提供单二进制 CLI/HTTP/MCP 与 Tauri 2 桌面薄壳。
- 当前状态：**MP0–MP4 代码与计划全部完成并已提交推送至 GitHub**（个人子工作区测试 46 通过 / 0 失败、1 项性能门禁默认忽略，L4 PG↔Personal 金标互拍在开启互拍门控后 B-1..B-8、C-1/C-2 全部通过）。`v0.1.2` 起 Server 与个人版 MCP 的 `content` 文本块统一由 `memtrace_core::mcp_summary` 渲染为自包含正文/有界完整 JSON（兼容只读 `content` 的千问 APP 等云端客户端）；挂云端 MCP 客户端的方法与排障见 [operations-and-recovery.md §8](./operations-and-recovery.md#8-挂到云端-mcp-客户端常见问题)。
- 外部未验证项（如实保留）：Windows/macOS 安装包在 GitHub runner 上的实际构建产物签名/Apple 公证未配置；跨平台安装包的分发验签以对应 Release 说明为准。

| 主题 | 文档 |
|---|---|
| 架构与内核方案（MP0–MP1） | [01-architecture-and-kernel-plan.md](./01-architecture-and-kernel-plan.md) |
| 产品 UX、MCP 与本地安全方案（MP2） | [02-product-ux-mcp-security-plan.md](./02-product-ux-mcp-security-plan.md) |
| 迁移、互通与开发计划（MP3） | [03-development-plan.md](./03-development-plan.md) |
| 性能基准报告（MP4，2GB 硬隔离实测） | [04-performance-benchmark-report.md](./04-performance-benchmark-report.md) |
| 运维、备份恢复与升级手册 | [operations-and-recovery.md](./operations-and-recovery.md) |
| 发布说明模板与产物命名规范 | [release-notes-template.md](./release-notes-template.md) |
| MP0–MP4 阶段原始实施与测试记录归档 | [milestone-history.md](./milestone-history.md) |

## 快速运行个人版（本地二进制）

以下命令均经真实二进制验证：

```bash
# 可选但推荐：先构建内嵌 Web UI（不构建也能编译和跑 MCP/CLI，但内置网页界面无静态资源）
# (cd web/personal && npm ci --no-audit --no-fund && npm run build)

# 个人版是独立子工作区，默认 target 目录在 crates/memtrace-personal/target（不是根 ./target）
cargo build --manifest-path crates/memtrace-personal/Cargo.toml --release --locked
BIN=./crates/memtrace-personal/target/release/memtrace-personal   # Windows 下为 memtrace-personal.exe

# 初始化本地库（也可加 --data-dir 指定目录，--data-dir 在子命令前后均可）
$BIN --data-dir /tmp/mt-personal-demo init
$BIN --data-dir /tmp/mt-personal-demo doctor

# 挂到本机 AI 宿主（Claude Code / Cursor 等）的 stdio 配置：
# command: 指向 memtrace-personal 可执行文件绝对路径
# args: ["--data-dir", "/path/to/data", "mcp", "--stdio"]
```

也可以直接由界面一键生成并代写宿主配置（自动 `.bak` 备份、内嵌 stdio 自检）：运行 `$BIN --data-dir <目录> serve` 后打开终端打印的一次性 `#t=` 配对链接即可。注意：个人版 `mcp --stdio` 由 MCP 宿主拉起并发送 `initialize` 后进入正常会话，直接向 stdin 写入空行再关闭 EOF 会因缺少 `initialize` 而以非零码退出，属预期协议行为。

> 方案概览、OD-P1–OD-P6 决策背景与早期图文构建说明已并入 [milestone-history.md](./milestone-history.md) 归档；日常备份、升级、迁移与排障请优先查 [operations-and-recovery.md](./operations-and-recovery.md)。
