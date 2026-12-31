# 参与贡献 MemTrace

感谢关注 MemTrace！我们欢迎 Issue、文档改进和 Pull Request（PR）。本文说明开发环境搭建、可复现的测试方法、依赖与迁移安全约束，以及仓库统一的文档撰写规范。

## 提问、反馈与 PR 政策

- **提问与讨论**：在 GitHub Issues 提交问题（附复现步骤、配置、日志与期望行为）：https://github.com/onwardever/MemTrace/issues 。提交前请先搜索是否已有相同 Issue。
- **PR 政策**：接受 PR。建议先从 Issue 沟通较大的设计变更，再 fork 分支开发、向 `main` 提 PR。
- **安全漏洞**：请勿在公开 Issue 披露可利用的安全漏洞细节，优先通过 GitHub 私有安全报告入口提交：https://github.com/onwardever/MemTrace/security/advisories/new 。
- **行为约定**：相互尊重、对事不对人；评审聚焦正确性、数据安全与可验证证据。

## 分支与提交规范

- 从 `main` 拉功能分支：`feat/<topic>`、`fix/<topic>`、`docs/<topic>`、`test/<topic>`。
- Commit message 遵循仓库现有的 **Conventional Commits** 风格（如 `feat: ...`、`fix: ...`、`docs: ...`），标题简明说明改动意图，正文写清为什么改与如何验证。
- **不要提交**：`.env`、真实密码/令牌、私钥 PEM、`data/` 本地数据、`target/` 编译产物、`node_modules/`、`dist/` 构建产物、PG 扩展 vendor 源码 tarball（由 `scripts/fetch-vendor.sh` 下载并校验 SHA-256）。
- 文档与代码行为同步修改：改了接口参数、环境变量、部署清单或工具描述，必须在同一个 PR 里更新对应参考文档和 JSON Schema/示例（详见文末文档规范）。

## 开发环境依赖

- **Rust ≥ 1.88**（`rust-version = "1.88"`；安装 `clippy`、`rustfmt` 组件）。
- **Docker Engine 与 Docker Compose v2**（源码编译 PG17/18 测试镜像与运行集成测试需要）。
- **Python ≥ 3.10**：`validate_docs.py` 只用标准库；`validate-deployments.py` 和大多数演练脚本需要 `pyyaml`（以及相应测试脚本用到的标准 HTTP/JSON 能力）。
- **Node.js ≥ 20 与 npm**：TypeScript SDK 测试与 `web/console`、`web/personal` 前端构建/单测需要。

## 测试拓扑与容器隔离须知（重要）

MemTrace 的 PostgreSQL 集成测试**不是**通过修改 `DATABASE_URL` 指向任意库来跑的，而是按测试基础设施命名在 Docker 网络内直接连接固定主机名：

- `crates/memtrace-server/tests/common/mod.rs` 中 `PG17_HOST = "memtrace-pg17"`、`PG18_HOST = "memtrace-pg18"`，连接地址形如 `postgres://postgres:postgres@<host>:5432/postgres`；测试会为每个用例新建独立数据库 `mt_it_<random>`。
- 迁移/OCI 测试访问 `memtrace-zot:5000`（`pg_transfer.rs`）；S3 共享存储测试访问 `http://memtrace-minio:9000`（账号 `minioadmin` / 密码 `minioadmin123`，见 `pg_transfer_shared.rs`）。注意：MinIO CE 公共镜像已改为需登录拉取，因此测试基础设施统一用公开 GHCR 上固定版本的 **RustFS 1.1.0**（`ghcr.io/rustfs/rustfs:1.1.0`）提供兼容 S3 端点，容器仍命名为 `memtrace-minio` 以兼容测试连接常量。
- **绝不要把这些测试容器名指向你正在使用的业务 PostgreSQL**，测试会创建/删除测试数据库并执行 DDL 与角色变更。始终在隔离 Docker 网络（如 `mt-ci`）与一次性容器里跑。

## 与 CI 一致的本地全量验证（推荐路径）

下面命令与 `.github/workflows/ci.yml` 的 `rust-checks` 流程一致。执行前先确认 `docker ps -a` 中没有同名的已有容器，避免误删你自己的环境：

```bash
set -euo pipefail

# 0. 下载并 SHA-256 校验 pgvector / pg_textsearch 源码 tarball（不入 Git，但 Docker 构建需要）
bash scripts/fetch-vendor.sh

# 1. 构建 PG17 / PG18 测试镜像（源码编译 pgvector 1.0.0 + pg_textsearch 1.7.0，首次约数分钟）
docker build -f deploy/docker/Dockerfile.postgres --build-arg PG_BASE=public.ecr.aws/docker/library/postgres:17 --build-arg PG_MAJOR=17 -t memtrace/pg:17 .
docker build -f deploy/docker/Dockerfile.postgres --build-arg PG_BASE=public.ecr.aws/docker/library/postgres:18 --build-arg PG_MAJOR=18 -t memtrace/pg:18 .

# 2. 起隔离测试网络与 4 个测试依赖容器
docker network create mt-ci
docker run -d --name memtrace-pg17 --network mt-ci -p 127.0.0.1:15417:5432 \
  -e POSTGRES_PASSWORD=postgres memtrace/pg:17 \
  -c shared_preload_libraries=pg_textsearch,pg_stat_statements -c max_connections=300
docker run -d --name memtrace-pg18 --network mt-ci \
  -e POSTGRES_PASSWORD=postgres memtrace/pg:18 \
  -c shared_preload_libraries=pg_textsearch,pg_stat_statements -c max_connections=300
docker run -d --name memtrace-zot --network mt-ci ghcr.io/project-zot/zot:v2.1.23 serve /etc/zot/config.json
# 注：MinIO CE 官方镜像已改为需登录拉取，测试用公开 GHCR 的 RustFS S3 兼容存储（仍命名 memtrace-minio、监听 9000）
docker run -d --name memtrace-minio --network mt-ci -p 127.0.0.1:19000:9000 \
  -e RUSTFS_ACCESS_KEY=minioadmin -e RUSTFS_SECRET_KEY=minioadmin123 \
  -e MINIO_ROOT_USER=minioadmin -e MINIO_ROOT_PASSWORD=minioadmin123 \
  ghcr.io/rustfs/rustfs:1.1.0

# 3. 构建带 Rust/Python/编译链的开发容器镜像（deploy/docker/Dockerfile.rust-dev）
docker build -f deploy/docker/Dockerfile.rust-dev -t memtrace/rust-dev:ci .

# 4. 在接入 mt-ci 的构建容器里跑一键验证脚本（release 构建、clippy、主区与个人区测试、migrate/doctor/keygen 冒烟、部署校验）
docker run --rm --network mt-ci \
  -v "$PWD:/work" -w /work \
  -e CARGO_HTTP_MULTIPLEXING=false -e CARGO_BUILD_JOBS=4 \
  -e SKIP_DEPLOY_VALIDATE=1 -e TEST_THREADS=4 \
  -e RUST_LOG=warn \
  memtrace/rust-dev:ci bash -c 'bash scripts/verify-all.sh'

# 5. 跑完清理测试容器与网络（只删上面刚建的这 4 个测试容器）
docker rm -fv memtrace-pg17 memtrace-pg18 memtrace-zot memtrace-minio
docker network rm mt-ci
```

> 磁盘较小（如标准 CI runner 磁盘接近满）时，建议在测试容器环境变量中设置 `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0`（本项目 CI 也如此配置，可省去十几 GB 的调试符号与增量缓存），且不必重复执行 `cargo build --workspace`（`verify-all.sh` 会执行 release 构建与全量测试编译）。

关于 `scripts/verify-all.sh` 的环境变量：`TEST_THREADS` 控制测试线程数（默认 4），`SKIP_DEPLOY_VALIDATE=1` 跳过宿主 `validate-deployments.py`（在精简 Rust 构建容器内没有 docker compose 时很有用）。注意脚本里导出的 `MEMTRACE_TEST_PG17_HOST`/`MEMTRACE_TEST_PG18_HOST` 只影响 `verify-all.sh` 末尾的 CLI 冒烟库连接，不改变集成测试代码 `common/mod.rs` 中写死的 `PG17_HOST`/`PG18_HOST` 常量。

## 常用单项检查命令

在你已经起好 `mt-ci` 网络及测试容器的前提下（Rust 命令在挂载仓库的构建容器内运行，去掉代理环境变量避免回环请求走代理）：

### Rust 主工作区

```bash
cargo build --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace --no-fail-fast -- --test-threads=4
# 快速跑纯单元测试（不需要 PG）：
cargo test --locked -p memtrace-core -p memtrace-bundle --lib --tests
```

### 个人版独立工作区（`crates/memtrace-personal`）

个人版因 `rusqlite` 所需 SQLite 版本与主区 `sqlx` 的 `libsqlite3-sys` `links` 唯一性约束冲突，设为独立子工作区（根 `Cargo.toml` `exclude`），**必须单独跑**：

```bash
cargo clippy --manifest-path crates/memtrace-personal/Cargo.toml --all-targets --locked -- -D warnings
cargo test --manifest-path crates/memtrace-personal/Cargo.toml --locked --no-fail-fast

# L4 PG ↔ Personal 金标互拍（开启 MEMTRACE_PG_INTEROP=1 的真实对拍，自动起一次性 PG 并清理，断言不静默 skip）：
python scripts/test-personal-interop.py --mode builder
# 在没有 memtrace-mp0-builder 容器的 CI/原生 Linux 环境使用：--mode native
```

### CLI 进程级冒烟与 SDK 测试

SDK 集成测试需要一个监听在 `MEMTRACE_TEST_URL`（默认 `http://127.0.0.1:18766`）、`MEMTRACE_BEARER_TOKEN` 等于 `MEMTRACE_TEST_TOKEN`（默认 `sdk-owner-token-abcdef1234567890`）的真实 `memtrace serve` 进程。CI 标准做法（见 `ci.yml`）：

```bash
export DATABASE_URL="postgres://postgres:postgres@127.0.0.1:15417/mt_sdk_ci"
./target/release/memtrace migrate
./target/release/memtrace doctor

export MEMTRACE_LISTEN=127.0.0.1:18766
export MEMTRACE_PUBLIC_BASE_URL=http://127.0.0.1:18766
export MEMTRACE_BEARER_TOKEN=sdk-owner-token-abcdef1234567890
export MEMTRACE_DATA_DIR=/tmp/mt-sdk-ci-data
./target/release/memtrace serve --listen 127.0.0.1:18766 &
PID=$!
trap 'kill "$PID" 2>/dev/null || true' EXIT

until curl -fsS http://127.0.0.1:18766/healthz >/dev/null 2>&1; do sleep 1; done

export MEMTRACE_TEST_URL=http://127.0.0.1:18766
export MEMTRACE_TEST_TOKEN=sdk-owner-token-abcdef1234567890
PYTHONPATH=sdk/python python -m unittest discover -s sdk/python/tests -v
node --test sdk/typescript/test/memtrace.test.mjs sdk/typescript/test/retry.test.mjs

# 另可跑 CLI 全流程冒烟（keygen/migrate/doctor/serve/space/token/mount/transfer/mcp）：
python3 scripts/smoke_cli_e2e.py
```

### 前端与 TypeScript 声明检查

```bash
# Web 管理控制台：
(cd web/console && npm ci --no-audit --no-fund && npm run typecheck && npm test && npm run build)
# 个人版本地 Web UI：
(cd web/personal && npm ci --no-audit --no-fund && npm run typecheck && npm test && npm run build)

# SDK TypeScript 严格声明检查：
npx -y -p typescript@5.9.3 tsc --noEmit --strict --target es2022 --module nodenext --moduleResolution nodenext sdk/typescript/memtrace.d.ts sdk/typescript/memtrace.d.mts
```

### 供应链审计与静态门禁

```bash
# 需要访问在线 advisories 漏洞库（有代理时只给本条命令设代理，不要全局 export 给测试跑）：
cargo-deny check advisories licenses bans sources
(cd crates/memtrace-personal && cargo-deny check advisories licenses bans sources)

# 部署清单、配置样例、脚本 AST 与 CI YAML 校验：
python3 scripts/validate-deployments.py
# 文档相对链接、标题锚点与 README 结构规范校验（纯标准库）：
python3 scripts/validate_docs.py
```

## 依赖、锁文件与迁移安全约束

这些约束有专门的安全/兼容性原因，修改前请先理解背景：

1. **依赖版本与通配符**：`rmcp` 精确钉版 `=3.17.0`（协议行为强相关）；workspace 内部 `path` 依赖全部显式声明 `version = "0.1.0"`（杜绝 `version="*"` 通配与 `bans.wildcards` 告警）。提交 `Cargo.lock` 时保持可复现构建（日常 CI/脚本使用 `--locked`）。
2. **`parquet` 安全钉版**：`parquet` 固定在 `57.3.3`（连带 `thrift >= 0.23`），用于修复 `RUSTSEC-2026-0595` 与 `RUSTSEC-2026-0435`；不要降级回未修复版本。`validate-deployments.py` 会对 `Cargo.toml` 与 `Cargo.lock` 做精确断言。
3. **`cargo-deny` 规则**：`deny.toml` 使用 `version = 2` 许可证白名单（只允许实际用到的宽松许可证；GPL/AGPL/SSPL/`BUSL-1.1`/LGPL 等未列许可证一律拒绝），`bans` 禁 `paradedb`，`sources` 仅放行官方 crates.io 且禁未知 git/registry。`[advisories]` 开启 `unmaintained = "workspace"`、`unsound = "all"`，仅保留两条文档化的窄 `ignore`：`RUSTSEC-2026-0543`（上游暂无修复版本的 chrono 无人维护提示）与 `RUSTSEC-2026-0620`（仅影响 nightly `avx512ifma/avx512vl` 后端；本项目用 stable rustc、默认非 AVX-512 特性，CI `security-audit` 有专门前置断言检查目标环境不触发）。新增 `ignore` 必须写明不可修复/不可触发证据并同步静态检查。
4. **数据库迁移只增不改**：`migrations/0001` 到 `0007` 已发布并被远端与存量库记录到 `_memtrace_migrations` 版本表，**不要修改已有迁移文件的内容**（否则新旧库 schema 漂移且不会重放）。新增 schema/索引/授权变更请新建递增编号文件（如 `0008_<topic>.sql`），并注册进 `crates/memtrace-store/src/pool.rs` 的 `ALL_MIGRATIONS`。已迁移库的 `all_migrations_applied` 预检确保非超级用户运行期不需要 DDL 权限。
5. **非超级用户权限模型**：运行期应用以 `memtrace_service`（非超级用户，成员属 `NOBYPASSRLS memtrace_app`）连接，数据面连接执行 `SET ROLE memtrace_app` 并注入事务级 HMAC 票据 `app.authz_ticket`。修改权限、角色、RLS 策略或授权迁移时必须验证 `memtrace_service` 直连与 `doctor` 17/17 仍通过。`PgBouncer` 只能使用 **session pooling**（事务级 `SET LOCAL`/`SET ROLE` 与 GUC 会话状态不兼容 transaction pooling）。
6. **迁移契约稳定**：`memtrace-mtrace` / `transfer.rs` 的 `.mtrace` 语义是 Server 与个人版共享契约；修改记录格式或 manifest 字段必须同步 `spec/jsonschema/`、`memtrace-bundle` 校验与 L4 金标互拍测试（`python scripts/test-personal-interop.py`），不能只改一端。

## 文档编写与维护规范

本仓库文档以两份公开规范为基准，并参考同类基础设施项目（Qdrant、Mem0）的 README 组织方式：

- **Standard README**（章节顺序与 README 组成规范）：https://github.com/RichardLitt/standard-readme/blob/main/spec.md
- **Diátaxis**（按用户目标区分文档类型的信息架构框架）：https://diataxis.fr/
- 同类项目参考：[Qdrant README](https://github.com/qdrant/qdrant)、[Mem0 README](https://github.com/mem0ai/mem0)（短描述 + 徽章 + 形态对比表 + 极简可复制快速上手 + 文档与客户端导航）。

### 1. Diátaxis 文档类型纯度

写新页面前先确定它是哪一类，并把导航放进 [`docs/README.md`](docs/README.md) 对应分区；**不要在同一页混杂所有类型**：

| 类型 | 回答用户的问题 | 写法要点（应该做 / 避免做） | 本仓库落点示例 |
|---|---|---|---|
| Tutorial（教程） | “带我第一次把它跑起来” | 面向学习者的受控路径，步骤少而连续、每步有预期结果；**避免**讲内部实现取舍或列参数全集 | 根 `README.md` 的「安装」「使用」首次成功路径 |
| How-to（操作指南） | “我要完成某个具体任务” | 目标导向的配方与步骤，写明前置权限/条件、命令、预期返回与常见错误处理；**避免**写成概念论文 | `docs/guides/`、`docs/runbooks/`、`deploy/*/README.md` |
| Reference（参考） | “某个参数/字段/枚举到底是什么” | 精确、完整、查表式；默认值、单位、取值枚举、必填/可选逐一对齐 Schema/源码；**避免**夹杂故事和长篇原理 | `docs/reference/`、`spec/jsonschema/` |
| Explanation（原理解释） | “为什么这样设计，权衡是什么” | 讲背景、约束、备选方案与否决原因、不变量；可给概念图；**避免**塞大段逐步 shell 命令 | `docs/architecture/memtrace-design.md`、`design-decisions.md`、ADR |
| 验证/证据记录（补充区） | “哪些声明真的测过、数字是多少” | 写明环境、命令、日期与边界（单机模拟 vs 物理环境）；历史测试计数注明对应阶段；**避免**只写“已优化/很快”等无证据词 | `docs/implementation-status.md`、`docs/benchmarks-and-verification.md` |

`README.md` 是门面与枢纽，**不是**完整设计书或审计流水账：

- 只放首屏价值说明、形态对比、最小快速启动、核心使用代码、简明架构/配置入口、当前验证摘要与边界链接。
- 详细参数全表放 `docs/reference/`；分步挂载/迁移放 `docs/guides/`；历史 Batch 测试细节与缺陷复盘放 `docs/benchmarks-and-verification.md` 或 `docs/implementation-status.md`（或在归档页用 `<details>` 折叠收纳，但必须保留原有可访问内容，不为精简而删证据）。

### 2. Standard README 合规清单（`README.md` 维护规则）

下表把 Standard README 规范中的固定英文段名映射到本仓库的中文标题。规范明确允许：当仓库只有一个语言的 README 且不是英文时，直接使用 `README.md` 而不加 BCP 47 语言后缀，标题也翻译为对应语言。

| Standard README 段名 | 状态与位置要求 | 本仓库 `README.md` 对应写法 |
|---|---|---|
| Title | 必需，与仓库名一致 | `# MemTrace`（文件第一行） |
| Banner | 可选，无标题，使用仓库内本地图片 | 当前未设 Banner（不放外链跟踪图） |
| Badges | 可选，**无标题**、逐行分隔 | 紧跟标题后的 4 行徽章 Markdown（每行一个 `[![...](...)](...)`） |
| Short Description | 必需，**无标题**、独占一行/一段、**不以 `> ` 开头**、**少于 120 字符**，且必须与 GitHub 仓库 Description 完全一致 | 徽章之后的第一段纯文本短描述 |
| Long Description | 可选，无标题，几段简短说明为什么做这个项目与它能做什么 | 短描述之后、`## 目录` 之前的 2–3 个短段落与快速导航链接行 |
| Table of Contents | README >100 行时必需；链接到文件内**所有二级标题 `##`**（不含标题本身和目录标题本身） | `## 目录`，列齐下面每一个 `##`（只省略 `## 目录` 自己） |
| Security / Background | 可选；Security 可放在目录后或 Extra Sections | `## 背景`、`## 安全` |
| Install | 默认必需，含安装代码块；依赖特殊时含依赖子节 | `## 安装`（含 `### 依赖要求`、Compose 安装、源码构建） |
| Usage | 默认必需，含常见用法代码块（CLI、import/库调用等） | `## 使用`（REST、MCP 宿主、Python、TS、管理控制台、CLI） |
| Extra Sections | 自定义标题的扩展章节，位于 Usage 之后、API 之前 | `## 核心特性`、`## 产品形态`、`## 架构概览`、`## 配置`、`## 部署与运维`、`## 验证状态与边界`、`## 路线图`、`## 仓库结构`、`## 文档导航` |
| API | 可选；可指向外部 API 参考文档文件 | `## API`（简介并指向 `docs/reference/mcp-and-rest.md` 与 Schema） |
| Maintainers | 可选，标题为 Maintainers（或中文 `维护者`），列维护者与联系方式 | `## 维护者` |
| Thanks | 可选，标题为 Thanks / Credits / Acknowledgements（或中文 `致谢`） | `## 致谢`（列上游底座与参考资料索引链接） |
| Contributing | 必需：说明去哪提问、是否接受 PR、贡献前置要求，链接 `CONTRIBUTING.md` 与 Issues | `## 参与贡献` |
| License | 必需，写明 SPDX 许可证标识/全称、版权所有者、`LICENSE` 链接，且**必须是全文最后一个二级章节** | `## 许可`（最后章节，`Apache-2.0` + MemTrace contributors + `[LICENSE](LICENSE)`） |

其他 Standard README 硬性要求：

- **不得有失效链接**：所有指向仓库内文件的 Markdown 链接都用相对路径，指向存在的文件；`#fragment` 锚点必须对应真实标题。
- **多语言 README 命名**：若未来新增英文版 `README.md`，则 `README.md` 保留给英文，当前中文 README 改名为 `README.zh-CN.md`，并在两者顶部放置语言切换链接。
- **代码示例风格**：示例中的 Rust/Python/TS/JSON 代码遵循与项目代码一致的格式化与命名习惯（Python 可读性、TS 用 `camelCase` 选项并注意 `.mjs` 导入）。

### 3. 示例必须实测、参数必须查源

这是本项目文档的最高优先级规则，过去的文档漂移大多来自凭印象写参数：

- **CLI 参数/子命令**：先查 `crates/memtrace-server/src/cli.rs` 或个人版 `cli` 定义与 `--help` 实际输出再写；全局参数与子命令专属参数位置都要验证。
- **环境变量与默认值**：先查 `crates/memtrace-server/src/config.rs`（`MemTraceConfig` 字段、`Default` 实现与 `apply_env_overrides()`）。写配置文档时明确哪些是 TOML-only（无对应环境变量）、哪些有 `_FILE` 变体；不要凭直觉编 `MEMTRACE_ENABLE_WORKER` 之类不存在的变量名。
- **MCP 工具参数**：先查 `spec/jsonschema/mcp-tools.schema.json` 的 `required` 与 `enum`（例如 `memtrace_consolidate` 必填 `target`、`memtrace_procedure` 的 `action` 只有 `match`/`get`/`check_binding`/`report_run`），再核对 `ops.rs` 等业务执行代码是否需要额外字段（如 `target=space` 时代码要求 `space_id`）。修改工具行为时同时更新 `mcp_handler.rs` / `mcp.rs` 的 `tools/list` 描述字符串，防止描述诱导模型传不存在的参数。
- **代码片段与命令**：写进 README / guides 的 curl、Python SDK、TS SDK 片段，发布前必须在真实运行的服务上执行一次并确认返回符合描述。仅做语法检查不算验证。
- **Shell / curl 跨平台规范**：含非 ASCII（如中文）的 JSON 请求体在 bash 示例中一律用 stdin heredoc `--data-binary @- <<JSON ... JSON`（结束标记顶格），避免 Windows 原生 `curl.exe` 把命令行 `-d` 参数中的中文按 GBK 编码成非 UTF-8 字节导致服务端 400。heredoc 需要展开 `$VAR` 时定界符不加引号，且确保代码块按 README 顺序在同一个 shell 中执行（依赖前段 `export` 变量）；教程代码块建议保留 `-fsS` 或 `set -euo pipefail` 以免 `curl -f` 吞掉错误响应后脚本静默继续。
- **诚实标注验证边界**：区分“真实跨库/跨容器实测”与“单 Docker 宿主机模拟 zone”“物理多 AZ 云环境实测”；未跑过的项明确写“未验证/未执行”，禁止用“达到生产高可用 SLA”等笼统措辞代替实测数据。

### 4. 链接与路径书写约定

- **Markdown 可点击链接** `[文字](目标)`：目标一律用**相对于当前 Markdown 文件所在目录**的路径（如 `docs/` 下写 `reference/configuration.md` 或 `../README.md`），指向目录的链接可用于目录索引，但优先链到具体文件。跨目录移动段落时必须同步重写其中的相对链接目标。
- **正文内反引号代码路径**（如 `` `crates/memtrace-store/src/ops.rs` ``）：统一写**仓库根相对路径**，方便读者搜索定位；不要写本机绝对路径（`D:\...`、`/Users/...`、`/work/...`、`/tmp/...` 中的临时测试路径）。
- 外部链接用 `https://`，优先一手官方规范、官方文档与论文原文，不用无来源的二手转述替代官方定义。

### 5. 提交文档前必跑门禁

`scripts/validate_docs.py`（纯 Python 标准库）会自动检查：

- 目标范围内 Markdown 文件的相对文件链接是否存在、`#fragment` 锚点是否匹配 GitHub 风格标题 slug（跳过代码块内文本与外部 `http(s)` 链接）；
- `README.md` 的 Standard README 结构：首行标题、无标题徽章行、短描述位置与长度 `<120` 字符且不以 `> ` 开头、`## 目录` 链接与全部 `##` 一一对应（不含目录自身）、`Install`/`Usage` 含代码块、`参与贡献` 链接 `CONTRIBUTING.md` 与 Issues、`## 许可` 为最后一个 `##` 且含 SPDX `Apache-2.0` 与 `LICENSE` 链接；
- 代码围栏是否闭合。

每次改文档后运行：

```bash
python3 scripts/validate_docs.py
python3 scripts/validate-deployments.py
```

两项通过后再提交 PR。CI 的 `ci.yml` 也会执行 `validate_docs.py` 与 `validate-deployments.py`，文档门禁失败会阻断合并检查。

## 许可说明

MemTrace 自有代码以 Apache-2.0 许可证开源（见根目录 `LICENSE`）。向本仓库提交 PR 即表示你同意贡献的代码以同一许可证发布，且你有权作出该授权（请勿粘贴无权授权的第三方专有代码或违反上游许可证的内容）。
