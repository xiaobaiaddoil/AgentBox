<p align="center">
  <img src="assets/icon.png" alt="AgentBox Logo" width="112" height="112" />
</p>

# AgentBox

> **纯本地、零反代（Zero-Proxy）的多账号 AI Agent 沙箱工作区管理器**  
> 基于 **Rust**（`eframe/egui` + 原生 Win32 API）与开源 Windows 内核沙箱 **[Sandboxie-Plus](https://github.com/sandboxie-plus/Sandboxie)** 深度适配。

---

## 为什么做 AgentBox？

当你拥有多个付费 AI 编程订阅（Google One AI Pro / Claude Pro / ChatGPT Plus / Cursor Pro 等），想要在一台 Windows 电脑上**同时多开、各自保持独立登录态与同步记录**，同时又不想触碰任何第三方反向代理、API 中转或 OAuth Token 托管工具（避免触发官方风控与封禁风险）时：

- **100% 官方原版直连**：绝不启动本地代理端口、绝不读取或托管你的 OAuth Token，所有网络流量由官方客户端直连官方服务器。
- **账号严格隔离**：利用 Sandboxie-Plus 内核级文件系统与注册表重定向，将每个账号的 Windows 凭据库、会话目录、设备标识（`installation_id` / `machineId`）和本地后台端口锁（`daemon` / `presence`）完全锁死在各自沙盒内。
- **宿主机全盘目录开发无阻**：默认开启「全盘直通宿主机目录」（可在「管理 → 运行选项」随时切换），通过全盘 `OpenPipePath=A:\..Z:\`、`OpenPipePath=\Device\Mup\*`（支持 WSL/UNC）、`DontOpenForBoxed=n`、`BlockNetworkFiles=n` 与原生用户令牌 `OriginalToken=y`，让沙盒内任意 Agent 及其派生的所有工具链/子进程直接读写宿主机全部目录不受阻，同时依托更高优先级的 `WriteFilePath` / `ClosedFilePath` / 虚拟注册表 / 凭据隔离死守多账号防串号边界。

---

## 支持的主流 AI Agent 预设

| AI Agent 工具 | 形态 | 严格隔离内容 (`WriteFilePath`) | 共享直通内容 (`OpenFilePath`) |
| :--- | :--- | :--- | :--- |
| **Google Antigravity** (Agent + IDE + CLI) | Electron + CLI | Windows 凭据、`%AppData%\Antigravity*`、`oauth_creds.json`、`installation_id`、`daemon`、摘要运行态 (`conversation_summaries.db*` / `*_summaries_proto.pb`)、主题守护进程锁 | 代码目录、项目/对话本体、`presence` 跨窗锁、插件、主题汉化、MCP、Skills、CLI 历史 |
| **Cursor IDE** | Electron IDE | `%AppData%\Cursor`（含登录态与 `machineId`）、`.cursor\ide_state.json` | 代码目录、`.cursor\extensions`、`mcp.json`、`rules`、`.agents` |
| **Windsurf IDE** | Electron IDE | `%AppData%\Windsurf`、`installation_id`、`user_settings.pb` | 代码目录、`.windsurf\extensions`、`mcp_config.json`、`memories`、`.agents` |
| **Claude Code (CLI)** | 终端 CLI | `.claude.json`（OAuth 账号）、`%AppData%\Claude`、`telemetry`、`session-env` | 代码目录、`.claude\{skills,plugins,projects,sessions,settings.json,CLAUDE.md,history.jsonl}` |
| **OpenAI GPT / Codex** (桌面端 + CLI) | Desktop App + CLI | OpenAI WinCred、`.codex\{auth.json*,models_cache.json,installation_id,cap_sid,secrets,sessions,archived_sessions,memories,history.jsonl,app-server-daemon,.codex-global-state*,*.sqlite*}`、`%AppData%\{Codex,ChatGPT,OpenAI}`、`%LocalAppData%\OpenAI\Codex`、`%LocalAppData%\Packages\OpenAI.{Codex,ChatGPT}_*`（桌面端与 CLI 同沙盒共用独立账号、跨沙盒隔离） | 代码目录、`.codex\{AGENTS.md,config.toml,skills,rules,plugins}`、`.agents` |
| **Gemini CLI** | 终端 CLI | `.gemini\{google_accounts.json,oauth_creds.json,installation_id,state.json}` | 代码目录、`.gemini\{GEMINI.md,settings.json,extensions,hooks,history,trustedFolders.json}`、`.agents` |

---

## 核心特性

1. **托管白名单机制**：仅管理 `config.json` 中 `managedBoxes` 列表内的沙盒，绝不修改你在 Sandboxie-Plus 中用于其他用途的无关沙盒。
2. **无损影子隔离区（Quarantine）**：清理沙盒残留影子文件时绝不直接删除，而是整体移入 `<沙盒目录>\_agbm_quarantine\<时间戳>\`，只补回宿主机缺失文件，冲突文件绝不覆盖宿主机。
3. **时间戳轮转备份 + 原子写入**：每次同步前自动生成 `Sandboxie.ini.<YYYYMMDD-HHMMSS>.bak`（保留最新 10 份），并通过 Win32 `MoveFileExW` 原子替换写入。
4. **Google × Codex 独立账号集合与自由组合**：
   - **原生 Win32 沙盒内 Chrome Profile 绑定**：为每个账号沙盒绑定对应的 Chrome Profile（自动识别 Chrome `Local State`），仅写入该沙盒内部虚拟注册表，不改动宿主机默认浏览器；运行中即时生效，空闲沙盒随启动自动应用与自愈。
   - **独立 Codex 认证档案库 & 宿主机切换**：将多个独立 Codex `auth.json` 托管在 `%LocalAppData%\AgentBox\codex_auth_profiles`（自动通过 `ClosedFilePath` 阻断沙盒跨档案偷读），支持从宿主机、本地 JSON 文件或任意沙盒提取入库；每个沙盒可与 Chrome Profile 独立组合启用指定 Codex 档案（或同步宿主机快照），运行中热切换无需重启，切换前自动回写刷新后的 Token；亦支持将任意档案一键切换为宿主机当前 Codex 认证（首次自动备份原宿主机登录态）。
5. **防重复启动 & 后台窗口一键唤起**：实时探测沙盒内 GUI 进程与可见主窗口——前台已运行时灰显禁用防双开，隐藏在后台时支持一键唤起至前台。
   - **CLI 目录**　在「工作台」选中沙盒，填写现有绝对目录（支持 UNC）并保存。配置按沙盒存入 `boxCliWorkdirs`，对下次启动的 AGY、Claude Code、Codex 和 Gemini CLI 生效。清空后保存或目录失效时使用用户主目录，主目录也不可用时使用当前目录。
   - **首次使用 Zsh**　先点击右上角「同步配置」，确保该沙盒有 `WriteFilePath=%LocalAppData%\Temp\agentbox_cli_*.sh`。缺少此规则时会停止启动并提示同步。
   - **终端选择**　优先用独立 Windows Terminal 窗口启动 Zsh。只有商店别名、找不到可用的 `wt.exe`、对应配置缺失或不可读、没有非提权配置档，或参数包含分号、换行符或空字符时，直接用控制台启动 Zsh（`DirectZsh`），保留原目录。找不到可用的 Zsh 时回退到 PowerShell。
6. **全盘直通与跨盒/冲突防护**：默认提供「沙盒全盘直通宿主机目录（开发无阻）」开关（关闭可无损回退至 `projectDirs` 共享白名单），并自动通过 `ClosedFilePath` 阻断跨沙盒根目录与 Codex 认证档案库偷读、通过 `ReadFilePath` 只读保护 `Sandboxie.ini` 与 GUI 安装目录、通过 `ClosedFilePath` 屏蔽 MacType 等冲突钩子 DLL、通过 `LingerProcess=node.exe` 自动回收孤儿守护进程。
7. **本机 AI Agent 程序更新中心（下载 + 校验 + 静默部署）**：内置 9 个主流 AI Agent 程序（Antigravity Agent / IDE / `agy` CLI、OpenAI Codex CLI & 桌面端、Claude Code CLI、Gemini CLI、Cursor IDE、Windsurf IDE）与可扩展自定义程序（`npm` / `WinGet` / `GitHub Release` / `HTTPS 直链`），零新增第三方依赖（原生 WinHTTP + BCrypt SHA-256/512 + Authenticode 发布者校验），支持仅下载预缓存与全自动一键更新（部署前精确识别宿主机与各沙盒冲突进程并分步确认关闭，保留原安装目录静默覆盖，路径变更后自动提示同步只读保护规则）。

---

## 快速开始

### 前置依赖
- Windows 10 / 11 (x64)
- 已安装并启动 **[Sandboxie-Plus](https://github.com/sandboxie-plus/Sandboxie)**（免费开源的标准沙盒模式即可，无需赞助者证书）

### 从源码编译
```powershell
cargo test
cargo build --release
Copy-Item target\release\AgentBox.exe .\AgentBox.exe -Force
```

### 使用方式
1. 参考 [config.example.json](./config.example.json) 配置，或直接从宿主机双击运行 `AgentBox.exe`（从旧版 `AntigravityBoxManager` 升级会自动无损继承原有 `config.json` 与全部已登录沙盒）。
2. 在 **「管理」** 页的 **「Agent 预设」** 中勾选你本机需要多账号隔离的 AI Agent 工具。
3. 点击右上角 **「同步配置」**（自动按需 UAC 提权写入 `Sandboxie.ini` 并重载）。
4. 回到 **「工作台」**，选中对应沙盒即可配置 Chrome / Codex 身份绑定并一键启动 GUI 或隔离终端（多账号入库与宿主机切换统一在 **「账号」** 页完成；本机 AI Agent 程序检查更新、下载缓存与一键静默部署统一在 **「更新」** 页完成）。

详细架构与隔离边界说明请参阅 [docs/ARCHITECTURE_AND_GUIDE.md](./docs/ARCHITECTURE_AND_GUIDE.md)。

---

## 致谢（Acknowledgments）

本项目专注于为本机 **Sandboxie-Plus** 提供面向 AI Agent 多账号工作流的配置编排与可视化控制，所有底层内核级文件系统重定向、注册表虚拟化与凭据隔离能力均依托于开源社区的杰出贡献：

- **[Sandboxie-Plus](https://github.com/sandboxie-plus/Sandboxie)**（DavidXanatos 及全体开源贡献者）：感谢团队持续维护并开源如此强大、稳定的 Windows 沙箱引擎，使零反代、零风险的多账号隔离开发成为可能。
- **[egui / eframe](https://github.com/emilk/egui)**：提供轻量、原生无黑框的即时模式 Rust GUI 框架。
- **[windows-sys](https://github.com/microsoft/windows-rs)** & **[rfd](https://github.com/PolyMeilex/rfd)**：提供安全高效的原生 Win32 API 与系统文件对话框绑定。
