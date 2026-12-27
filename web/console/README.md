# MemTrace Web Console（内嵌管理客户端）

面向 Agent 开发者调试联调的纯静态 Web 控制台，随 Rust `memtrace` 二进制内嵌伺服在 `/console`（与 API 同源同端口，零额外容器、零运行时 Node 依赖）。**无 SQL 编辑器**，所有读写只走领域 API 与受控 RLS 业务接口。

## 开发

前置：Node.js >= 20（开发与构建期使用）。

```bash
cd web/console
npm ci

# 本机后端已在 127.0.0.1:8765 运行时，启动热更新开发服务器（/v1 与 /mcp 由 Vite 代理到后端，浏览器侧同源无 CORS）
npm run dev

# 如需指向其他后端地址：
MEMTRACE_DEV_API=http://127.0.0.1:18765 npm run dev
```

## 测试与生产构建

```bash
npm run typecheck   # TypeScript strict 类型检查
npm test            # Vitest 纯函数、参数构造、权限、quote 高亮、XSS 转义与 allowedViews 单测
npm run build       # tsc --noEmit + vite build + Node 内置 zlib 预压缩 .gz + 包体预算门禁
```

`npm run build` 输出到 `web/console/dist/`（该目录与 `node_modules/` 均已加入 `.gitignore`），同时生成同名的 `.gz` 预压缩文件，并强制检查预算（JS 总 gzip <= 350 KiB、总产物 <= 5 MiB；当前实测单 JS gzip 约 147 KiB，总体积约 0.49 MiB）。

## 内嵌与部署方式

1. **生产 / 完整发布构建**：先执行 `cd web/console && npm ci && npm run build`，再执行 `cargo build --release -p memtrace-server`。
   - `crates/memtrace-server/build.rs` 会扫描 `web/console/dist` 生成 `include_bytes!` 静态资产表（**不新增任何 Rust crate 依赖**），把产物与 `.gz` 编译进二进制。
   - 根 `Dockerfile` 已内置 Node 24 `ui-builder` 多阶段构建并自动把 `dist` 复制给 Rust builder；GitHub Actions `ci.yml` 也会在 `cargo build/test` 前自动构建前端并执行 Vitest。
2. **纯后端 Rust 开发（机器未装 Node 或未构建 dist）**：`build.rs` 在找不到 `dist/index.html` 时内嵌一个说明占位页，保证 `cargo test` 可直接编译运行；此时 `GET /v1/console/meta` 返回 `ui.bundle_present = false`（构建过真实前端时为 `true`）。
3. **前端联调覆盖**：配置 `console.static_dir`（或环境变量 `MEMTRACE_CONSOLE_STATIC_DIR`）指向外部 `web/console/dist` 目录即可在不重编 Rust 的情况下调试前端改动。

## 路由与行为约定

- 裸 `/console` 302 跳转到规范路径 `/console/`；伺服 `index.html` 时后端把 `./assets/` 资源引用改写为 `/console/assets/`，确保 `/console/` 与 `/console/auth/callback` 下都能正确加载静态 JS/CSS。
- 采用 Hash 路由（如 `/console/#/spaces/{space_id}/lab?q=...&budget=...`）：任意多级深链直接刷新或分享都不依赖额外 nginx/Ingress SPA fallback 配置；空间列表、分支、探针参数、对比帧或详情抽屉参数都支持 URL 深链复现现场（Token 绝不放进 URL）。
- 安全头：`Content-Security-Policy`（默认 `default-src 'self'; script-src 'self'`，配置 OIDC issuer 时仅对 HTML 响应的 `connect-src` 放行该 IdP origin）、`X-Frame-Options: DENY`、`frame-ancestors 'none'`、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`。`index.html` `no-cache`，哈希静态资产 `immutable` 长缓存并支持预压缩 `Content-Encoding: gzip`。

## 配置项（TOML `[console]` 段 / 环境变量）

| 配置键 | 环境变量 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `console.enabled` | `MEMTRACE_CONSOLE_ENABLED` | `true` | 是否伺服 `/console`（关闭后 `/console` 不再挂载） |
| `console.static_dir` | `MEMTRACE_CONSOLE_STATIC_DIR` | 未设置（用内嵌资源） | 可选外部 `dist` 目录覆盖（仅建议开发/受控联调使用） |
| `console.cors_allowed_origins` | `MEMTRACE_CONSOLE_CORS_ORIGINS` | `[]`（空 = 不启用 CORS） | 逗号分隔的精确 Origin；含 `*` 或空白时启动校验失败拒绝启动。预检 `OPTIONS` 在 `auth_middleware` 外层短路 |
| `console.oidc_public_client_id` | `MEMTRACE_CONSOLE_OIDC_CLIENT_ID` | 未设置 | 配置后登录页显示「使用企业 SSO（OIDC PKCE）登录」按钮（`issuer` 取现有 `jwt.issuer`） |
| `console.oidc_scopes` | `MEMTRACE_CONSOLE_OIDC_SCOPES` | `"openid profile"` | 授权码请求 scope（避免请求 IdP 未配置的自定义 scope 导致 `invalid_scope`；权限由后端 `jwt` scope/default_scopes 映射决定） |

## 登录与权限

- **Token 登录**：支持 `mtk_` API Key 或配置的 Bearer Token；默认仅存内存（刷新重输），可勾选「在本标签页会话中保持登录」存 `sessionStorage`（关闭标签页即清除，**绝不写 `localStorage`**）。
- **OIDC 授权码 + PKCE**：纯前端 PKCE（S256）跳转企业 IdP（如 Keycloak），`redirect_uri` 为 `<origin>/console/auth/callback`，回调在浏览器换 `access_token` 后直接以 Bearer 调用 API，无后端 Session 表。部署时需 IdP public client 允许控制台 origin（`Web Origins`）的 CORS。
- **权限门控**：按钮权限同时按当前 `token_scopes` 与空间 `inspect(effective_access)` 的 `effective_scopes` 计算，不满足权限时按钮置灰并提示缺少的具体 Scope；服务端每个接口独立强制 `ScopeName` 校验与空间 ACL/RLS 过滤（前端隐藏/置灰只是体验层）。

## 嵌入宿主裁剪（allowedViews / chrome）

支持在页面加载前通过 `window.__MEMTRACE_CONSOLE_OPTIONS__` 注入宿主选项：

- `allowedViews?: string[]`：可选视图 ID 集合（`overview`、`lab`、`episodes`、`assertions`、`procedures`、`blocks`、`jobs`、`proposals`）。传入后同时约束左树导航、模式切换跳转与 URL 深链：不在白名单的深链自动重写为第一个可用视图；传入空数组 `[]` 时 **fail-closed** 显示无可用视图提示，不回退到完整菜单。
- `chrome?: { navigation?, modeSwitcher?, createSpace? }`：控制外壳元素开关。

完整设计与后续阶段路线见 [`docs/research/05-p0-implementation-report.md`](../../docs/research/05-p0-implementation-report.md) 与同目录 01–04 文档。
