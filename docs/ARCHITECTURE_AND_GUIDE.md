# AgentBox 架构与使用说明 (v2.0.0)

**AgentBox**（原 `AntigravityBoxManager`）是一款纯 Rust（`eframe/egui` + 原生 Win32 API）编写的 **Sandboxie-Plus 多账号 AI Agent 隔离与共享管理器**，零反向代理、零 OAuth 托管，专注将 Sandboxie-Plus 的内核隔离能力适配到主流 AI 编程工具。

---

## 1. 模块结构

- `src/agents.rs`：声明式多 Agent 预设注册表（`BUILTIN_PRESETS`），统一定义 **Google Antigravity、Cursor、Windsurf、Claude Code、OpenAI GPT / Codex (桌面端 + CLI)、Gemini CLI** 的共享路径、隔离路径、驻留回收进程、路径自动探测（含 `WindowsApps` 重解析点别名与 AppModel 注册表识别）与只读账号识别探针（含 Codex JWT 载荷只读提取邮箱与套餐计划）。
- `src/config.rs`：`config.json` 原子读写、损坏备份保护（`config.json.corrupt-*`）、v1 → v2 无损向后兼容升级（旧配置自动保持 `enabledAgents: ["antigravity"]` 不破坏现有沙盒）、Chrome `Local State` Profile 枚举。
- `src/sandboxie.rs`：Sandboxie-Plus 核心引擎——按已启用预设汇总去重 `OpenFilePath` / `WriteFilePath` / `ReadFilePath` / `ClosedFilePath` / `LingerProcess`；托管白名单过滤；时间戳轮转备份与原子写；无损隔离区影子迁移（`_agbm_quarantine`）；多目标进程与窗口可见性探测；原生 Win32 沙盒内 Chrome Profile 绑定与启动自愈；GUI 防双开与 CLI 隔离 PowerShell 终端启动。
- `src/winapi.rs`：Win32 封装（UAC 提权、`MoveFileExW` 原子替换、`GetLocalTime`、SCM `SbieSvc` 状态、`OpenProcess`+`QueryFullProcessImageNameW`、`EnumWindows` 可见性检测与窗口唤起、Chrome 与系统 `UserChoice` ProgId 注册表探测、`HKCR`/`HKCU` 写入）。
- `src/ui.rs`：4 标签页高内聚异步暗色界面（1.5 秒后台轮询、精简「工作台」、带一键隔离自动入库 Codex 登录与 Chrome 扩展同步的「账号与认证」、统一 `Sandboxie.ini` 规则的「沙盒与规则」、合并 Agent 预设/网络中继/系统路径的「工具与系统」）。

---

## 2. 安全边界与设计约定

1. **托管白名单**：全新安装或重置损坏配置后名单为空，需要手动纳管。仅已存在且缺少名单的旧配置执行一次迁移。只同步和清理 `config.json` 中 `managedBoxes` 列表内的沙盒，绝不触碰无关沙盒。
2. **无损影子隔离区**：不直接删除残留影子文件，而是整体 `rename` 移入 `<沙盒目录>\_agbm_quarantine\<时间戳>\`，只补回宿主机缺失文件，冲突文件绝不覆盖宿主机。
3. **只读保护边界**：`protectInstallDirs=true` 时对已启用的 **GUI 应用**安装目录生成 `ReadFilePath`（自动跳过 `nodejs` / `npm` / `bin` 等共享 CLI 运行时目录）；同时 Antigravity 的 `.gemini\antigravity\theme-patch` 始终以只读 `ReadFilePath` 挂载以防跨沙盒篡改共享脚本，且新配置默认关闭无鉴权本地 CDP 端口（`enableCdpThemeDaemon=false`，按需勾选开启）。
4. **原生 Win32 沙盒内 Chrome Profile 绑定与 URL 转发**：运行中沙盒即时热写隔离的 `HKCU\Software\AgentBox\{BoundChromeExe,BoundChromeProfile}` 并将沙盒内 `HKEY_CLASSES_ROOT\{http,https,ChromeHTML,MSEdgeHTM,...}\shell\open\command` 指向 `"AgentBox.exe" "%1"`（兼容 `ShellExecuteW` 与 Rust `webbrowser-rs` / `codex login` 的 `AssocQueryStringW(ASSOCSTR_EXECUTABLE)`——彻底解决 `ASSOCSTR_EXECUTABLE` 剥离 `--profile-directory=...` 的问题）；沙盒内进程收到 `http/https` URL 后静默读取本沙盒绑定的 Chrome Profile 并直接拉起 `chrome.exe --profile-directory="<Profile>" -- "<URL>"`；通过 `--chrome-b64` / `--profile-b64` 消除 `Start.exe` 空格拆分，空闲沙盒不冷启（消除 `SBIE2308`），所有路径/Profile/URL 均经白名单校验且内置 `is_in_sandbox()` 硬保护，绝不会误写宿主机注册表。
5. **提权与故障安全防线（Fail-Closed）**：UAC 提权工作进程强制校验默认配置路径与 `SbieSvc` 受信任安装目录；INI 写入拒绝换行/控制字符/通配符并严格校验 UTF-16LE/BE 与 UTF-8 BOM 编码；影子迁移与登录态清理逐级校验祖先重解析点（Junction/Symlink）并采用 `CREATE_NEW` 随机临时文件；`OpenCredentials` 校验对不可读 INI 与 `Template=` 继承均 Fail-Closed；进程探测三态化（运行中 / 已停止 / 状态未知），状态未知时不执行迁移、重命名或删除。
6. **多开防串跑边界（Antigravity）**：隔离每沙盒的 `daemon` 与摘要运行态（`conversation_summaries.db*`、`agyhub_summaries_proto.pb`、`jetbox_summaries_proto.pb`），避免沙盒 B 启动时误将沙盒 A 的进行中对话当成崩溃中断而双账号自动复跑；共享 `presence` 跨窗独占锁（`*.lock`）以保留原生 `OpenElsewhere` 提示，同步时自动清理冲突旧规则。
7. **多账号隔离边界（OpenAI GPT / Codex 桌面端 + CLI）**：
   - **核心原则**：同一托管沙盒内的 ChatGPT / Codex 桌面端（`gpt_desktop`）与 Codex CLI（`codex_cli`）共用该沙盒的独立 GPT 账号；不同沙盒之间、以及沙盒与宿主机之间严格分账户隔离。
   - **隔离内容（`WriteFilePath`）**：OpenAI / ChatGPT / Codex Windows 凭据、`.codex\auth.json`、`auth.json.*`、`.agentbox_codex_profile`、`models_cache.json`、`installation_id`、`cap_sid`、`secrets`、`.sandbox-secrets`、`mcp-oauth-locks`、`sessions`、`archived_sessions`、`memories`、`history.jsonl`、`app-server-control`、`app-server-daemon`、`process_manager`、`.codex-global-state.*`、`*.sqlite*`（覆盖 `state_*` / `memories_*` / `thread_history_*` / `logs_*` / `goals_*` / `queue_*` / `turn_metadata_*` 与未来新增 SQLite 库）、`.sqlite-maintenance.lock`、`slash_command_usage.lock`、`tui-thread-reference-capabilities`、`node_repl`、`.sandbox`、`dictation-history`、`transcription-history.jsonl`、`chrome-native-hosts-v2.json`、`version.json`，以及桌面端 `%AppData%\{Codex,ChatGPT,OpenAI}`、`%LocalAppData%\OpenAI\Codex`、`%LocalAppData%\Packages\OpenAI.{Codex,ChatGPT}_*`。
   - **共享直通（`OpenFilePath`）**：代码目录、`.codex\{AGENTS.md,config.toml,skills,rules,plugins}` 与 `.agents`。
   - **防宿主机串号与多开防冲突守卫**：启动桌面端、CLI、`GPT 独立登录`（`codex login`）或执行「重置 GPT 登录态」前均通过 `check_gpt_auth_isolation_error` 核验 Sandboxie.ini 已同步完整 GPT `WriteFilePath`（含 `sessions` / `memories` / `history.jsonl` / `*.sqlite*`）且不存在冲突 `OpenFilePath` / `OpenCredentials`；只要启用了 Codex 预设，从 AgentBox 启动任意目标（含 Antigravity / IDE / Claude 等间接调用 `codex` 的场景）均会自动写入 OpenAI WinCred 隔断墓碑（绝不触碰宿主机，亦保留 `%LocalAppData%\OpenAI\Codex\bin` helper 二进制），避免 Copy-on-Write 透读宿主机账号。
   - **账号识别与 MSIX 说明**：只读解析 `.codex\auth.json` 中 `id_token` JWT 载荷提取邮箱与套餐类型（如 `alice@example.com (Pro)`，绝不暴露 Token/API Key），并去套餐后缀参与宿主机/跨沙盒防串号查重；兼容官方 MSIX `WindowsApps` 0 字节应用执行别名探测并跳过将 `WindowsApps` 写入 `ReadFilePath`（若商店版 MSIX 受 AppContainer 限制无法直接沙箱拉起，可在预设页指定解包/独立版 `ChatGPT.exe`，或先使用启动页「GPT 独立登录」+ Codex CLI）。
   - **可切换 Codex 认证档案库与 Google × Codex 自由组合**：
     - 独立档案库位于 `%LocalAppData%\AgentBox\codex_auth_profiles\<profile_id>.json`（由 `ClosedFilePath=%LocalAppData%\AgentBox\codex_auth_profiles\*` 严格禁止所有托管沙盒读取，避免跨档案凭据泄露），支持从宿主机、本地 JSON 文件或任意沙盒提取保存；
     - 每个托管沙盒的 `boxCodexAuthProfiles` 与 `boxChromeProfiles` 完全正交，可在启动页或管理页自由组合（沙盒独立 / 同步宿主机快照 `@host` / 指定档案），原子写入 `<box>\user\current\.codex\auth.json` 实现运行中热切换（解决沙盒内 Agent 指挥 Codex 时因 `WriteFilePath` 隐藏宿主机 `auth.json` 导致未授权的问题），且每次从 AgentBox 启动任意目标（Antigravity / IDE / Claude / Codex 等）前自动自愈；
     - 宿主机本身同样支持从档案库选择任意认证档案一键切换（`hostCodexAuthProfile`，首次切换前自动备份未纳管的原宿主机 `auth.json`）；切换走原绑定档案前或把某档案分配给新目标前，均自动扫描已跟踪该档案的沙盒/宿主机，将更新的 `last_refresh` Token 回写档案库；若多个沙盒或沙盒与宿主机共用同一 Codex 档案 / `@host`，会在快照、分配与启动反馈中显式提示 OAuth Refresh Token 并发轮换互踢风险。
   - **自动登录独占**：只选择确认已停止、无 Codex 账号且隔离规则合格的托管沙盒。登录占用期间暂停该沙盒的启动、身份切换、重置与管理操作。没有可用沙盒时在「沙盒与规则」新建登录专用沙盒并同步。
   - **中断恢复**：本地 AgentBox 目录下的 `pending_vault_codex_login.json` 只存路径、沙盒、Profile 与时间，备份另存于受保护的档案目录。重启后可选择还原清理或重新接管检测，等待 10 分钟后可继续或取消。入库后还原失败时通过顶部提示重试，无需重复入库。
   - **身份切换与重置**：后台先应用或校验，再保存绑定。Chrome 运行状态未知时暂停切换。磁盘操作完成后若保存失败，请重试，重启仍可能按旧配置应用。
   - **配置状态**：INI 读取失败、规则差异和上次重载失败单独显示。普通刷新不会消除重载告警，重新同步并成功重载后才清除。管理子进程退出码 0 表示成功，1 表示操作失败，2 表示已写入但重载失败。启动时凭据隔断失败会弹窗提示。
8. **v1 → v2 无损升级**：直接复用原有 `config.json` 与 `D:\Program Files\Sandbox\<box>` 登录态，无需重新登录任何账号。
9. **Chrome 扩展与数据一键同步（按目标报告结果）**：
   - 在检测确认无 `chrome.exe` 运行后（Fail-Closed 防 LevelDB 锁冲突），一键完成两件事：
     1. 严格白名单复制勾选扩展的数据目录（`Local Extension Settings\<id>`、`Sync Extension Settings\<id>`、`IndexedDB\chrome-extension_<id>_0.indexeddb.{leveldb,blob}`，跳过 `LOCK`、全路径拦截重解析点/联接点、覆盖目标旧数据前自动备份至 `AgentBoxExtSyncBackup` 并轮转保留最近 3 份）。不复制浏览器 Cookie、密码或账号配置。扩展自身可能保存会话，请按需勾选。
     2. 仅为已勾选的商店扩展追加当前 Windows 用户的外部安装注册。非商店扩展只复制数据。
   - 切换源时剔除新源不存在的勾选项。单一目标失效后必须重新选择。复制失败时还原当前子目录，保留已完成的目录，后续目标不执行。检查结果弹窗中的还原状态和备份路径。

---

## 3. 宿主机验收清单

1. 关闭旧版 `AntigravityBoxManager.exe`，从宿主机直接双击根目录 **`AgentBox.exe`**。
2. 确认原有 4 个托管沙盒（`runaanis06`、`maquisnoeleen`、`wwcc671`、`AG_PRO4`）、登录账号、Chrome Profile 绑定均原样继承且保持绿色同步状态。
3. 切到 **「适配 Agent 预设」**，确认自动探测到了本机的 `Claude Code`、`Codex`、`Gemini CLI` 路径；按需勾选启用的预设并点一次 **「一键同步托管配置」**。
4. 回到 **「账号沙箱启动」**，验证：
   - GUI 工具（Antigravity Agent / IDE / Cursor / Windsurf）前台运行时灰显防双开、后台隐藏时可一键唤起；
   - CLI 工具（Claude Code / Codex / Gemini CLI）点击后弹出带彩色沙盒边框的隔离 PowerShell 终端且工作目录在你的项目目录下。
5. 验收完成后即可把外层文件夹名手动改为 `E:\Projects\AgentBox`（并同步更新反重力项目设置里的工作区路径）。
