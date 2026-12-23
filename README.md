<p align="center">
  <img src="assets/icon.png" alt="AgentBox Logo" width="112" height="112" />
</p>

# AgentBox

> **纯本地、零反代（Zero-Proxy）的多账号 AI Agent 沙箱工作区管理器**  
> 基于 **Rust**（`eframe/egui` + 原生 Win32 API）与开源 Windows 内核沙箱 **[Sandboxie-Plus](https://github.com/sandboxie-plus/Sandboxie)** 深度适配。

---

## 为什么做 AgentBox？

当你拥有多个付费 AI 编程订阅（Google One AI Pro / Claude Pro / ChatGPT Plus / Cursor Pro 等），想要在一台 Windows 电脑上**同时多开、各自保持独立登录态与同步记录**，同时又不想触碰任何第三方反向代理、API 中转或 OAuth Token 托管工具时：

- **100% 官方原版直连**：绝不启动本地代理端口、绝不托管或转发 OAuth Token，全部流量由官方客户端直连官方服务器。
- **账号严格隔离**：依托 Sandboxie-Plus 内核级文件系统与注册表重定向，将每个账号的 Windows 凭据库、会话目录、设备标识（`installation_id` / `machineId`）和本地后台端口锁（`daemon` / `app-server-daemon`）隔离在各自沙盒内。
- **全盘直通与防串号并存（永久内置不变量）**：内置 `DontOpenForBoxed=n`、`BlockNetworkFiles=n`、`OriginalToken=y`、各盘符根目录 `OpenPipePath` 与 `\Device\Mup\*`（支持 WSL / UNC），让沙盒内 Agent 与开发工具链直接读写宿主机项目目录；同时以更高优先级的 `WriteFilePath` / `ClosedFilePath` / `ReadFilePath` / 虚拟注册表守住跨沙盒与多账号隔离边界。

---

## 支持的主流 AI Agent 预设

| AI Agent 工具 | 形态 | 严格隔离内容 (`WriteFilePath`) | 共享直通内容 (`OpenFilePath`) |
| :--- | :--- | :--- | :--- |
| **Google Antigravity** (Agent + IDE + `agy` CLI) | Electron + CLI | Windows 凭据、`.gemini\antigravity-unified-session*`、`%AppData%\Antigravity*`、`oauth_creds.json*`、`installation_id*`、`daemon`、摘要运行态 (`conversation_summaries.db*` / `*_summaries_proto.pb*`)、主题守护锁 | 代码目录、项目/对话本体、`presence` 跨窗锁、插件、主题汉化（只读保护）、MCP、Skills、CLI 历史 |
| **Cursor IDE** | Electron IDE | `%AppData%\Cursor`（含登录态与 `machineId`）、`.cursor\ide_state.json*` | 代码目录、`.cursor\extensions`、`mcp.json`、`rules`、`.agents` |
| **Windsurf IDE** | Electron IDE | `%AppData%\Windsurf`、`installation_id*`、`user_settings.pb*` | 代码目录、`.windsurf\extensions`、`mcp_config.json`、`memories`、`.agents` |
| **Claude Code (CLI)** | 终端 CLI | `.claude.json*`（OAuth 账号）、`.claude\.credentials.json*`、`%AppData%\Claude`、`telemetry`、`session-env` | 代码目录、`.claude\{skills,plugins,projects,sessions,settings.json,CLAUDE.md,history.jsonl}` |
| **OpenAI GPT / Codex** (桌面端 + CLI) | Desktop App + CLI | OpenAI WinCred、`.codex\{auth.json*,models_cache.json*,installation_id*,cap_sid*,secrets,sessions,archived_sessions,memories,history.jsonl,app-server-control,app-server-daemon,process_manager,.codex-global-state*,*.sqlite*}`、`%AppData%\{Codex,ChatGPT,OpenAI}`、`%LocalAppData%\OpenAI\Codex`、`%LocalAppData%\Packages\OpenAI.{Codex,ChatGPT}_*` | 代码目录、`.codex\{AGENTS.md,config.toml,skills,rules,plugins}`、`.agents` |
| **Gemini CLI** | 终端 CLI | `.gemini\{google_accounts.json*,oauth_creds.json*,installation_id*,state.json*}` | 代码目录、`.gemini\{GEMINI.md,settings.json,extensions,hooks,history,trustedFolders.json}`、`.agents` |

---

## 核心功能

界面收敛为 **「工作台 / 账号 / 额度 / 更新 / 管理」** 5 个异步暗色标签页：

1. **托管白名单与无损隔离区**
   - 全新安装默认为空白名单，仅管理 `config.json` 中 `managedBoxes` 列出的沙盒，不触碰无关沙盒。
   - 清理残留影子文件时绝不直接删除，而是整体移入 `<沙盒目录>\_agbm_quarantine\<时间戳>\`。
   - 每次同步前自动轮转备份 `Sandboxie.ini.<YYYYMMDD-HHMMSS>.bak`（保留最新 10 份），并通过 Win32 `MoveFileExW` 原子替换写入。
2. **Google × Codex 独立账号与自由组合**
   - **沙盒内 Chrome Profile 绑定**：自动识别 Chrome `Local State`，仅写入沙盒内部虚拟注册表，不改动宿主机默认浏览器；启动/运行中自动应用与自愈。
   - **独立 Codex 认证档案库**：托管在 `%LocalAppData%\AgentBox\codex_auth_profiles`（受 `ClosedFilePath` 保护，禁止跨沙盒读取）；支持独立临时登录沙盒（`AgentBox_CodexLogin`）自动登录、从宿主机/本地 JSON/已有沙盒导入、运行中热切换及宿主机一键切换（首次自动备份原宿主机登录态）。
   - **账号显示名可编辑**：Codex 账号列表支持行内编辑自定义显示名称（持久化至 `codexProfileNames`），导入邮箱保持只读。
3. **CLI 隔离终端启动（WT + Zsh 优先 & 按沙盒独立工作目录）**
   - 内置 **Antigravity `agy` CLI**（`agy_cli`）、Claude Code CLI、Codex CLI、Gemini CLI 一键启动。
   - **按沙盒独立 CLI 目录**（`boxCliWorkdirs`）：在「工作台 → 工具启动 → CLI 目录」为每个沙盒独立设置绝对目录（支持 UNC），清空或失效时自动回退至用户主目录；重命名/移除沙盒时自动迁移/清理。
   - **终端选择与安全防护**：
     - 跳过 Microsoft Store / MSIX `\WindowsApps\wt.exe` 别名（避免沙盒内 `CreateProcess` 失败）；
     - `PATH` 中存在非打包便携版 `wt.exe` 时，显式绑定同发行版非提权 Profile（`-p <guid>`）并用 `-w new new-tab` 启动独立窗口（规避提权转发引号问题 [WT #12597](https://github.com/microsoft/terminal/issues/12597)），保留 Macaron/Nerd Font/补全外观；
     - 缺少便携版 WT、无安全非提权 Profile 或参数含分号/控制字符时自动回退 `DirectZsh`（保留原目录，仍读取优化版 Zsh 配置），无 Zsh 时回退 PowerShell；
     - 启动引导脚本采用 BCrypt 32 位十六进制随机名、`create_new(true)` 独占创建、目录祖先锁与首行 `rm -f` 自删除，受 `WriteFilePath=%LocalAppData%\Temp\agentbox_cli_*.sh` 精确隔离（**首次使用 Zsh 前请先点一次「同步配置」**）；
     - 仅透传安全的 MSYS2/Zsh 初始化环境变量，阻断代理与 `CODEX_HOME` 覆写；`codex_cli` 自动显式绑定 `<user_home>\.codex`，并在帮助信息包含完整 `--no-daemon` 选项时自动启用（规避 `codex-cli 0.180+` 的 `app-server-daemon` 私有目录 ACL 校验问题）。
4. **只读账号额度看板（「额度」）**
   - 零新增第三方依赖，严格只读查询（绝不触发 OAuth Refresh Token 轮换或回写凭据）：支持 **Antigravity**（via `agy usage --json`）、**OpenAI Codex**（via WinHTTP `wham/usage`）与 **Claude Code**（via WinHTTP `oauth/usage`），按厂商筛选、批量/单项按需刷新与安全状态变更自动取消。
5. **本机内置 9 项 AI Agent 更新中心（「更新」）**
   - 固定维护 9 个内置官方程序（Antigravity Agent / IDE / `agy` CLI、OpenAI Codex CLI & 桌面端、Claude Code CLI、Gemini CLI、Cursor IDE、Windsurf IDE）。
   - 基于原生 WinHTTP + BCrypt SHA-256/512 + Authenticode 发布者校验，支持预缓存下载、精确识别宿主机与各沙盒冲突进程并分步确认关闭、保留原目录静默覆盖；多副本冲突保持 Fail-Closed 展示只读路径与「打开目录」。
6. **开机自启与原生 Win32 系统托盘**
   - 在「管理 → 运行选项」提供全局 **开机自启**（写入 `HKCU\...\Run`，启动时带 `--minimized` 静默进托盘，只读感知任务管理器 `StartupApproved` 禁用状态，内置 `is_in_sandbox()` 防误写守卫）与 **关闭时隐藏到托盘**（`closeToTray`，默认开启）。
   - 零第三方托盘依赖：独立托盘线程、左键单击/双击唤醒主窗口、动态右键菜单、Explorer 重启（`TaskbarCreated`）自动恢复、跨实例单开唤醒。
7. **防双开与后台窗口唤起**
   - 实时探测沙盒内 GUI 进程与主窗口可见性，前台已运行时防双开，隐藏在后台时支持一键唤起至前台。

---

## 目录结构

```text
AgentBox/
├── src/
│   ├── main.rs          # CLI 入口（--minimized、沙盒内预置器/URL 转发/额度助手）
│   ├── agents.rs        # 6 大 AI Agent 预设注册表、路径探测与账号探针
│   ├── config.rs        # config.json 原子读写、损坏备份保护与版本兼容
│   ├── sandboxie.rs     # Sandboxie-Plus 配置编排、隔离校验、WT+Zsh/CLI 启动引擎
│   ├── tray.rs          # 原生 Win32 系统托盘线程、菜单与跨实例唤醒
│   ├── winapi.rs        # Win32 封装（UAC、重解析点、进程快照、自启注册表、虚拟注册表）
│   ├── ui.rs            # 5 标签页异步暗色 egui 界面与布局回归测试
│   ├── quota.rs         # 只读额度查询协调器（及 src/quota/ 子模块）
│   └── updater.rs       # 内置 9 项官方程序更新引擎（及 src/updater/ 子模块）
├── docs/
│   └── ARCHITECTURE_AND_GUIDE.md
├── assets/
│   └── icon.png
├── build.rs
├── Cargo.toml
├── Cargo.lock
└── config.example.json
```

---

## 快速开始

### 前置依赖
- Windows 10 / 11（x64）
- 已安装并启动 **[Sandboxie-Plus](https://github.com/sandboxie-plus/Sandboxie)**（免费开源标准模式即可）
- （可选）如需在沙盒内使用完整 Windows Terminal 外观承载 Zsh，请下载官方非打包便携版 Windows Terminal（`Microsoft.WindowsTerminal_*_x64.zip`）解压到普通目录（**不要**放在 `%LocalAppData%\AgentBox\`，该目录在沙盒内被 `ClosedFilePath` 屏蔽）并加入 `PATH`

### 从源码编译与验证
```powershell
# 运行单元测试（离线、锁定依赖）
cargo test --offline --locked --bin AgentBox

# 静态检查
cargo clippy --offline --locked --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings

# 构建 Release 可执行文件
cargo build --offline --locked --release --target-dir target/release_stage --bin AgentBox
Copy-Item target\release_stage\release\AgentBox.exe .\AgentBox.exe -Force
```

> 若从仓库克隆首次构建，去掉 `--offline` 以便 Cargo 拉取 `Cargo.lock` 中锁定的依赖。

### 使用步骤
1. 从宿主机双击运行 `AgentBox.exe`（本地配置保存在同目录 `config.json`，已通过 `.gitignore` 排除，切勿提交到仓库）。
2. 在 **「管理」** 页启用需要的 **Agent 预设**，新建或纳管需要隔离的沙盒。
3. 点击右上角 **「同步配置」**（按需 UAC 提权写入 `Sandboxie.ini` 并执行重载）。
4. 回到 **「工作台」**，为每个沙盒配置 Chrome / Codex 绑定及独立的 **CLI 目录**，即可一键启动 GUI 或隔离终端。

详细架构、隔离规则与宿主机验收清单请参阅 [docs/ARCHITECTURE_AND_GUIDE.md](./docs/ARCHITECTURE_AND_GUIDE.md)。

---

## 隐私与安全说明

- `.gitignore` 默认排除 `config.json`、`config.json.corrupt-*`、`*.bak`、`*.exe` 与 `/target`，避免本机账号列表、路径和二进制产物误入 Git 仓库。
- 所有 OAuth 凭据、Chrome Profile、Sandboxie 沙盒数据均仅保留在本机；仓库中不包含任何真实 Token、私钥或个人配置。
- `AgentBox` 运行在沙盒内时自动禁用宿主机注册表/自启写入与托管配置修改。

---

## 常见问题

- **商店版 `wt.exe` 在沙盒内报错无法启动**：`\WindowsApps\wt.exe` 是 MSIX 应用执行别名，Sandboxie 内无法通过 `CreateProcess` 直接启动。AgentBox 已自动跳过商店别名：若未配置便携版 WT 会直接用控制台运行 Zsh；放入非打包便携版 WT 并加入 `PATH` 后即可恢复完整 WT 外观。
- **提示「请先点击右上角同步配置，使 CLI 引导脚本隔离规则生效」**：新版需要 `WriteFilePath=%LocalAppData%\Temp\agentbox_cli_*.sh` 规则以保证沙盒内 Zsh 与宿主机写入路径一致，点击一次「同步配置」即可。
- **Codex CLI 报 `app-server-daemon: path is not private to the current user`**：常见于 `.codex` 携带 `CodexSandboxUsers:(OI)(CI)(RX)` 可继承权限。AgentBox 启动 `codex_cli` 时会在检测到支持 `--no-daemon` 后自动附加该参数，无需修改宿主机 ACL。

---

## 致谢（Acknowledgments）

- **[Sandboxie-Plus](https://github.com/sandboxie-plus/Sandboxie)**（DavidXanatos 及全体开源贡献者）：提供稳定可靠的 Windows 内核级沙箱隔离引擎。
- **[egui / eframe](https://github.com/emilk/egui)**：轻量高效的即时模式 Rust GUI 框架。
- **[windows-sys](https://github.com/microsoft/windows-rs)** & **[rfd](https://github.com/PolyMeilex/rfd)**：原生 Win32 API 与系统对话框绑定。
