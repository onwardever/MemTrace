# MemTrace Personal Release Notes 模板与 FAQ

> 用途：`.github/workflows/personal-release.yml` 在自动创建 GitHub Release 时会内嵌精简安全说明并自动附加 `generate_release_notes` 生成的提交摘要。本模板用于手动发布或在 Release 页面补充完整用户说明（`<...>` 为发布前替换占位符）。所有安全提示只陈述核对哈希与系统放行步骤，不诱导用户关闭全局安全防护。

---

## MemTrace Personal `<版本号>`（日期：`<YYYY-MM-DD>`）

### 1. 本版本主要更新

- `<新增功能 1>`
- `<修复问题 1>`
- `<兼容性说明：数据目录 schema user_version、是否与旧版本互读、回滚注意事项>`

### 2. 下载产物清单与完整性核对

| 平台 / 架构 | 产物类型 | 文件命名模式 | 说明 |
| --- | --- | --- | --- |
| Windows x64 | 单文件便携二进制 | `memtrace-personal-<ver>-windows-x64.exe` | 内嵌 Web 管理界面 + MCP stdio/HTTP，免安装（命令行 `serve`） |
| Windows x64 | Tauri NSIS 桌面安装包 | `memtrace-personal-desktop-<ver>-windows-x64-setup.exe` | 桌面窗口形态，关闭窗口自动 checkpoint 退出 |
| macOS arm64（Apple Silicon） | 便携二进制压缩包 | `memtrace-personal-<ver>-macos-arm64.tar.gz` | `tar -xzf` 解压出 `memtrace-personal`（已保留 0755 可执行权限），运行 `./memtrace-personal serve` |
| macOS arm64（Apple Silicon） | 桌面 DMG 镜像 | `memtrace-personal-desktop-<ver>-macos-arm64.dmg` | 打开 DMG 后把 `MemTrace Personal.app` 拖入 Applications |
| macOS x86_64（Intel） | 便携二进制压缩包 | `memtrace-personal-<ver>-macos-x64.tar.gz` | 适用于 Intel Mac（当前发布 CI 桌面 `.dmg` 仅构建 Apple Silicon 档；解压后 `tar -xzf` 即可运行） |
| Linux x86_64 | 便携二进制压缩包 | `memtrace-personal-<ver>-linux-x64.tar.gz` | 免 Docker，内置捆绑 SQLite；`tar -xzf` 解压后直接运行 `./memtrace-personal serve` |
| Linux x86_64 | Tauri 桌面安装包 | `memtrace-personal-desktop-<ver>-linux-x64.deb` / `memtrace-personal-desktop-<ver>-linux-x64.AppImage` | Debian/Ubuntu `.deb` 或通用 `.AppImage`（需系统有 WebKitGTK 4.1 运行库） |

上表命名与 CI 收集脚本 `scripts/personal-release-bundle.py` 的输出完全一致（全部是无空格 ASCII 文件名；GitHub Release 上传不会改写文件名，因此下载后可直接用 `sha256sum -c SHA256SUMS.txt` 逐文件核对）。发布 CI 在汇总阶段只收集 `memtrace-personal*` 文件，GUI 冒烟截图等测试附件单独作为 GitHub Actions workflow artifact 提供下载，不混入 Release。每个 Release 附件都附带统一的 **`SHA256SUMS.txt`**（格式 `<SHA-256>  <文件名>`）。**运行任何下载产物前，建议先核对哈希与官方 Release 页面列出的值一致**：

- **Linux**：
  ```bash
  sha256sum -c SHA256SUMS.txt
  ```
- **macOS**：
  ```bash
  shasum -a 256 -c SHA256SUMS.txt
  ```
- **Windows PowerShell**：
  ```powershell
  Get-FileHash -Algorithm SHA256 .\memtrace-personal-<ver>-windows-x64.exe
  # 与 SHA256SUMS.txt 中对应行的 64 位十六进制字符串逐字符比对（大小写不敏感）。
  ```

### 3. 当前代码签名与公证状态

`<如实填写：例如“当前发布构建未配置代码签名证书与 Apple 公证”或“Windows 已使用 <证书主体> 签名；macOS 已签名并公证”。不要写与事实不符的“已签名”。>`

若构建未签名/未公证，且你已核对下载文件 SHA-256 无误，首次运行的常规放行方式：

- **Windows SmartScreen（蓝色提示窗口）**：
  1. 点击「**更多信息**」；
  2. 再点击「**仍要运行**」。
  - 便携版 `.exe` 直接双击即可默认启动本地服务并自动打开浏览器界面（也可在终端运行 `.\memtrace-personal-<ver>-windows-x64.exe serve`，或加 `mcp --stdio` 等子命令作纯后台运行）；桌面窗口请使用 NSIS `-setup.exe` 安装版。
- **macOS Gatekeeper（提示无法验证开发者）**：
  1. 在 Finder 中找到下载的 App，按住 Control 点击（或右键点击）选择「**打开**」，在弹窗中再次点击「打开」；或
  2. 打开「系统设置 → 隐私与安全性」，向下滚动到安全性提示区域，点击「**仍要打开**」；
  3. 如明确只需移除**这一个 App** 的隔离标记（无需修改全局 SIP 或 Gatekeeper 设置），可执行：
     ```bash
     xattr -dr com.apple.quarantine "/Applications/MemTrace Personal.app"
     ```
- **Linux / macOS 便携 `.tar.gz` 包**：`tar -xzf memtrace-personal-<ver>-<plat>-<arch>.tar.gz` 解压出 `memtrace-personal`（归档内已保存 `0755` 权限），直接 `./memtrace-personal`（无参默认启动本地服务并打开浏览器）或 `./memtrace-personal serve` 即可运行。
- **桌面版双模（合二为一）**：桌面程序本地库内嵌于进程内，双击只开窗口、不闪 shell；其可执行文件本身同时支持 `mcp --stdio` 等子命令（此时纯后台运行、不开窗口），「挂给本机 AI」生成/自检的配置直接指向桌面程序自身，桌面窗口开着也能被本机 AI 同时挂载读写。

### 4. 快速开始（单文件便携版）

```bash
# 1. 启动本地个人界面（只绑 127.0.0.1；终端 stderr 会打印一次性 #t= 配对链接并自动打开浏览器）
#    不带子命令直接运行 memtrace-personal 默认等价于 serve
memtrace-personal serve

# 2. 另一个窗口需要新配对链接时（10 分钟一次性有效，不复制 server_token 到剪贴板）：
memtrace-personal auth-url

# 3. 挂给本机 AI（Claude Code / Cursor / Claude Desktop / VS Code）：
# 打开 Web 界面左侧「挂给本机 AI」，点「stdio 真实自检」确认通过后，复制配置或安全代写（自动 .bak 备份）。
```

---

## 常见问答（FAQ）

**Q1：个人版和 `memtrace-server`（Docker/PG 团队版）是什么关系？数据能互迁吗？**
A：两者共享同一纯记忆内核 crate 与同一 `.mtrace` 包格式。个人库可导出签名 `.mtrace` 交给未修改的团队版 Server 原生导入；团队 Server 导出的空间 `.mtrace` 也可在个人版 P-06 页或 CLI 预检后导入为独立新空间。导入技能一律落 `candidate` 待确认，向量仅在维度和模型指纹一致时直接复用，否则自动重嵌。个人版不引入多租户/RLS/多分支 ACL 治理，`tags`/`collections` 属本地组织标签不写入 `.mtrace` 14 类契约记录。

**Q2：多个 AI 工具同时挂载同一个个人库会不会锁死或丢数据？**
A：不会。stdio 模式下每个宿主拉起自己的 `mcp --stdio` 子进程，所有实例共享 SQLite WAL（单写 Actor 串行提交事务）；`serve` 与多个 stdio 子进程可共存。但**整库覆盖恢复（`restore --from`）必须关闭全部 `serve` 和 `mcp` 进程**，否则会被排他锁拒绝（`MTX-DATABASE-IN-USE`）。详见 [运维、故障恢复与升级手册](./operations-and-recovery.md)。

**Q3：为什么团队 Server 导入后查历史 `known_at` 只看到最新状态，而个人版能看到完整历史？**
A：这是未修改的团队 Server 原生导入器的既定实现：Server 在导入发布提交上把每个断言的最新状态折叠为一次提交发布，不为历史中间状态生成独立历史提交；Personal 导入器在 `into_new_space` 模式下会完整重放包内 `branch_history` 区间事件，因此 Personal 导入空间保留了源包的完整分支历史回放能力。

**Q4：我需要设置密码或 Token 才能使用吗？**
A：个人版是单用户本机信任模型。stdio MCP 免 Token（子进程通过本机管道通信）；Web `serve` 强制只绑 `127.0.0.1`，首次通过 10 分钟一次性 `#t=` 链接换取 `HttpOnly; SameSite=Strict` Cookie 配对，配合 Host/Origin/自定义头校验防网页 CSRF 与 DNS rebinding。若从其他机器访问个人 Web 界面不在默认支持范围内（设计上禁止绑 `0.0.0.0`）。

**Q5：如何彻底删除某条隐私记忆？**
A：在时间线详情或整理建议中使用「擦除」对应入口（或 `memtrace_correct` `mode="erase"`）：底层触发器强制把正文与内容哈希清空为墓碑状态，保留元数据审计位，导出 `.mtrace` 和 Markdown 时也只导出墓碑不导出正文。已经导出到外部或已导入到其他库的副本需要另行删除。

**Q6：更换嵌入模型后为什么搜索结果一开始没有 dense 命中？**
A：切换模型后 Personal 只查询与当前 profile `model_fingerprint` 和 `dim` 完全一致的向量，绝不用旧模型向量混算相似度；后台重嵌任务执行期间自动回退 BM25/图/时间通道。可在 Web 设置页或导入后使用 `--wait-reembed` 等待重嵌完成。
