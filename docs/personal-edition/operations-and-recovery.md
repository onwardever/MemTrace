# MemTrace Personal 运维、故障恢复与升级手册

> 适用对象：使用 `MemTrace Personal`（单文件二进制 `memtrace-personal` / 桌面应用 `MemTrace Personal`）的个人用户，以及协助排障的 AI 助手。
> 本手册中的命令均可直接照做执行；每条恢复路径都经过自动化脚本在隔离临时目录按手册步骤实测验证。示例中的 `<库目录>` 指你的数据目录绝对路径；所有命令以单文件二进制为例（Windows 下可执行文件名加 `.exe`）。

---

## 1. 数据目录在哪里 & 文件构成说明

### 1.1 默认数据目录与覆盖方式

| 平台 | 默认数据目录 |
| --- | --- |
| Windows | `%LOCALAPPDATA%\MemTracePersonal`（通常为 `C:\Users\<用户名>\AppData\Local\MemTracePersonal`） |
| macOS | `~/Library/Application Support/MemTracePersonal` |
| Linux | `~/.local/share/memtrace-personal`（若设置 `HOME` 则按 `$HOME/.local/share/memtrace-personal`） |

覆盖优先级（从高到低）：

1. 命令行参数 `--data-dir <目录>`（全局参数，放在 `serve`/`mcp`/`import` 等子命令前后均可识别）；
2. 环境变量 `MEMTRACE_HOME`（未设 `--data-dir` 时生效）；
3. 上表的平台默认目录。

桌面应用（Tauri 薄壳）与 CLI 默认使用**完全相同的数据目录规则**，并同样支持 `--data-dir`（双击图标默认走默认目录或 `MEMTRACE_HOME`）。本地数据库直接内嵌在桌面进程内（双击图标只打开桌面窗口，不另起外部库进程或命令行黑框）；桌面二进制同时是双模程序——不带子命令（或只带 `--data-dir` / `--pair-ticket`）时启动桌面 GUI，带 `mcp --stdio`、`doctor`、`init` 等子命令时直接以纯后台 CLI/MCP 模式运行（不初始化 Tauri/GUI、不抢 `desktop.lock`）。因此桌面窗口「挂给本机 AI」生成与自检的 stdio 配置直接指向桌面程序自身，即使桌面窗口正开着，AI 宿主拉起的 stdio 子进程也能通过 SQLite WAL 与共享 `session.lock` 同时读写同一份库。

单文件便携版 `memtrace-personal`（Linux/macOS 发行包为 `.tar.gz`，解压出带 `0755` 权限的 `memtrace-personal`；Windows 为 `.exe`）不带任何子命令直接运行时，默认等价于 `serve`（监听 `127.0.0.1:8766` 并自动打开浏览器配对页面），不会在打印用法后一闪退出；显式传入 `mcp --stdio` 等子命令时行为不变。

### 1.3 个人版隐私擦除与来源撤回的区别
- `memtrace_correct` 传 `target_kind="episode", mode="erase"`（需要 `memory:erase` scope）是**跨分支全局隐私擦除**：除源 Episode 置墓碑外，还在同一 SQLite 事务内撤回所有“支撑证据已全部被擦除”的派生断言（所有分支与 `as_of` 回放均不可见）、将派生自该 Episode 的技能置为 `deprecated/quarantined`、清理全文索引与向量行。`target_kind="source", mode="erase"` 支持按 `selector` 批量擦除来源。
- `target_kind="source", mode="invalidate"`（及 `restore`）是**分支内业务谱系撤回**：源 Episode 正文保留，`as_of` 历史回放仍可看到旧状态。
- 验证是否擦除干净：调 `memtrace_inspect` `kind="verify_erasure"`（传 `item_id` 为 Episode UUID，或在个人版 CLI 用 `doctor --verify-erasure <UUID>`），返回 `ok=true` 且正文/FTS/向量/派生断言/派生技能均无残留。逻辑擦除对所有查询与导出有效，但已落盘的历史 WAL 页或旧备份文件中的物理字节需随 checkpoint/备份轮换覆盖，详见团队版 `runbooks/incident-erasure-audit.md` 的物理边界说明。

### 1.2 数据目录内文件与目录构成

| 文件 / 目录 | 作用与注意事项 |
| --- | --- |
| `memory.db` | 主 SQLite 数据库文件（`STRICT` 表、保护触发器、schema 版本 `user_version`）。 |
| `memory.db-wal` | WAL 预写日志：最近已提交但尚未合并回主库的事务记录就在这里。**运行中只拷 `memory.db` 不拷它会丢最新写入！** |
| `memory.db-shm` | WAL 共享内存索引（用于多进程读写的协调结构，非业务数据，崩溃后可由 SQLite 自动重建）。 |
| `session.lock` | 会话生命周期锁文件：所有 `serve` / `mcp --stdio` / 引擎实例持有共享锁；`restore` 需获取排他锁，任何进程存活即拒绝覆盖恢复。 |
| `desktop.lock` | 桌面 GUI 单实例锁文件（操作系统文件锁随句柄关闭自动释放，文件存在不代表被锁，进程退出即释放）。 |
| `server_token` | HTTP MCP `/mcp` 的 Bearer Token（随机 24+ 字符，Unix 权限 `0600`）；不要贴给公网或陌生人。 |
| `server.json` | 当前/最近 `serve` 实例的端口、PID、URL 和启动时间元信息。 |
| `keys/ed25519-private.pem` | 导出 `.mtrace` 包的 Ed25519 签名私钥（首次签名导出时惰性自动生成，Unix 权限 `0600`；未导出过时 `keys/` 下暂无该文件属正常现象）。请妥善保护，不要外发私钥内容。 |
| `keys/ed25519-public.pem` | 对应的公钥 PEM；它的指纹（`key_id`）就是 `.mtrace` 导出报告的 `signer_key_id`（`sha256:<64 位 hex>`）。 |
| `blobs/sha256/<hex>` | 内容寻址存储的技能包附件（`SKILL.md`、脚本等）与导入的外部 blob 文件，文件名即内容的 SHA-256。 |
| `backups/` | 备份目录：`backup-<YYYYMMDD-HHMMSS>-<4位后缀>.db`（手动在线快照，按保留份数自动轮换）；`pre-migrate-v<旧版本>-to-v<新版本>-<YYYYMMDD-HHMMSS毫秒>.db`（schema 升级前自动快照，**永不自动轮换删除**）；`pre-restore-<YYYYMMDD-HHMMSS>.db`（每次覆盖恢复前对当前库做的安全备份，同秒重名冲突时追加 `-<4位后缀>`，**永不自动轮换删除**）。 |
| `import_staging/<plan_id>/` | `.mtrace` 两阶段导入在预检阶段解包暂存的目录；正式执行成功后会自动删除；超过 30 分钟未执行的过期计划在下次预检时自动清理。 |
| `exports/` | 导出产物默认落盘目录（`.mtrace` 包与 Markdown 可读副本目录/`.tar`）。 |

---

## 2. 如何正确备份

### 2.1 方式 A：在线一致性快照（推荐，读写不中断，可随时做）

- **Web 界面**：打开「备份与迁移」→「本机安全备份」→ 点击「立即创建一致性快照」。快照通过 SQLite 官方 **Online Backup API** 生成（先写临时文件再原子改名），生成后自动执行 `quick_check`，并在列表中显示。
- **命令行**：当前 `serve` 正在运行时，可通过已配对浏览器会话的接口 `POST /papi/backups` 创建；或者先停止写入进程后用 SQLite 自带工具 `sqlite3 memory.db ".backup '<目标.db>'"` 做等价在线备份。生成后用 `doctor --restore-check` 校验（见 §3）。

在线快照生成后建议偶尔点一下快照列表里的「**完整性检查**」（或在离线时用 `doctor --restore-check`），确认 `integrity_check=ok`、外键违规为 0 再长期归档。

### 2.2 方式 B：整目录冷备份（换电脑、长期归档、大版本升级前）

1. **先关闭所有使用这个库的进程**：
   - 退出正在读取/写入本库的 AI 客户端会话（AI 宿主退出时会关掉它拉起的 `mcp --stdio` 子进程）；
   - 停止所有 `memtrace-personal serve` 进程；
   - 关闭 `MemTrace Personal` 桌面窗口（桌面版关闭窗口会自动完成 WAL checkpoint 后退出）。
2. 确认没有 `memtrace-personal` 进程残留后，把整个数据目录**完整**复制到备份介质（包含 `memory.db`、任何残留的 `-wal`/`-shm`、`blobs/`、`keys/` 等全部内容）。

> **为什么不能运行中直接用资源管理器只复制 `memory.db`？**
> Personal 使用 WAL（预写日志）模式：新提交的事务先追加到 `memory.db-wal` 并异步合并回主库。运行中只复制 `memory.db` 会遗漏仍在 `-wal` 里的最新已提交记忆（看起来像「丢了几天的记忆」），而且拷贝动作不持有 SQLite 事务锁，可能拷到主库页面被写了一半的中间状态。请只用「在线快照」或「先退出全部进程再整目录拷贝」两种安全路径。

---

## 3. 数据库损坏 / 异常断电后的自救步骤

> 原则：**先留底、再诊断、优先恢复到新目录、不破坏唯一原件。**

### 步骤 0：立刻停止写入
退出所有 AI 会话（关闭对应 MCP stdio 子进程）、关闭桌面 App、停止 `serve` 进程。不要在怀疑损坏的库上继续写入。

### 步骤 1：完整留底现场
把整个数据目录原样复制一份留作证据和二次挽救材料（在 `serve`/`mcp` 已全部停止后执行）：

```bash
# Linux / macOS 示例（Windows 用资源管理器复制或 Copy-Item -Recurse）：
cp -a "<库目录>" "<库目录>.rescue-backup"
```

### 步骤 2：运行诊断
```bash
memtrace-personal --data-dir "<库目录>" doctor
```
查看 stdout JSON 中的：
- `quick_check`：正常应为 `"ok"`；
- `user_version`：当前 schema 版本应为 `4`（v1/v2/v3 旧库首次由新版打开时会先自动生成 `backups/pre-migrate-v<旧>-to-v4-*.db` 快照，再事务内按增量链升级至 4；仅支持旧 `user_version` 的程序不能直接打开升级后的库，回滚旧程序时请使用该快照恢复）；
- `trigger_count`：保护触发器数量（正常 `>= 12`）；
- `fts5_enabled`：应为 `true`；
- `ok`：整体自检结论（`true` 时退出码为 0，`false` 时退出码为 1）。

若怀疑某个备份文件本身是否健康，用只读方式体检（不会改动备份文件，也不需要关闭库）：

```bash
memtrace-personal --data-dir "<库目录>" doctor --restore-check "<备份文件路径>"
```
确认输出 JSON 中 `ok` 为 `true` 再用于恢复（该检查执行 `PRAGMA integrity_check`、外键检查、`user_version`、触发器与表计数校验）。

### 步骤 3：恢复快照（两种方式任选）

#### 方式 A（最安全，推荐）：恢复到全新数据目录，不动旧目录
1. 新建一个空目录，例如 `new-personal-data`。
2. 把已确认 `ok: true` 的备份文件（例如 `<旧库目录>/backups/backup-<时间戳>-xxxx.db` 或任何外部备份副本）**复制**到新目录下并命名为 **`memory.db`**（注意文件名必须正好是 `memory.db`，不要保留 `backup-...` 原名）：
   - Linux / macOS：
     ```bash
     mkdir -p new-personal-data
     cp "<旧库目录>/backups/backup-XXXXXXXX-XXXXXX-xxxx.db" new-personal-data/memory.db
     ```
   - Windows PowerShell：
     ```powershell
     New-Item -ItemType Directory -Force -Path new-personal-data
     Copy-Item "<旧库目录>\backups\backup-XXXXXXXX-XXXXXX-xxxx.db" new-personal-data\memory.db
     ```
3. 用新目录运行自检确认数据完整可读（引擎检测到已有初始化数据会幂等打开，不会清空或覆盖）：
   ```bash
   memtrace-personal --data-dir "new-personal-data" init
   memtrace-personal --data-dir "new-personal-data" doctor
   ```
4. 启动验证无误后，后续给 AI 挂载 MCP 时用 `--data-dir "new-personal-data"`（或在 Web「挂给本机 AI」页填写对应数据目录）指向新目录。确认新目录工作正常后，再自行处置留底的旧目录。

#### 方式 B：原地覆盖恢复原目录
**前提**：所有 `serve`、`mcp --stdio`、桌面应用已全部退出（脚本会自动检查排他锁，未退出会拒绝并报 `MTX-DATABASE-IN-USE`）。

```bash
memtrace-personal --data-dir "<库目录>" restore --from "<库目录>/backups/backup-XXXXXXXX-XXXXXX-xxxx.db"
```

恢复命令会严格按顺序执行（先拿锁，再动文件）：
1. 获取 `session.lock` 排他会话锁（只要还有 `serve`/`mcp`/引擎进程持有共享会话锁，立即以 `MTX-DATABASE-IN-USE` 拒绝，不做任何写入）；
2. 校验源备份文件完整性（`PRAGMA integrity_check`、外键、`user_version` 等，不通过直接中止，不动当前库）；
3. 把**当前库**在线快照备份为 `backups/pre-restore-<YYYYMMDD-HHMMSS>.db`（若同名已存在则追加 `-<4位后缀>`）并做 `quick_check` 确认安全备份本身可读（恢复错了还能回滚）；
4. 把源备份复制到同目录临时文件、校验字节数后原子重命名替换 `memory.db`，并删除旧 `memory.db-wal`/`memory.db-shm`；
5. 重新以 WAL 模式打开、执行 `wal_checkpoint(TRUNCATE)` 并做恢复后完整性复检，全部通过后 stdout 输出 `"status": "restored"`（退出码 0）。

若报 `MTX-DATABASE-IN-USE`，请检查并退出仍在运行的 AI 会话、`serve` 终端或桌面窗口后重试，不要强删锁文件强行覆盖。

### 步骤 4：重建 FTS 全文搜索索引（搜索漏词 / 索引不一致时）
如果数据库记录完好，但关键词搜索发现缺条目或召回异常（例如手工拷贝只带回了部分索引页或历史异常导致索引不一致），运行：

```bash
memtrace-personal --data-dir "<库目录>" rebuild-indexes
```

该命令在写事务内完成：
- 依据当前非擦除 `episodes`、全部 `assertion_revisions` 与 `procedure_versions` 核对并补齐/刷新 `search_docs` 索引文档（正文哈希与生产写入同源）；
- 清除已不存在或已擦除内容对应的孤儿索引文档；
- 调用 SQLite FTS5 外部内容表官方 `rebuild` 命令原子重建 `items_fts` 倒排索引；
- 输出 JSON 报告（刷新文档数、移除孤儿数、`fts_rebuilt: true` 等），并做一次 `quick_check`。

### 步骤 5：重嵌缺失或新模型的向量
如果是换了嵌入模型后向量缺失，或部分条目向量未生成，执行命令行重嵌（离线哈希模式无需联网）：

```bash
# 使用默认离线哈希嵌入（1024 维，与团队 Server 默认 profile 一致，无需外部模型服务）：
memtrace-personal --data-dir "<库目录>" reembed --offline-hash

# 或重新指定 OpenAI 兼容嵌入服务（例如本机 Ollama / LM Studio）：
memtrace-personal --data-dir "<库目录>" reembed --base-url http://127.0.0.1:11434/v1 --model <模型名> --dim 1024
```

命令会验证模型服务连通性与维度（离线模式跳过 HTTP 探测），把配置切换写入元信息并为当前默认空间缺失/异 profile 向量入队后台重嵌任务，随后在命令行内持续运行任务直到队列清空（或达到安全步数上限）后输出 JSON 汇总（含 `vector_rows`、`jobs_remaining`、`jobs_failed_total` 与 `quick_check`；只有队列清空、无 `failed` 任务且 `quick_check="ok"` 时 `ok` 才为 `true`，否则退出码非零；若模型服务持续不可达，可在数据库 `jobs` 表 `last_error` 字段查看原因）。同一模型重复执行该命令是幂等安全的（已完成的重嵌任务行会被重新置为排队做缺失核对，不会撞任务唯一约束），且批次在 SQL 内先过滤缺失向量再限量，超过 2000 条的库也能完整覆盖。执行期间检索仍可用，向量未完成前自动回退关键词与图通道，绝不混用不同维度/指纹的向量。

---

## 4. 忘记配对链接 / 打不开界面怎么办

不需要卸载重装，数据完全不受影响。按你的场景任选一种：

1. **终端还开着 `serve`**：往上翻终端 stderr 输出，找到这行直接点击或复制到浏览器：
   ```text
   本机配对登录链接（10 分钟内一次性有效）:
     http://127.0.0.1:<端口>/#t=<一次性ticket>
   ```
   注意 ticket 自签发起 **10 分钟有效且一次性使用**（用过了就不能重放）。
2. **`serve` 正在后台跑但找不到终端窗口**：执行 `auth-url` 从正在运行的实例铸一张新票（内置客户端强制直连回环，不受系统代理干扰）：
   ```bash
   memtrace-personal --data-dir "<库目录>" auth-url
   ```
   stdout 输出 JSON：`{"url":"http://127.0.0.1:<端口>/#t=...","expires_in_secs":600}`，把 `url` 粘贴到浏览器地址栏回车即可自动配对并抹掉地址栏 hash。
3. **已经在别的浏览器窗口配对过**：在已登录页面的底部点「**生成新窗口配对链接**」，复制新链接到想登录的窗口/隐身窗口打开。
4. **完全找不到运行中的实例**：在终端重新运行 `memtrace-personal --data-dir "<库目录>" serve --no-browser`，它会打印一个全新的配对链接（若默认端口被占用会自动顺延选择空闲端口，看 stderr 打印的实际端口即可）。所有已有记忆原样保留。

---

## 5. 升级流程与回滚方法

### 5.1 正常升级
1. 按 §2 做一份安全备份（在线快照或退出进程后整目录拷贝，升级前多留一份总没错）。
2. 退出桌面 App / 停止 `serve`（stdio MCP 会在下次 AI 会话拉起时自动用新二进制，若 AI 客户端长驻后台可先重启该 AI 客户端确保旧子进程退出）。
3. 用新版单文件二进制替换旧文件，或安装新版桌面安装包（路径保持不变）。
4. 启动新版（`serve` 或桌面 App 或一次 `init`）。如果新版本带有 schema 迁移：
   - 迁移器发现当前 `user_version` 小于程序内置 `SCHEMA_VERSION` 时，**会先在 `backups/` 自动生成 `pre-migrate-v<旧版本>-to-v<新版本>-<时间戳>.db` 在线快照**，再在事务内执行迁移并更新版本号；
   - 如果版本号已经是最新，不会重复生成 `pre-migrate` 快照。
5. 运行 `memtrace-personal --data-dir "<库目录>" doctor` 确认 `ok: true`。

### 5.2 回滚到旧版本
若升级后发现问题需要回退到旧版二进制：

1. 关闭所有 `serve`、`mcp` 与桌面进程。
2. 换回旧版二进制（或卸载新版桌面壳改装旧版安装包）。
3. 用升级前自动生成的 `backups/pre-migrate-*.db`（或你升级前手动备份的 `backup-*.db`）恢复：
   ```bash
   memtrace-personal --data-dir "<库目录>" restore --from "<库目录>/backups/pre-migrate-v1-to-v2-20261227-051958123.db"
   ```
   （上面文件名中的 `v1-to-v2` 和 `20261227-051958123` 仅为格式示例，请替换为 `backups/` 下实际的 `pre-migrate-v<旧版本>-to-v<新版本>-<时间戳>.db` 文件名；时间戳格式为紧凑的 `YYYYMMDD-HHMMSS` 加毫秒数字，不是 ISO 带横杠格式。如果旧版二进制不认识新版 `schema` 导致旧版 `restore` 内部校验报错，可用**同一份备份文件在旧版程序首次启动前直接复制为 `<目录>/memory.db` 的方式 A**恢复——因为该快照本身就是升级前由旧版本生成的同 schema 完整库文件。）
4. 运行旧版 `doctor` 确认正常后再启动使用。

---

## 6. 跨产品迁移官方流程（个人库 ↔ 团队 Server）

### 6.1 个人电脑 → 团队版 Server（把个人记忆带进团队/多智能体环境）

1. **导出签名 `.mtrace`**：
   - Web：P-06「导出到团队版 / 另一台电脑」选空间与向量选项，点「导出并下载迁移包」，复制页面展示的「导出签名指纹（`sha256:...`）」。
   - CLI：
     ```bash
     memtrace-personal --data-dir "<库目录>" export --out my-personal.mtrace --space-id <可选空间UUID>
     ```
     导出器在写盘前已完成逐条 JSON Schema 与整包低内存流式自验 `verify_package_files_low_memory`（与完整校验器 `verify_package_files` 规则等价：含签名、文件哈希与跨记录闭包域规则）。
2. **让团队 Server 信任你的签名指纹**：
   - 把 `key_id`（公钥指纹）通过可信渠道发给 Server 管理员（不要只凭聊天软件里陌生人发来的指纹就直接信任）。
   - 管理员可把指纹加入 Server 配置 `pinned_signer_key_ids` 后重启；或使用 Server 官方 CLI 在单次导入时指定 `--pin-key sha256:<你的指纹>`（`memtrace` CLI 每次执行会构造带 `--pin-key` 覆盖的导入服务，无需改全局配置重启）。
3. **先 dry-run 预检再正式导入**（在团队 Server 侧用官方未修改导入器）：
   ```bash
   # dry-run 预检（不写业务数据）：
   memtrace --database-url <PG连接串> transfer import --input my-personal.mtrace --conflict-policy into_new_space --dry-run --pin-key sha256:<指纹>
   # 正式导入（默认落到全新目标空间；若该来源空间此前已导入过 Server，Server 会幂等复用已映射的目标空间）：
   memtrace --database-url <PG连接串> transfer import --input my-personal.mtrace --conflict-policy into_new_space --pin-key sha256:<指纹>
   ```
   （也可在 Server 管理台迁移/导入入口上传文件，核对包内 `origin_namespace`、记录数与签名指纹后再确认执行。）
4. **导入后的变化要知道**：
   - 所有导入技能（含你本地已激活的规则/技能）在团队 Server 中**一律落 `candidate` 状态**（ADR-005 安全规则，需用户审批后激活）；
   - 向量：当你的导出 profile 是默认 1024 维离线哈希模型且 Server 也是同 profile 时直接复用向量（0 重嵌）；维度或模型指纹不同则 Server 自动走目标模型重嵌（事实修订同步重嵌、情景向量由 Server worker 补齐）；
   - 向量文件布局：包内向量统一放在 `vectors/` 下的 `.parquet` 文件（Parquet 列 ZSTD 压缩）。单分片未压缩向量值达到 128 MiB 时自动拆分为多个分片（首个分片仍命名 `vectors/vectors.parquet`，后续为 `vectors/vectors-00001.parquet` 等），保证每个成员文件远低于 512 MiB 单文件上限；Personal 与团队 Server 导入器均自动读取 `vectors/` 下全部 `.parquet` 分片，无需手工合并；
   - 历史回放：Server 原生导入器把每个断言的最新状态折叠到一次导入发布提交，因此导入后最新状态一致，但中间历史分支事件在 Server 侧不会像 Personal 那样逐 commit 展开；如需完整逐 commit 历史回放，可在个人库本地用 `as_of` 查询。

### 6.2 团队 Server 导出空间 → 导入个人库

1. 在 Server 侧导出空间（管理台导出，或官方 CLI）：
   ```bash
   memtrace --database-url <PG连接串> transfer export --space-id <空间UUID> --out team-space.mtrace --signing-key-file <Server签名私钥.pem>
   ```
   （建议带上 `--signing-key-file` 让包带 Ed25519 签名，否则是未签名包，Personal 默认拒绝需显式勾选允许未签名。）
2. 在 Personal 导入：
   - Web：P-06 右栏上传 `.mtrace` 文件，保持默认「导入为独立新空间（默认推荐，最安全隔离）」。若提示未受信签名者，核对公钥指纹是你信任的 Server 后点「信任此签名者并重新预检」→ 核对预检报告 →「确认按计划导入」→「在时间线中查看这个空间」。
   - CLI（两段式，预检与执行分离）：
     ```bash
     memtrace-personal --data-dir "<库目录>" import --input team-space.mtrace --plan --trust-key sha256:<Server签名key_id> --remember-signer
     # 从上面 stdout JSON 复制 plan_hash：
     memtrace-personal --data-dir "<库目录>" import --input team-space.mtrace --yes --plan-hash sha256:<预检返回的plan_hash>
     ```
     （第 1 步加了 `--remember-signer` 持久信任后，第 2 步无需再传 `--trust-key`；未加 `--remember-signer` 时第 2 步同样追加 `--trust-key`。）
   - 加密包加 `--age-passphrase-stdin`（口令从标准输入读入，不会暴露在命令行进程列表中）。
3. 导入到个人库后同样适用：技能全部落 `candidate`、向量按维度+指纹决定复用或重嵌、擦除墓碑只保留元数据不恢复正文、导入的 `context_block` 写权限为 `owner_only`。`tags`/`collections` 属于个人本地组织标签，不属于 `.mtrace` 14 类契约记录，不随包迁移。

---

## 7. 密钥与隐私说明

### 7.1 本地签名私钥的用途与存放
- `keys/ed25519-private.pem` 只用于**给你导出的 `.mtrace` 迁移包计算 Ed25519 签名**，让接收方（你的另一台电脑或团队 Server）确认「这个包确实由持有该私钥的人签发，且包内文件一个字节都没被改过」。
- 私钥永远不会被打包进 `.mtrace`（包内只有公钥指纹 `key_id` 与签名值），但它就在你的数据目录 `keys/` 下：**整目录冷备份会把私钥一起备份，请把备份介质当作同等敏感级别保管**。不要把 `ed25519-private.pem` 发给 Server 管理员或聊天群（对方只需要 `key_id` 指纹或 `ed25519-public.pem` 公钥）。

### 7.2 如何更换本机签名密钥
1. 退出 `serve`、桌面 App 和所有 `mcp` 子进程。
2. 若之前从未执行过 `export`，先执行一次本步骤第 3 条的导出命令生成初始密钥对并记录初始 `signer_key_id`（密钥对是首次签名导出时才生成的）。备份现有 `keys/` 目录到安全位置，然后把 `keys/ed25519-private.pem` 和 `keys/ed25519-public.pem` 移到目录外（例如重命名为 `keys/old-ed25519-private.pem.bak` —— 注意移出 `keys/` 或改不同文件名，确保 `ed25519-private.pem` 不存在以触发重新生成）。
3. 执行一次任意导出即可自动生成新密钥对，并把新公钥加入本库受信列表：
   ```bash
   memtrace-personal --data-dir "<库目录>" export --out after-key-rotation.mtrace
   ```
4. 用 `memtrace-personal --data-dir "<库目录>" trust` 查看当前持久受信指纹列表，用 `trust --remove sha256:<不再信任的旧指纹>` 移除旧指纹；如果要收回你刚导出的自签名包在本库的隐式信任，留意本库 `keys/ed25519-public.pem` 对应的公钥始终会被视为本机自身密钥受信（更换后旧 `ed25519-public.pem` 若已从 `keys/` 移走则不再自动受信）。
5. 把**新**的 `key_id`（导出 stdout JSON 中的 `signer_key_id`）发给团队 Server 管理员更新信任配置；旧 `key_id` 签发的历史包本身签名仍然密码学有效，但服务端若移除旧 key 信任则会拒绝旧包（符合预期）。执行完 `trust --remove` 后再次运行 `trust` 可确认旧指纹已从 `trusted` 列表消失。

### 7.3 密钥自动脱敏（`redact_secrets`）的能力边界
- 个人版支持对快速记录写入的文本做常见密钥形态正则脱敏（开关在 Web「设置」页）。
- **边界必须清楚**：正则脱敏只能识别已知格式的 token/密钥前缀（如常见 API Key、私钥头、固定前缀 token），无法 100% 识别所有自定义口令、无特征密码、身份证件号或自然语言里写的秘密。
- 因此最佳实践是：**账号密码、私钥原文、助记词、生产数据库连接口令不要直接贴进记忆库**（改记「密码存放在密码管理器 XX 条目中」这类位置指引）。记忆库主要面向偏好、决策、排障经验与项目上下文。

### 7.4 擦除（Erase）的实际效果
- 对本库情景执行 `erase` 后，数据库触发器保证正文 `content_json` 与 `content_sha256` 被强制清空为 NULL、FTS 索引文档被移除、向量被清理，只留下不可二次擦除的墓碑元数据；此后本库导出 `.mtrace` 或 Markdown 也只导出墓碑。
- 但已经在你之前复制出去的外部文件、已导入到其他电脑/Server 的副本、或已经注入到历史 AI 对话上下文中的内容，不受本库触发器控制，需要到对应位置另行清理。

---

## 8. 挂到云端 MCP 客户端常见问题

### 8.1 接入地址、鉴权与协议参数
- 千问 APP 这类运行在云端的 APP **不能使用 stdio 挂载你电脑上的进程**（stdio 只适合本机 Claude Code / Cursor 等桌面宿主），必须通过 **Streamable HTTP** 连到个人版的 `/mcp` 接口：
  - URL：`http://<可达地址>:<端口>/mcp`（若千问在公网云端而库在你本机，需要你用 HTTPS 内网穿透/公网隧道把本机回环端口安全暴露出去；隧道地址请只给自己使用）；
  - 请求头：`Authorization: Bearer <server_token>`（令牌在数据目录的 `server_token` 文件里，勿外泄）、`Content-Type: application/json`、`Accept: application/json, text/event-stream`；
  - 协议类型选 **Streamable HTTP**（个人版 `/mcp` 为无状态服务，不签发 `Mcp-Session-Id`，POST 直接返回 `application/json`，与 Bearer 鉴权配套使用时不要求浏览器 Origin/Cookie）。
- 若隧道把个人版完整端口暴露到了公网，任何拿到 `server_token` 的人都能通过 `/mcp` 读写你的库；不用时关闭隧道。

### 8.2 症状：连接正常、返回命中条数（1~2 条）/token 用量摘要/`ok`，但模型看不到正文
- **原因**：`v0.1.0` 和 `v0.1.1` 个人版 MCP 在生成 `CallToolResult` 时把 `content` 文本块覆盖成了短摘要（`memtrace_recall returned N results`、`pack_id=... used_tokens=...`、`memtrace_inspect ok`），正文只放在 `structuredContent`；而千问 APP 的 MCP 连接器只把 `content` 文本块喂给模型、忽略 `structuredContent`。
- **解决**：升级到 **`v0.1.2` 或更高版本**并重启个人版 `serve` 或桌面程序（升级前正常关闭旧程序完成 WAL checkpoint，库数据不受影响）。`v0.1.2` 起 12 个工具的 `content` 文本块全部自包含可读正文/有界 JSON（与 Server 共用同一渲染模块），同时仍保留完整 `structuredContent`。升级后在千问 APP 中**新开一个对话**重新提问（避免旧对话里残留“检索不到正文”的上下文干扰模型判断）。

### 8.3 模型该用哪个工具查正文
- 查记忆正文：用 `memtrace_context`（建议 `token_budget: 2000`）或 `memtrace_recall`（必填 `query`，关键词尽量用记忆原话里的具体词、人名、物品名，而不是“个人信息”这类宽泛上位词）；`v0.1.2` 起两者的 `content` 文本块已直接含每条正文。
- `memtrace_inspect` 是**溯源与审计接口**，不是“列出库里内容”接口：必填 `kind` 与 `space_id`（UUID，个人版默认空间 ID 在 `initialize` 返回的 `instructions` 里给出），其中 `history` 返回提交记录、`why_recalled` 返回召回轨迹，均不含完整情景正文。
