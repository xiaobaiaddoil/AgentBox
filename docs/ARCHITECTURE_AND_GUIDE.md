# AntigravityBoxManager 架构与使用说明 (v1.1.0)

本工具是使用纯 Rust（`eframe/egui` + 原生 Win32 API）编写的 Sandboxie-Plus 多账号可视化管理器，目标是在 Windows 单机上安全多开 Google Antigravity（Agent / IDE / CLI），**零反向代理、零 OAuth 托管**，实现账号严格隔离与工作区/对话/插件共享。

---

## 1. 隔离与共享边界

### 严格隔离（`WriteFilePath`：宿主机文件对沙盒不可见，独立写入沙盒）
- **账号与凭据**：`%LocalAppData%\Microsoft\Credentials`、`%AppData%\Microsoft\Credentials`、`%AppData%\Antigravity`、`%AppData%\Antigravity IDE`、`.gemini\google_accounts.json`、`.gemini\oauth_creds.json`
- **进程通信端口锁（A1）**：`.gemini\antigravity\daemon`（防止沙盒读取宿主机的 `hub_*.json` 端口与 `csrfToken` 造成串号）
- **运行时摘要缓存与断点续跑状态**：`.gemini\antigravity\{conversation_summaries.db*,agyhub_summaries_proto.pb}`、`.gemini\antigravity-cli\{conversation_summaries.db*,jetbox_summaries_proto.pb}`（防止沙盒 B 启动时把沙盒 A 正在运行的 `CASCADE_RUN_STATUS_RUNNING` 对话误判为“服务端崩溃中断”并自动接管复跑，导致双账号重复发请求与并发写坏对话库；历史对话仍通过 `conversations/` 自动索引同步）
- **设备/实例标识**：`.gemini\installation_id`、`.gemini\antigravity\installation_id`、`.gemini\antigravity\antigravity_state.pbtxt`、`.gemini\antigravity-cli\installation_id`、`.gemini\antigravity-cli\jetski_state.pbtxt`
- **主题守护进程锁**：`%LocalAppData%\Temp\ag-theme-daemon-*`

### 全局共享（`OpenFilePath`：沙盒与宿主机直通读写）
- **项目、对话与跨窗互斥锁**：`.gemini\config\projects`、`.gemini\config\config.json`、`.gemini\antigravity\{conversations,brain,annotations,presence}`（其中 `presence` 仅含 0 字节 Windows 独占文件锁 `<conv_id>.lock`，不含任何账号/Token/端口，共享后可触发 Antigravity 原生 `OpenElsewhere` 跨窗占用识别）
- **CLI & IDE 共享数据（B8）**：`.gemini\antigravity-cli\{conversations,brain,annotations,implicit,presence,history.jsonl,settings.json}`、`.gemini\antigravity-ide`
- **插件、MCP、Skills 与扩展**：`.gemini\config\{plugins,sidecars,node_modules,mcp_config.json}`、`.gemini\antigravity\{plugin_data,sidecar_data,theme-patch,mcp}`、`.gemini\{extensions,hooks,GEMINI.md,settings.json,projects.json,trustedFolders.json}`、`.agents`、`.antigravity-ide`
- **用户代码目录**：`config.json` 中 `projectDirs` 列表

### 只读保护、冲突屏蔽与自动回收（B3 / B7）
- **安装目录只读（`ReadFilePath`，可在设置页开关）**：保护 Agent / IDE 安装目录，防止沙盒内触发自动更新生成约 600 MB 的私有副本导致版本分叉。
- **冲突 DLL 屏蔽（`ClosedFilePath`）**：按 `config.json` 中 `conflictDllDirs` 配置生成（如 `D:\OS\MacType\*`），不再硬编码本机路径。
- **孤儿主题守护进程自动回收（`LingerProcess=node.exe`）**：当沙盒内 Agent 与 IDE 均退出后，Sandboxie 自动回收残留的 `node.exe` 主题守护进程，使沙盒干净归零；只要 Agent 或 IDE 仍在运行，不影响沙盒终端里的 `node.exe`。

---

## 2. 安全机制

1. **托管白名单（A3）**：仅同步、检查和清理 `config.json` 中 `managedBoxes` 列出的沙盒；`Sandboxie.ini` 中其他非纳管沙盒（如浏览器一次性沙盒）逐字不碰。首次从 v1.0.0 升级会自动把现有非系统沙盒迁入白名单。
2. **无损隔离区影子迁移（A2）**：同步遇到沙盒内残留影子文件时，不再直接删除，而是整体 `rename` 移入 `<沙盒目录>\_agbm_quarantine\<时间戳>\`；仅将宿主机缺失的文件无损补回，已存在冲突文件绝不覆盖宿主机，并在界面提示和提供「打开隔离区」按钮。
3. **时间戳备份与原子写入（A4）**：每次改写 `Sandboxie.ini` 前生成独立时间戳备份 `Sandboxie.ini.<YYYYMMDD-HHMMSS>.bak`（保留最新 10 份），编辑+同步合并为单次内存修改，写入采用临时文件 + `MoveFileExW` 原子替换。
4. **损坏配置保护（A5）**：`config.json` 解析失败时自动备份为 `config.json.corrupt-<时间戳>` 并禁止自动保存，直到用户修复或主动点击重置。
5. **可选 CDP 调试端口（C2）**：启动页可按需勾选/取消「加载主题/汉化/统计（需开启本地 CDP 调试端口）」，默认开启以保持兼容；追求更高隔离时可取消勾选。
6. **Chrome Profile 绑定（C1 原生 Win32 写入 + 启动自愈）**：在「编辑 / 新建与托管名单」中可为单个沙盒选择对应的 Chrome Profile，点击「保存并应用绑定」后：
   - 沙盒**正在运行**时，通过内置原生 Win32 子命令（`--action apply-chrome-profile-in-box`）直接写入该沙盒虚拟 `HKCR\<ProgId>\shell\open\command`（动态覆盖系统 `UserChoice` 如 `MSEdgeHTM`、以及 `ChromeHTML`/`http`/`https`），零 `reg.exe`、零临时文件、不碰宿主机；
   - 沙盒**未启动**时，仅写入 `config.json`，不冷启空沙盒（根治 `SBIE2308`），待每次「启动 Agent / IDE」拉起该沙盒时自动顺手写入并自愈（清空沙盒内容后下次启动也能自动恢复绑定）。

---

## 3. 多开并发注意事项（B8）

由于 `projects`、`config.json`、`settings.json`、`conversations` 与 CLI 历史为多实例共享：
- 多个沙盒窗口**同时聊不同对话**或**轮流接续**正常；
- 摘要缓存与运行态（`conversation_summaries.db*`、`agyhub_summaries_proto.pb`）已按沙盒隔离，新开沙盒不会再误将其他沙盒正在运行的对话当作崩溃任务自动接管复跑；`presence` 跨窗锁已共享，若在其他窗口打开同一对话可触发原生 `OpenElsewhere` 占用提示；
- 仍请避免两个窗口在同一时刻并发新建/修改项目、修改全局设置，或在同一条对话中手动并发发送消息。

---

## 4. 宿主机验收清单

> 若开发/编译在沙盒内完成，以下涉及宿主机 `Sandboxie.ini` 与真实沙盒运行的步骤须在**宿主机直接双击 `AntigravityBoxManager.exe`** 完成验收：

1. **升级迁移与同步**：首次启动后确认 `config.json` 已自动生成 `managedBoxes`（包含原有 4 个沙盒）；点击「一键同步托管配置」，确认 4 个沙盒全部变绿，且 `Sandboxie-Plus` 目录下生成带时间戳的 `.bak` 文件。
2. **A1 与防串跑隔离验证**：同步后检查各沙盒 `Sandboxie.ini` 包含 `WriteFilePath=...\.gemini\antigravity\daemon`、`WriteFilePath=...\.gemini\antigravity\conversation_summaries.db*`、`WriteFilePath=...\.gemini\antigravity\agyhub_summaries_proto.pb` 与 `OpenFilePath=...\.gemini\antigravity\presence`（且不含旧对立规则）；在沙盒 A 保持一条对话运行的同时启动沙盒 B，确认沙盒 B 不会在 `language_server.log` 中出现 `Resuming N conversation(s) interrupted by server restart` 且不会在侧边栏误显示沙盒 A 的对话为运行中，同时列表无「账号重复」红色警告。
3. **B7 只读保护验证**：确认在 `protectInstallDirs=true` 下，沙盒内 Agent 与 IDE 均能正常启动、无崩溃；宿主机自动更新不受影响。
4. **B8 共享验证**：在一个沙盒中新建项目并在项目下发起一条对话，确认宿主机与其他沙盒可见。
5. **C1 实验验证**：在编辑页为一个沙盒选择对应 Chrome Profile，点「应用绑定到沙盒」再点「测试沙盒打开链接」，观察宿主机 Chrome 是否自动在对应 Profile 中打开 `accounts.google.com`。
