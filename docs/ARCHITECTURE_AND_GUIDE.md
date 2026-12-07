# AgentBox 架构与使用说明 (v2.0.0)

**AgentBox**（原 `AntigravityBoxManager`）是一款纯 Rust（`eframe/egui` + 原生 Win32 API）编写的 **Sandboxie-Plus 多账号 AI Agent 隔离与共享管理器**，零反向代理、零 OAuth 托管，专注将 Sandboxie-Plus 的内核隔离能力适配到主流 AI 编程工具。

---

## 1. 模块结构

- `src/agents.rs`：声明式多 Agent 预设注册表（`BUILTIN_PRESETS`），统一定义 **Google Antigravity、Cursor、Windsurf、Claude Code、OpenAI Codex、Gemini CLI** 的共享路径、隔离路径、驻留回收进程、路径自动探测与只读账号识别探针。
- `src/config.rs`：`config.json` 原子读写、损坏备份保护（`config.json.corrupt-*`）、v1 → v2 无损向后兼容升级（旧配置自动保持 `enabledAgents: ["antigravity"]` 不破坏现有沙盒）、Chrome `Local State` Profile 枚举。
- `src/sandboxie.rs`：Sandboxie-Plus 核心引擎——按已启用预设汇总去重 `OpenFilePath` / `WriteFilePath` / `ReadFilePath` / `ClosedFilePath` / `LingerProcess`；托管白名单过滤；时间戳轮转备份与原子写；无损隔离区影子迁移（`_agbm_quarantine`）；多目标进程与窗口可见性探测；原生 Win32 沙盒内 Chrome Profile 绑定与启动自愈；GUI 防双开与 CLI 隔离 PowerShell 终端启动。
- `src/winapi.rs`：Win32 封装（UAC 提权、`MoveFileExW` 原子替换、`GetLocalTime`、SCM `SbieSvc` 状态、`OpenProcess`+`QueryFullProcessImageNameW`、`EnumWindows` 可见性检测与窗口唤起、Chrome 与系统 `UserChoice` ProgId 注册表探测、`HKCR`/`HKCU` 写入）。
- `src/ui.rs`：4 标签页异步暗色界面（1.5 秒后台轮询、动态多 Agent 启动栏、预设管理页、托管名单与 Chrome Profile 绑定页、系统路径与安全设置页）。

---

## 2. 安全边界与设计约定

1. **托管白名单**：只同步和清理 `config.json` 中 `managedBoxes` 列表内的沙盒，绝不触碰无关沙盒。
2. **无损影子隔离区**：不直接删除残留影子文件，而是整体 `rename` 移入 `<沙盒目录>\_agbm_quarantine\<时间戳>\`，只补回宿主机缺失文件，冲突文件绝不覆盖宿主机。
3. **只读安装目录保护范围**：`protectInstallDirs=true` 时仅对已启用的 **GUI 应用**安装目录生成 `ReadFilePath`，自动跳过 `nodejs` / `npm` / `bin` 等共享 CLI 运行时目录，避免影响全局 npm/CLI 更新。
4. **原生 Win32 沙盒内 Chrome Profile 绑定**：运行中沙盒即时热写虚拟 `HKCR`，空闲沙盒不冷启（消除 `SBIE2308`），随每次启动任意 GUI 或 CLI Agent 自动写入并自愈；且内置 `is_in_sandbox()` 硬保护，绝不会误写宿主机注册表。
5. **多开防串跑边界（Antigravity）**：隔离每沙盒的 `daemon` 与摘要运行态（`conversation_summaries.db*`、`agyhub_summaries_proto.pb`、`jetbox_summaries_proto.pb`），避免沙盒 B 启动时误将沙盒 A 的进行中对话当成崩溃中断而双账号自动复跑；共享 `presence` 跨窗独占锁（`*.lock`）以保留原生 `OpenElsewhere` 提示，同步时自动清理冲突旧规则。
6. **v1 → v2 无损升级**：直接复用原有 `config.json` 与 `D:\Program Files\Sandbox\<box>` 登录态，无需重新登录任何账号。

---

## 3. 宿主机验收清单

1. 关闭旧版 `AntigravityBoxManager.exe`，从宿主机直接双击根目录 **`AgentBox.exe`**。
2. 确认原有 4 个托管沙盒（`runaanis06`、`maquisnoeleen`、`wwcc671`、`AG_PRO4`）、登录账号、Chrome Profile 绑定均原样继承且保持绿色同步状态。
3. 切到 **「适配 Agent 预设」**，确认自动探测到了本机的 `Claude Code`、`Codex`、`Gemini CLI` 路径；按需勾选启用的预设并点一次 **「一键同步托管配置」**。
4. 回到 **「账号沙箱启动」**，验证：
   - GUI 工具（Antigravity Agent / IDE / Cursor / Windsurf）前台运行时灰显防双开、后台隐藏时可一键唤起；
   - CLI 工具（Claude Code / Codex / Gemini CLI）点击后弹出带彩色沙盒边框的隔离 PowerShell 终端且工作目录在你的项目目录下。
5. 验收完成后即可把外层文件夹名手动改为 `E:\Projects\AgentBox`（并同步更新反重力项目设置里的工作区路径）。
