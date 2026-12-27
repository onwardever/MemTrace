# MemTrace systemd 部署（单节点）

本目录提供两个真实可验证的 unit：

- `memtrace.service`：执行 `memtrace serve`（HTTP/MCP 服务，默认内嵌后台 worker 消费 PG `jobs`）。
- `memtrace-worker.service`：执行 `memtrace worker`（独立后台任务进程）。仅在需要把 API 进程与后台任务进程拆开时使用；拆开后建议主服务 `config.toml` 或环境变量关闭内嵌 worker（`memtrace serve --no-worker`）。

## 安装步骤

1. 准备 PostgreSQL 18（源码编译或 OS 包，需 `pgvector` 与 `pg_textsearch` 扩展文件及 `shared_preload_libraries` 预加载）。执行一次性初始化迁移：

   ```bash
   export DATABASE_URL='postgresql://postgres:<pg-admin-password>@127.0.0.1:5432/memtrace'
   memtrace migrate
   ```

   迁移会创建 `NOBYPASSRLS` 的 `memtrace_app` 角色（业务连接池每条连接 `after_connect` 执行 `SET ROLE memtrace_app` 并写入 HMAC 票据 GUC，RLS 强制生效）。

2. 创建运行用户与目录（unit 使用 systemd `StateDirectory=memtrace` 自动创建 `/var/lib/memtrace`）：

   ```bash
   useradd --system --home /var/lib/memtrace --shell /usr/sbin/nologin memtrace || true
   install -d -o root -g memtrace -m 0750 /etc/memtrace /etc/memtrace/keys
   install -m 0755 target/release/memtrace /usr/local/bin/memtrace
   ```

3. 配置文件与密钥文件权限（避免明文 token 泄露）：

   ```bash
   install -o root -g memtrace -m 0640 deploy/systemd/config.toml.example /etc/memtrace/config.toml
   install -o root -g memtrace -m 0640 deploy/systemd/memtrace.env.example /etc/memtrace/memtrace.env
   # 编辑 /etc/memtrace/config.toml 与 /etc/memtrace/memtrace.env 设置强密码与 token
   ```

   也可使用 `_FILE` 注入密钥而不写明文到 `Environment=`（避免 `systemctl show` 泄露环境变量）：
   `DATABASE_URL_FILE`、`MEMTRACE_APP_DATABASE_URL_FILE`、`MEMTRACE_BEARER_TOKEN_FILE`、`MEMTRACE_SIGNING_KEY_FILE`、`MEMTRACE_AGE_PASSPHRASE_FILE`。
   配合 systemd 凭据机制示例：

   ```ini
   LoadCredential=db_url:/etc/memtrace/secrets/db_url
   Environment=DATABASE_URL_FILE=${CREDENTIALS_DIRECTORY}/db_url
   ```

4. 离线迁移签名与信任配置（推荐默认保持签名要求，不要开启未签名导入）：

   ```bash
   memtrace keygen --help   # 生成 Ed25519 密钥对，输出私钥文件、公钥 PEM 与 key_id（sha256:<hex>）
   ```

   - 导出方 `config.toml` 或 `memtrace.env`：`signing_private_key_file` / `MEMTRACE_SIGNING_KEY_FILE`。
   - 导入方 `config.toml`：`trusted_public_keys_pem = ["<对方公钥 PEM>"]`（会自动推导 `key_id` 加入 pin 列表）或 `pinned_signer_key_ids = ["sha256:..."]`；也可用环境变量 `MEMTRACE_PINNED_SIGNER_KEY_IDS`、`MEMTRACE_TRUSTED_PUBLIC_KEYS_FILE`（文件内可包含多个 PEM 公钥块）。
   - `MEMTRACE_ALLOW_UNSIGNED_IMPORT` / `config.toml` 的 `allow_unsigned_import` 默认 `false`：未签名包默认拒绝。CLI `memtrace transfer import` 支持一次性 `--pin-key` / `--allow-unsigned` 本地覆盖（仅 CLI 本地进程生效，不改变常驻服务策略）。

5. 安装 unit 并验证：

   ```bash
   install -m 0644 deploy/systemd/memtrace.service deploy/systemd/memtrace-worker.service /etc/systemd/system/
   # 安装包应将本 README 同步到 /usr/share/doc/memtrace/README.md（对应 unit Documentation 字段）
   install -d -m 0755 /usr/share/doc/memtrace
   install -m 0644 deploy/systemd/README.md /usr/share/doc/memtrace/README.md
   systemctl daemon-reload
   systemd-analyze verify /etc/systemd/system/memtrace.service /etc/systemd/system/memtrace-worker.service
   systemctl enable --now memtrace.service
   curl -fsS http://127.0.0.1:8765/healthz
   ```

## 配置重载与重启语义（重要）

- 当前 `memtrace serve` 只监听 `SIGTERM` 和 `SIGINT`（Ctrl-C）做优雅停机，**未实现 SIGHUP 热重载**。
- 因此 unit **故意不提供 `ExecReload`**：旧配置若写 `ExecReload=/bin/kill -HUP $MAINPID` 会导致 `systemctl reload` 直接杀掉主进程，再由 `Restart=on-failure` 隔几秒拉起。
- 修改配置后请显式执行：

  ```bash
  systemctl restart memtrace.service
  # 如使用独立 worker：
  systemctl restart memtrace-worker.service
  ```

## 非超级用户数据库账号（推荐最小权限）

`docker-compose.yml` 默认用 `postgres` 连接串配合 `SET ROLE memtrace_app` 保证 RLS 生效，但生产 `systemd` 建议创建非超级用户 `memtrace_service`（迁移 `0004` 已自动创建 `NOLOGIN BYPASSRLS` 角色骨架并授权全部业务表与 `SET ROLE memtrace_app` 权限）：

```sql
ALTER ROLE memtrace_service WITH LOGIN PASSWORD '<strong-password>';
```

然后在 `memtrace.env` 中设置：

```ini
DATABASE_URL=postgresql://memtrace_service:<strong-password>@127.0.0.1:5432/memtrace
```

- `admin_pool` 以 `memtrace_service`（`BYPASSRLS`，非超级用户）连接，保持控制面查询行为；
- `app_pool` 使用同一连接串但每条连接执行 `SET ROLE memtrace_app`，`current_user` 切到 `NOBYPASSRLS` 的 `memtrace_app`，RLS 与 HMAC 票据校验照常强制生效。
