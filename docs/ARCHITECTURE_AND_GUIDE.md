# AgentBox 架构与使用说明 (v2.0.0)

**AgentBox**（原 `AntigravityBoxManager`）是一款纯 Rust（`eframe/egui` + 原生 Win32 API）编写的 **Sandboxie-Plus 多账号 AI Agent 隔离与共享管理器**，零反向代理、零 OAuth 托管，专注将 Sandboxie-Plus 的内核隔离能力适配到主流 AI 编程工具。

---

## 1. 模块结构

- `src/agents.rs`：声明式多 Agent 预设注册表（`BUILTIN_PRESETS`），统一定义 **Google Antigravity、Cursor、Windsurf、Claude Code、OpenAI GPT / Codex (桌面端 `Codex.exe` / `chatgpt-desktop.exe` + CLI)、Gemini CLI** 的共享路径、隔离路径、驻留回收进程、路径自动探测（含 `WindowsApps` 重解析点别名与 AppModel 注册表识别）与只读账号识别探针（含 Codex JWT 载荷只读提取邮箱与套餐计划）。
- `src/config.rs`：`config.json` 原子读写、损坏备份保护（`config.json.corrupt-*`）、v1 → v2 无损向后兼容升级（旧配置自动保持 `enabledAgents: ["antigravity"]` 不破坏现有沙盒；遗留的 `enableLocalRelay` / `localRelayPort` / `fullHostAccess` / `protectInstallDirs` / `customUpdaterItems` 字段读取时自动忽略、保存时不再写回；旧 `ideExe` / `agentCandidates` 与 `projectDirs` / `conflictDllDirs` 仅在反序列化时一次性迁移至 `customToolPaths` / `removed*` 清理队列并在同步后自清）、`managedInstallDirHistory` 持久化、Chrome `Local State` Profile 枚举与 MacType 冲突目录静默探测（`detect_mactype_dll_dirs()`）。
- `src/sandboxie.rs`：Sandboxie-Plus 核心引擎——全盘直通（`DontOpenForBoxed=n` / `BlockNetworkFiles=n` / `OriginalToken=y` / `OpenPipePath=A:\..Z:\` & `\Device\Mup\*`）与 GUI 安装目录只读保护作为**永久内置不变量**生效；按已启用预设汇总去重 `OpenFilePath` / `WriteFilePath` / `ReadFilePath` / `ClosedFilePath` / `LingerProcess`（含 `%LocalAppData%\AgentBox\*` 统一控制面隔离与 MacType 静默隔离，同步后自动清理历史遗留规则与 `managedInstallDirHistory`）；托管白名单过滤；时间戳轮转备份与原子写；无损隔离区影子迁移（`_agbm_quarantine`）；多目标进程与窗口可见性探测；严格 PID 完整性校验与沙盒归属分类（`Host` / `ManagedBox` / `UnmanagedBox` / `Unknown`）；统一通过 `prepare-box-in-box` 完成原生 Win32 沙盒内 Chrome Profile 绑定与启动自愈；GUI 防双开与 CLI 隔离 PowerShell 终端启动（全链路不探测、不注入任何代理配置）。
- `src/winapi.rs`：Win32 封装（UAC 提权、`MoveFileExW` 原子替换、`path_has_reparse_point_from_root_ex` 统一重解析点遍历、SCM `SbieSvc` 状态、`OpenProcess`+`QueryFullProcessImageNameW`、ToolHelp32 全机进程快照与 `(PID, 创建时间, 完整路径)` 精准身份复核、PE `GetFileVersionInfoW` 版本读取、`EnumWindows` 可见性检测与窗口唤起、Chrome 与系统 `UserChoice` ProgId 注册表探测、沙盒内 `HKCU`/`HKCR` Profile 写入与宿主机 `antigravity://` 协议屏蔽/恢复）。
- `src/updater.rs` 及 `src/updater/{detect,source,transport,trust,engine,tests}.rs`：零新增第三方 crate 的本机 AI Agent 程序更新引擎——固定维护 **9 个内置官方程序**（Antigravity Agent / IDE / `agy` CLI、OpenAI Codex CLI & 桌面端、Claude Code CLI、Gemini CLI、Cursor IDE、Windsurf IDE）；基于原生 WinHTTP（内置官方源 `WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`）、手动逐跳重定向与路径穿越校验、BCrypt SHA-256/512、Authenticode (`WinVerifyTrust` + 发布者 CN 核验)、缓存重解析点/硬链接防护、独占句柄 `FileRenameInfo` 便携原子替换、NSIS/Inno/npm/WinGet/Store/Portable 串行部署编排；多副本冲突保持 Fail-Closed 拦截并展示只读副本路径与「打开目录」（已移除自定义更新源、自定义直链 SSRF 与自动删除/卸载器）；并向额度模块复用目录祖先锁定与发布者核验原语（`verify_locked_publisher`、`open_verified_readonly_file`）。
- `src/quota.rs` 及 `src/quota/{http,codex,claude,antigravity,tests}.rs`：零新增第三方 crate 的**各账号只读额度查询引擎**，支持 **Antigravity（各托管沙盒与宿主机 via `agy usage --json`）、OpenAI Codex（档案库 / 宿主机 / 独立沙盒 via 原生 WinHTTP `chatgpt.com/backend-api/wham/usage`）与 Claude Code（宿主机 / 沙盒 via 原生 WinHTTP `api.anthropic.com/api/oauth/usage`）**；全链路严格只读（绝不触发 OAuth Refresh Token 轮换或回写凭据文件），含严格 HTTPS/域名固定/禁重定向 WinHTTP、账号去重与 `account_id` 工作区强匹配、内存内最新刷新 Token 择优、Antigravity 沙盒读前隔离预检与 Google LLC 签名锁定校验、输出白名单去秘钥化与解析内存放大上限。
- `src/ui.rs`：5 标签页极简异步暗色界面（Less is More，1.5 秒后台轮询）：
  - **「工作台」**：左栏沙盒列表 + 右栏当前沙盒控制区（运行状态、实际登录态、`结束沙盒`、`更多 ▾` 次级动作菜单——`打开隔离区` 仅存在时显示；Chrome / Codex 身份绑定——Codex 行在预设停用且未绑定时隐藏；变更才启用的 `应用` 按钮；GUI / CLI 启动行）；
  - **「账号」**：统一内联 `+ 添加账号` 面板（浏览器登录 / 从宿主机导入 / 从本地 JSON 导入 / 从已有沙盒导入单选切换，不阻塞后台 1.5s 登录轮询）、Codex 账号列表、宿主机状态栏（动态仅展示已启用预设）与宿主机 Codex 切换、默认折叠的 `Chrome Profiles` 与 `Chrome 扩展同步`；
  - **「额度」**：与 `is_busy` 完全解耦的集中额度看板，目标发现下沉至后台快照线程，由单持久协调线程调度受限并发池（HTTP 最多 4 路、Antigravity 最多 2 路），支持按厂商筛选、一键批量/单项按需刷新与即时取消、色阶进度条与重置倒计时、按账号指纹缓存失效防跨号串显，以及安全状态变更（`security_epoch`）自动中止陈旧查询；
  - **「更新」**：独立更新状态机驱动的本机内置 9 项程序更新中心（检查更新、一键更新全部、仅下载预缓存、缓存目录打开与安全清理、多副本冲突路径只读展示 +「打开目录」、两阶段精确冲突进程确认弹窗与部署后同步提醒）；
  - **「管理」**：统一收纳沙盒新建/纳管/编辑、单行 `Agent 预设`（展开查看/修改可执行路径）、按条件显示的默认折叠高级区（`运行选项` 仅在启用 `antigravity` 时显示 `enableCdpThemeDaemon`；`基础路径`；`宿主机协议辅助` 仅在启用 `antigravity` 或当前已屏蔽时提供 `antigravity://` 屏蔽/恢复）与 `打开 Sandboxie` 入口；顶部全局栏集中展示「刷新」「同步配置」与独立异常/登录恢复条。

---

## 2. 安全边界与设计约定

1. **托管白名单**：全新安装或重置损坏配置后名单为空，需要手动纳管。仅已存在且缺少名单的旧配置执行一次迁移。只同步和清理 `config.json` 中 `managedBoxes` 列表内的沙盒，绝不触碰无关沙盒。
2. **无损影子隔离区**：不直接删除残留影子文件，而是整体 `rename` 移入 `<沙盒目录>\_agbm_quarantine\<时间戳>\`，只补回宿主机缺失文件，冲突文件绝不覆盖宿主机。
3. **只读保护边界**：已启用 **GUI 应用**安装目录始终生成只读 `ReadFilePath`（永久开启，自动跳过 `nodejs` / `npm` / `bin` 等共享 CLI 运行时目录与 `WindowsApps` 重解析点别名，路径变更历史 `managedInstallDirHistory` 在「同步配置」移除旧规则后自动清空）；同时 Antigravity 的 `.gemini\antigravity\theme-patch` 始终以只读 `ReadFilePath` 挂载以防跨沙盒篡改共享脚本，且新配置默认关闭无鉴权本地 CDP 端口（`enableCdpThemeDaemon=false`，仅启用 Antigravity 预设时在「管理 → 运行选项」展示开关）。
4. **原生 Win32 沙盒内 Chrome Profile 绑定与 URL 转发**：运行中沙盒即时热写隔离的 `HKCU\Software\AgentBox\{BoundChromeExe,BoundChromeProfile}` 并将沙盒内 `HKEY_CLASSES_ROOT\{http,https,ChromeHTML,MSEdgeHTM,...}\shell\open\command` 指向 `"AgentBox.exe" "%1"`（兼容 `ShellExecuteW` 与 Rust `webbrowser-rs` / `codex login` 的 `AssocQueryStringW(ASSOCSTR_EXECUTABLE)`——彻底解决 `ASSOCSTR_EXECUTABLE` 剥离 `--profile-directory=...` 的问题）；沙盒内进程收到 `http/https` URL 后静默读取本沙盒绑定的 Chrome Profile 并直接拉起 `chrome.exe --profile-directory="<Profile>" -- "<URL>"`；通过 `--chrome-b64` / `--profile-b64` 消除 `Start.exe` 空格拆分，空闲沙盒不冷启（消除 `SBIE2308`），所有路径/Profile/URL 均经白名单校验且内置 `is_in_sandbox()` 硬保护，绝不会误写宿主机注册表。
5. **提权与故障安全防线（Fail-Closed）**：UAC 提权工作进程强制校验默认配置路径与 `SbieSvc` 受信任安装目录；INI 写入拒绝换行/控制字符/通配符并严格校验 UTF-16LE/BE 与 UTF-8 BOM 编码；影子迁移与登录态清理逐级校验祖先重解析点（Junction/Symlink）并采用 `CREATE_NEW` 随机临时文件；`OpenCredentials` 校验对不可读 INI 与 `Template=` 继承均 Fail-Closed；进程探测三态化（运行中 / 已停止 / 状态未知），状态未知时不执行迁移、重命名或删除。
6. **多开防串跑与 Unified Session 隔离边界（Antigravity）**：隔离每沙盒的 `daemon`、摘要与状态原子写文件（`conversation_summaries.db*`、`agyhub_summaries_proto.pb*`、`jetbox_summaries_proto.pb*`、`antigravity_state.pbtxt*`、`jetski_state.pbtxt*`、`installation_id*`）以及 Antigravity 2.41+ Unified Session 标记（`.gemini\antigravity-unified-session*`），避免沙盒 B 启动时误将沙盒 A 的进行中对话当成崩溃中断而双账号自动复跑或跨界 rename 失败；共享 `presence` 跨窗独占锁（`*.lock`）以保留原生 `OpenElsewhere` 提示。启动任意目标且启用 Antigravity 预设前均执行 Fail-Closed 隔离预检（`check_antigravity_auth_isolation_error`），并针对新盒全量隔断 / 老盒增量隔断 `gemini:antigravity-unified` WinCred 读穿（绝不误删老盒原有 `gemini:antigravity`）；凭据隔断或已绑定 Chrome Profile 写入失败时直接阻止拉起目标程序；重置登录态同步清理 `app_storage.json`、`credential-user-scope`、`.gemini\antigravity-unified-session*` 与 Gemini 登录文件及其临时副本。
7. **多账号隔离边界（OpenAI GPT / Codex 桌面端 + CLI）**：
   - **核心原则**：同一托管沙盒内的 ChatGPT / Codex 桌面端（`gpt_desktop`）与 Codex CLI（`codex_cli`）共用该沙盒的独立 GPT 账号；不同沙盒之间、以及沙盒与宿主机之间严格分账户隔离。
   - **隔离内容（`WriteFilePath`）**：OpenAI / ChatGPT / Codex Windows 凭据、`.codex\auth.json`、`auth.json.*`、`.agentbox_codex_profile`、`models_cache.json`、`installation_id`、`cap_sid`、`secrets`、`.sandbox-secrets`、`mcp-oauth-locks`、`sessions`、`archived_sessions`、`memories`、`history.jsonl`、`app-server-control`、`app-server-daemon`、`process_manager`、`.codex-global-state.*`、`*.sqlite*`（覆盖 `state_*` / `memories_*` / `thread_history_*` / `logs_*` / `goals_*` / `queue_*` / `turn_metadata_*` 与未来新增 SQLite 库）、`.sqlite-maintenance.lock`、`slash_command_usage.lock`、`tui-thread-reference-capabilities`、`node_repl`、`.sandbox`、`dictation-history`、`transcription-history.jsonl`、`chrome-native-hosts-v2.json`、`version.json`，以及桌面端 `%AppData%\{Codex,ChatGPT,OpenAI}`、`%LocalAppData%\OpenAI\Codex`、`%LocalAppData%\Packages\OpenAI.{Codex,ChatGPT}_*`。
   - **共享直通（`OpenFilePath`）**：代码目录、`.codex\{AGENTS.md,config.toml,skills,rules,plugins}` 与 `.agents`。
   - **防宿主机串号与多开防冲突守卫**：启动桌面端、CLI、`GPT 独立登录`（`codex login`）或执行「重置 GPT 登录态」前均通过统一预设预检 `check_preset_auth_isolation_error`（由 `BUILTIN_PRESETS` 直接派生各已启用预设隔离规则，同时覆盖 Cursor / Windsurf / Claude Code / Gemini CLI / Antigravity / Codex，`launch_target_in_box` 与 `wake_target_in_box` 双路径生效）核验 Sandboxie.ini 已同步完整隔离规则且不存在冲突 `OpenFilePath` / `OpenCredentials`；只要启用了 Codex 预设或绑定了 Codex 档案，从 AgentBox 启动任意目标均会自动写入 OpenAI WinCred 隔断墓碑且绑定档案写入失败时直接阻断拉起；Codex 凭据探针与登录入库校验要求实际非空凭据字段（拒绝 `{}` / `{"status":"initializing"}` 占位文件）。
   - **账号识别与 MSIX 说明**：只读解析 `.codex\auth.json` 中 `id_token` JWT 载荷提取邮箱与套餐类型（如 `alice@example.com (Pro)`，绝不暴露 Token/API Key），并去套餐后缀参与宿主机/跨沙盒防串号查重；兼容官方 MSIX `WindowsApps` 0 字节应用执行别名探测并跳过将 `WindowsApps` 写入 `ReadFilePath`（若商店版 MSIX 受 AppContainer 限制无法直接沙箱拉起，可在预设页指定解包/独立版 `ChatGPT.exe`，或先使用启动页「GPT 独立登录」+ Codex CLI）。
   - **可切换 Codex 认证档案库与 Google × Codex 自由组合**：
     - 独立档案库位于 `%LocalAppData%\AgentBox\codex_auth_profiles\<profile_id>.json`（由全局控面规则 `ClosedFilePath=%LocalAppData%\AgentBox\*` 严格禁止所有托管沙盒读取，避免跨档案凭据泄露），支持从宿主机、本地 JSON 文件或任意沙盒提取保存；
     - 每个托管沙盒的 `boxCodexAuthProfiles` 与 `boxChromeProfiles` 完全正交，可在启动页或管理页自由组合（沙盒独立 / 同步宿主机快照 `@host` / 指定档案），原子写入 `<box>\user\current\.codex\auth.json` 实现运行中热切换（解决沙盒内 Agent 指挥 Codex 时因 `WriteFilePath` 隐藏宿主机 `auth.json` 导致未授权的问题），且每次从 AgentBox 启动任意目标（Antigravity / IDE / Claude / Codex 等）前自动自愈；
     - 宿主机本身同样支持从档案库选择任意认证档案一键切换（`hostCodexAuthProfile`，首次切换前自动备份未纳管的原宿主机 `auth.json`）；切换走原绑定档案前或把某档案分配给新目标前，均自动扫描已跟踪该档案的沙盒/宿主机，将更新的 `last_refresh` Token 回写档案库；若多个沙盒或沙盒与宿主机共用同一 Codex 档案 / `@host`，会在快照、分配与启动反馈中显式提示 OAuth Refresh Token 并发轮换互踢风险。
   - **自动登录独占**：只选择确认已停止、无 Codex 账号且隔离规则合格的托管沙盒。登录占用期间暂停该沙盒的启动、身份切换、重置与管理操作。没有可用沙盒时在「管理」页新建登录专用沙盒并点击「同步配置」。
   - **中断恢复**：本地 AgentBox 目录下的 `pending_vault_codex_login.json` 只存路径、沙盒、Profile 与时间，备份另存于受保护的档案目录。重启后可选择还原清理或重新接管检测，等待 10 分钟后可继续或取消。入库后还原失败时通过顶部提示重试，无需重复入库。
   - **身份切换与重置**：后台先应用或校验，再保存绑定。Chrome 运行状态未知时暂停切换。磁盘操作完成后若保存失败，请重试，重启仍可能按旧配置应用。
   - **配置状态**：INI 读取失败、规则差异和上次重载失败单独显示。普通刷新不会消除重载告警，重新同步并成功重载后才清除；存在未消除的重载失败（`last_reload_error`）时同样锁定工作台启动/唤起、Codex 登录与账号重置操作，避免按未重载的旧规则拉起沙盒。管理子进程退出码 0 表示成功，1 表示操作失败，2 表示已写入但重载失败。启动时凭据隔断或档案绑定失败均阻断启动并弹窗提示。
8. **v1 → v2 无损升级**：直接复用原有 `config.json` 与 `D:\Program Files\Sandbox\<box>` 登录态，无需重新登录任何账号。
9. **Chrome 扩展与数据一键同步（按目标报告结果）**：
   - 在检测确认无 `chrome.exe` 运行后（Fail-Closed 防 LevelDB 锁冲突），一键完成两件事：
     1. 严格白名单复制勾选扩展的数据目录（`Local Extension Settings\<id>`、`Sync Extension Settings\<id>`、`IndexedDB\chrome-extension_<id>_0.indexeddb.{leveldb,blob}`，跳过 `LOCK`、全路径拦截重解析点/联接点、覆盖目标旧数据前自动备份至 `AgentBoxExtSyncBackup` 并轮转保留最近 3 份）。不复制浏览器 Cookie、密码或账号配置。扩展自身可能保存会话，请按需勾选。
     2. 仅为已勾选的商店扩展追加当前 Windows 用户的外部安装注册。非商店扩展只复制数据。
   - 切换源时剔除新源不存在的勾选项。单一目标失效后必须重新选择。复制失败时还原当前子目录，保留已完成的目录，后续目标不执行。检查结果弹窗中的还原状态和备份路径。
10. **零代理干预边界（Zero Proxy Config）**：AgentBox 完全不关注也不管理任何代理设置——不提供本地中继配置，不读取宿主机 WinINET `ProxyEnable` / `ProxyServer`，不向沙盒 RegHive、环境变量（`HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY`）或浏览器/CLI 启动参数注入任何代理信息，全部网络接管交由操作系统或外部网络工具（如透明接管/分流软件）统一处理。旧版 `config.json` 中遗留的 `enableLocalRelay` / `localRelayPort` 字段会在反序列化时静默忽略，再次保存配置后自动去除。
11. **全盘目录直通与多账号隔离共存边界（永久内置）**：
    - 全盘目录直通已升级为永久内置基线（不再保留 UI 开关与 `config.json` 配置位；读取旧版带 `"fullHostAccess":false` 或旧 `projectDirs`/`conflictDllDirs` 的配置时，将在反序列化后一次性将旧目录转入 `removedProjectDirs`/`removedConflictDllDirs` 并在下次「同步配置」时无损清出 `Sandboxie.ini`；同时若检测到宿主机安装了 MacType，仍会在后台静默写入对应 `ClosedFilePath` 避免渲染 DLL 注入崩溃）。
    - 同步时固定向每个托管沙盒写入全盘 `OpenPipePath=A:\`..`Z:\`（*Open for All*，对宿主机程序及沙盒内新编译/安装的二进制全部生效；绝不使用 `OpenPipePath=*`，确保 `\Device\NamedPipe\*` 命名管道隔离不被破坏）、`OpenPipePath=\Device\Mup\*`（放通 WSL `\\wsl.localhost\...` 与 UNC 网络路径）、`DontOpenForBoxed=n`、`BlockNetworkFiles=n`（并自动移除冲突的 `BlockNetworkFiles=y` / `DontOpenForBoxed=y` / `OriginalToken=n`）以及免费版 Sandboxie-Plus 原生支持的 `OriginalToken=y`（保留宿主机原始用户令牌，消除受限令牌导致的 `mklink`/junction 与开发工具链权限阻拦）。
    - **Antigravity 欢迎页保存**。当启用 Antigravity 预设时，同步会附加一条精确父目录规则 `WriteFilePath=|<user_home>\.gemini\antigravity`（仅匹配父目录句柄以便沙盒内原子重命名，状态和摘要按文件名通配隔离，`conversations`/`brain`/`presence` 仍共享；停用该预设后同步自动撤销）。
    - **高优先级隔离不变量**：依托 Sandboxie-Plus 经典优先级 `Closed > Write > Read > Open > Normal`（及 `UseRuleSpecificity=y` 下的精确路径优先），所有已启用预设的账号/凭据/运行态 `WriteFilePath`（含原子写通配后缀 `*` 与 `.gemini\antigravity-unified-session*`）、Sandboxie 自身虚拟 WinCred/PStore 存储 **`%SystemRoot%\SbiePst.dat*`**、OS 凭据与 Web Vault（`%LocalAppData%\Microsoft\{Credentials,Vault}` / `%AppData%\Microsoft\{Credentials,Vault}`）、Antigravity 更新器（`%LocalAppData%\antigravity-updater`）、跨沙盒根目录保护 `ClosedFilePath=<sandboxRootDir>\*`（同步覆盖 `[GlobalSettings]` 与任意沙盒段的 `FileRootPath`）、AgentBox 宿主机私有数据统一闭锁 `ClosedFilePath=%LocalAppData%\AgentBox\*`（自动淘汰早期窄规则 `codex_auth_profiles\*` 与 `updater_trust.json*`）、`ReadFilePath=<sandboxieDir>\Sandboxie.ini`、`ReadFilePath=<config.json>` 以及虚拟注册表 `RegHive` / WinCred Hook 均保持严格隔离。
    - 统一预设预检 `check_preset_auth_isolation_error`（含 `check_antigravity_auth_isolation_error` 与 `check_gpt_auth_isolation_error`）全量扫描所有重复 INI 段与模板继承，核验 `%SystemRoot%\SbiePst.dat*`、Credentials/Vault、跨沙盒与 `ClosedFilePath=%LocalAppData%\AgentBox\*`、`Sandboxie.ini`/`config.json` `ReadFilePath` 及对应预设全部核心 `WriteFilePath` 完整生效，且未开启 `OpenCredentials` / `Template=OpenProtectedStorage` / `NoSecurityIsolation` / `OpenProtectedStorage` / 冲突 `OpenIpcPath` / 冲突 `OpenKeyPath`（含 `\Registry\User\`、`HKEY_USERS\` 与系统全部 URL ProgId）后，仅放行直接位于 `[box_name]` 上、无进程前缀的裸盘符根路径 `OpenPipePath=X:\`；对未同步缺失规则、不安全跨盒根目录、`\Device\Harddisk*` / 未展开 `%VAR%`、通配符 `*` / `C:\*`、带进程前缀规则（含完整路径前缀如 `C:\Tools\app.exe,C:\`）、`OpenFilePath=C:\`、`[GlobalSettings]`/`[Template_*]` 继承开放规则及直接覆盖隔离路径的规则一律保持 Fail-Closed 拦截。
12. **本机 AI Agent 程序更新安全与信任边界**：
    - **独立目录、生效副本识别与多副本冲突拦截**：固定维护 9 个内置官方程序（不自动改动已启用 Agent 预设或沙盒隔离规则），按实际生效的安装形态（`Native` / `NpmGlobal` / `Winget` / `Msix` / `Portable` 与 `User` / `Machine`）执行精准探测（支持 WinGet 包 ID 白名单校验与数字防降级比对）；发现多副本冲突时保持 Fail-Closed（进入 `Status::InstallConflict` 并阻断自动更新），展开详情仅提供只读副本路径展示与「打开目录」由用户人工清理确认，不再提供高风险自动卸载或静默删除。
    - **传输、校验与缓存防护**：仅允许 HTTPS（手动逐跳验证重定向最多 5 跳、拒绝 URL 路径段 `.`/`..` 及 `%2e`/`%2f`/`%5c` 穿越同时保留合法签名查询串；内置官方源绑定厂商域名与精确存储桶前缀白名单并自动兼容系统代理/TUN Fake-IP；单构件大小上限 1 GiB、单次下载总超时 10 分钟）；下载文件落位于 `%LocalAppData%\AgentBox\updates\<id>\<version>\`，使用程序生成文件名、`CREATE_NEW` 临时文件与逐层祖先目录重解析点拦截；无预期摘要构件绝不复用磁盘缓存，便携替换改用独占句柄（`share_mode(0)`）+ `SetFileInformationByHandle(FileRenameInfo)` 消除重命名窗口 TOCTOU；严格区分下载、校验与允许部署三个独立状态，仅通过哈希/Authenticode 签名与发布者大小写无关核验、且产品身份匹配的构件允许静默部署（如 Windsurf 上游改名 `Devin*` 时自动拦截静默覆盖，仅允许下载核查）。对 `npm` 全局包装包通过 Win32 `FindFirstFileNameW` / `FindNextFileNameW` 逐一复核所有硬链接均严格位于 `<prefix>\node_modules\` 内方予放行，指向包目录之外的硬链接及缓存/便携/原生文件的硬链接一律继续拒绝。
    - **无通用提权入口与精确冲突关闭**：绝不新增通用提权 CLI 参数；用户级更新以普通权限运行，仅对已二次复核通过的内置机器级官方安装器直接通过 `ShellExecuteExW("runas")` 申请系统 UAC（区分用户取消与安装超时 `DeploymentUnknown`）；部署前按 `(PID, 创建时间, 完整映像路径)`、Node 参数跳过脚本识别与 Sandboxie `/listpids` 精确归属冲突进程，先统一对全部目标发送 `WM_CLOSE` 并共享 5 秒等待窗口（严格区分已退出与 `ERROR_ACCESS_DENIED`），超时后再由用户二次确认是否强制终止，绝不按 `node.exe` / `powershell.exe` 名称误杀或整箱终止。
    - **独立更新状态机与双向互锁**：检查与下载不占用 `is_busy` 或弹窗，不中断 1.5s 后台轮询与 Codex 登录轮询；进入冲突关闭、串行部署或 `DeploymentUnknown` 时自动锁定其他配置写操作与登录操作，并全局顶部提示 `DeploymentUnknown` 恢复条——「重新验证」发现版本稳定或目标已不再处于多副本冲突且无目标进程运行时允许显式解锁写入锁；存在活跃/异常 Codex 登录、沙盒内运行、管理员权限、配置损坏或 INI 读取/重载错误时一律拦截部署。
13. **各账号只读额度查询与安全边界**：
    - **纯只读与零互踢**：Codex 与 Claude Code 均严格基于本地已有 OAuth `access_token` 只读查询，绝不调用 Refresh Token 刷新端点、绝不写回任何 `auth.json` 或 `.credentials.json`；查询前对 JWT `exp` / `expiresAt` 做本地过期快失败；Codex 档案查询仅在内存中比对宿主机/已绑定沙盒（要求账号身份与 `account_id` 工作区双重匹配）的 `last_refresh` 择优取最新 Token，消除运行中沙盒并发轮换互踢风险。
    - **传输与凭据读取加固**：WinHTTP 仅允许 HTTPS 且精确匹配官方域名（`chatgpt.com`、`api.anthropic.com`），启用 `WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION` 杜绝 Bearer 重定向泄露，拒绝 CRLF/NUL 请求头注入与 1 MiB 超长响应，拒绝含非空 `"error"` 或缺少厂商特征字段的 HTTP 200 畸形载荷；本地凭据均通过祖先目录锁定 + `FILE_FLAG_OPEN_REPARSE_POINT` 验证句柄读取，沙盒路径必须通过权威 `Sandboxie.ini` 解析（失败即 Fail-Closed）。
    - **Antigravity 沙盒查询门控与防泄露**：管理员提权态、沙盒内运行、INI 读取/重载异常、登录占用态、安全代次（`security_epoch`）陈旧、或只读 `antigravity_launch_isolation` 判定尚未完成凭据隔断准备时一律 Fail-Closed 拦截；启动前对 `agy.exe` 强制执行目录锁定 + Google LLC Authenticode 发布者核验，并对 `Start.exe` 锁定常规文件句柄，支持取消信号即时中断等待；全部展示字段（分组、套餐、余额）均经白名单与凭据特征过滤，并设分组/窗口数量上限防内存放大。
    - **异步看板与指纹一致**：目标发现完全在后台快照线程中复用已解析 INI 执行；UI 采用单持久协调线程 + 可替换待执行槽位避免取消重启堆积线程，且完全不占用 `is_busy`；每条账号按 `identity_fingerprint` 缓存状态，账号切换时自动失效旧结果并丢弃迟到的旧在途事件。

---

## 3. 宿主机验收清单

1. 关闭旧版 `AgentBox.exe`，从宿主机直接双击根目录 **`AgentBox.exe`**。
2. 确认界面已升级为 **「工作台 / 账号 / 额度 / 更新 / 管理」** 5 个顶层标签页，且不再出现任何代理/中继配置项；原有托管沙盒、登录账号与 Chrome / Codex 绑定均原样继承（旧 `config.json` 若含 `enableLocalRelay` / `localRelayPort` 不报错且不丢失数据）。
3. 切到 **「额度」**，验证：
   - 顶部筛选胶囊（全部 / Antigravity / Codex / Claude Code）统计准确，Codex 档案与宿主机 `@host` 绑定徽章展示清晰；
   - 点击 **「查询全部」**（或切换分类后点击 **「查询 Codex」** 等）与单条卡片 **「刷新」**，验证 Antigravity 各沙盒（Gemini / Claude & GPT 5h/周窗口）、Codex 档案（5h/7天窗口与套餐）及 Claude Code（若已登录）均正常展示剩余百分比色阶进度条与重置倒计时；
   - 验证查询期间不阻塞切换其他标签页或 1.5s 状态轮询，点击 **「取消」** 可即时中断；Token 过期或未登录账号给出明确中文状态徽章且不泄露任何 Token 片段。
4. 切到 **「更新」**，验证：
   - 初始即展示全部 9 个内置程序的本地安装状态与版本号（无需联网等待）；
   - 点击 **「检查更新」**，核对各官方版本比对结果（如 Antigravity IDE `2.9.0 → 2.10.0`、Codex CLI、Antigravity CLI `agy` 等）及筛选器（全部 / 可更新 / 已安装 / 未安装）；
   - 对单个可更新程序分别验证 **「下载」**（进度条、取消、缓存复用与「打开位置」精准高亮）和 **「更新」**（冲突进程按宿主机/沙盒分组确认弹窗、优雅关闭、保留原目录静默覆盖、部署后自动重探版本及路径变更时的「同步配置」提醒）；
   - 若存在多副本冲突（如同时存在旧版与新版多个安装副本），确认详情卡片展示冲突状态及全部副本路径，可通过 **「打开目录」** 手动排查处理，并保持阻断自动部署直到冲突解除；
   - 点击 **「缓存 ▾」** 验证打开缓存目录与安全清理缓存。
4. 切到 **「管理」**，确认沙盒列表、单行 `Agent 预设`（含展开路径检查）、默认折叠的高级设置（`运行选项` 仅在启用 Antigravity 时可见、`基础路径` 与 `宿主机协议辅助`）正常可用，并点击右上角 **「同步配置」**。
   - 同步后检查 `Sandboxie.ini` 对应托管沙盒段：确认已写入 `OpenPipePath=A:\`..`Z:\`、`OpenPipePath=\Device\Mup\*`、`DontOpenForBoxed=n`、`BlockNetworkFiles=n`、`OriginalToken=y`、`ClosedFilePath=<沙盒根目录>\*`、`ClosedFilePath=%LocalAppData%\AgentBox\*`、`ReadFilePath=<Sandboxie.ini>`；原有 `BlockNetworkFiles=y`、遗留 `projectDirs`/`conflictDllDirs` 与旧窄规则（`codex_auth_profiles\*`、`updater_trust.json*`）已移除，且 `config.json` 已清空 `removedProjectDirs` / `removedConflictDllDirs` / `managedInstallDirHistory`。
   - 从沙盒内启动任意 Agent / 隔离终端，验证：① 可在任意宿主机盘符/工作目录直接读写文件、执行 `mklink /J` 与编译运行新生成二进制，且文件真实落在宿主机而非沙盒 `drive\` 影子目录；② 无法读取其他沙盒的数据目录或 `%LocalAppData%\AgentBox\` 档案库；③ 不同沙盒内 Google / Codex 登录态依然相互独立不串号。
5. 切到 **「账号」**，点击 **「+ 添加账号」** 确认内联面板的 4 种添加模式（浏览器登录 / 从宿主机导入 / 从本地 JSON 导入 / 从已有沙盒导入）切换流畅，宿主机 Codex 切换与默认折叠的 `Chrome Profiles` / `Chrome 扩展同步` 正常可用。
6. 回到 **「工作台」**，验证左栏选盒、右栏身份绑定（变更后 `应用` 按钮高亮可用）、`更多 ▾` 次级动作菜单，以及 GUI 防双开/后台唤起与 CLI 隔离 PowerShell 终端启动（且终端内无 `AgentBox` 注入的 `HTTP_PROXY` 等代理变量）。
   - 选中正在运行的沙盒，确认标题右侧的 **「结束沙盒」** 可用。点击会终止该沙盒内的全部进程。沙盒已停止、状态未知、配置忙碌或待重载、在沙盒内运行时，按钮保留原位并禁用，悬停可查看原因。
   - 沙盒被登录会话占用时，**「结束沙盒」** 和 **「更多 ▾」** 同时隐藏。等待授权期间只能通过顶部 **「取消并还原」** 结束该登录流程。
