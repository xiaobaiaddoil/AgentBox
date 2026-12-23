# Progress Log

## 2026-12-06 - Task: 架构审计加固与优化落地 (v1.1.0，分支 `fix/audit-hardening`)

### What was done
- **Git 基线与工程规范（C5）**：初始化 Git 仓库并在 `main` 建立 v1.0.0 基线提交（`2db02da`），切出开发分支 `fix/audit-hardening`；补齐 `docs/ARCHITECTURE_AND_GUIDE.md`、`config.example.json`、`progress.md` 与项目共同记忆笔记；更新 `.gitignore` 排除个人 `config.json` 与编译产物 `.exe`；版本升级至 `1.1.0`。
- **P0 隔离与数据安全修复（A1–A6）**：
  - **A1**：新增 `.gemini\antigravity\daemon` 与 `.gemini\antigravity\presence`（以及 CLI 的 `installation_id`、`jetski_state.pbtxt`、`presence`）的 `WriteFilePath` 隔离，阻断沙盒读取宿主机 `hub_*.json` (`csrfToken`) 造成跨账号复用。
  - **A2**：彻底移除影子目录直接删除逻辑，改为整路径 `rename` 移入 `<沙盒目录>\_agbm_quarantine\<时间戳>\`；仅对宿主机不存在的文件做只增不覆补回，宿主机已有冲突文件绝不覆盖并弹窗/提供「打开隔离区」入口。
  - **A3**：新增 `managedBoxes` 托管白名单（首次升级自动迁入现有非系统沙盒），仅对白名单内沙盒执行同步、监控与清理，非托管沙盒逐字不碰；界面支持手动「纳入管理 / 移出托管名单」。
  - **A4**：实现带时间戳的 `Sandboxie.ini.<YYYYMMDD-HHMMSS>.bak` 轮转备份（保留最新 10 份）、编辑与同步单次内存合并写入，以及临时文件 + Win32 `MoveFileExW` 原子替换。
  - **A5**：`config.json` 解析失败时自动备份为 `config.json.corrupt-<时间戳>` 并启用写入保护，禁止静默覆盖，需用户修复或在界面主动重置。
  - **A6**：彻底移除同步流程中的隐式注册表修改与硬编码路径，确保单元测试零宿主机副作用。
- **P1 稳定性与适配（B1–B9）**：
  - **B1**：为特权操作、进程关闭、启动与 3 秒周期轮询接入后台线程与 `mpsc` 通道，执行期间展示 Spinner 并禁用按钮，消除界面卡死。
  - **B2**：管理员模式下在启动页展示警告提示，提醒日常普通权限运行以免沙盒进程继承管理员令牌。
  - **B3**：移除硬编码路径，支持通过注册表自动探测 Chrome 路径并在 `config.json` 维护 `conflictDllDirs` 与 `chromeExe`。
  - **B4**：解析 `Sandboxie.ini` 中的 `FileRootPath`（展开 `%SANDBOX%`/`%USER%`/`%SystemDrive%`）定位真实沙盒目录，`sandboxRootDir` 仅作兜底。
  - **B5**：重命名时先确认进程完全退出、支持仅改大小写重命名，且 INI 写入失败时自动回滚目录名。
  - **B6**：将宿主机 HKCU `http/https` 注册表写入从同步流程剥离，改为设置页带明确说明的手动确认按钮。
  - **B7**：新增 `protectInstallDirs`（默认开启），为 Agent/IDE 安装目录添加 `ReadFilePath` 只读保护。
  - **B8**：按用户确认共享 `.gemini\antigravity-cli` 历史/对话与 `.gemini\antigravity-ide`（同时隔离 CLI 实例标识与锁），并在界面与文档标注多开并发写入注意事项。
  - **B9**：读取宿主机及各托管沙盒账号，自动标红提示与宿主机或与其他沙盒重复登录的账号。
- **P2 已落地项（C1 实验功能 + C2）**：
  - **C2**：在启动页新增「加载主题/汉化/统计（需开启本地 CDP 调试端口）」开关（默认开启，持久化到 `config.json`）。
  - **C1（实验）**：自动读取 Chrome `Local State` Profile 列表，支持在编辑页为单个沙盒写入**沙盒内部虚拟注册表**绑定指定 Chrome Profile（不影响宿主机），并提供「测试沙盒打开链接」一键验证按钮。

### Testing
- `cargo test`：**5 passed; 0 failed**（覆盖规则校验、损坏配置防覆盖、非托管沙盒逐字不变、单次时间戳备份、无损隔离区不覆盖宿主机、重命名与仅大小写重命名、重复账号告警与 `FileRootPath` 解析；零宿主机注册表副作用）。
- `cargo build --release`：**零错误、零警告**完成 Release 编译，产物位于 `target\release\AntigravityBoxManager.exe`（因宿主机正运行旧版 `AntigravityBoxManager.exe` 占用根目录文件，覆盖根目录 `.exe` 被系统锁住，需用户关闭旧窗口后覆盖或直接运行 `target\release\AntigravityBoxManager.exe`）。
- **验证缺口说明**：当前开发会话运行在 `maquisnoeleen` 沙盒内（进程加载了 `SbieDll.dll`），无法直接修改宿主机 `Sandboxie.ini` 或进行真实宿主机端到端运行测试；宿主机验收步骤已整理在 `docs/ARCHITECTURE_AND_GUIDE.md` 第 4 节，需由用户在宿主机直接运行 `AntigravityBoxManager.exe` 完成最终验收。

### Notes
- 改动文件清单：
  - `Cargo.toml`: 版本升至 `1.1.0`，新增 `Win32_Storage_FileSystem` 与 `Win32_System_SystemInformation` 特性
  - `.gitignore`: 忽略个人 `config.json`、`config.json.corrupt-*` 与编译产物 `*.exe`
  - `config.example.json`: 新增便携示例配置模板
  - `src/winapi.rs`: 新增本地时间戳、Win32 原子替换文件、Chrome 注册表自动探测，并将 HKCU 注册表修复改为显式参数化接口
  - `src/config.rs`: 新增 `managedBoxes`、`conflictDllDirs`、`chromeExe`、`enableCdpThemeDaemon`、`protectInstallDirs`、`boxChromeProfiles`、损坏配置保护与 Chrome `Local State` 解析
  - `src/sandboxie.rs`: 重构同步/编辑/删除引擎，实现 A1–A6、B3–B9、C1 沙盒内 Profile 绑定与 C2 可选 CDP，并补齐 5 项无副作用单元测试
  - `src/main.rs`: 适配新接口并在提权模式汇报隔离区冲突与配置损坏保护
  - `src/ui.rs`: 全面升级为后台异步工作线程 + 3 秒自动轮询、托管白名单管理、账号重复标红、隔离区快捷入口、CDP 开关、只读保护与冲突目录设置、手动 HKCU 修复确认与 C1 实验面板
  - `docs/ARCHITECTURE_AND_GUIDE.md`: 新增架构、隔离边界、多开注意与宿主机验收指南
  - `.agents/memory/notes/2026-12-06-audit-hardening.md` & `.agents/memory/INDEX.md`: 沉淀长期安全与隔离约定
  - `progress.md`: 新增进度日志
- 回滚方式：
  - 源码回滚：`git checkout main`（基线提交 `2db02da`）或 `git revert <commit>`
  - `Sandboxie.ini` 回滚：从 `D:\Program Files\Sandboxie-Plus\Sandboxie.ini.<时间戳>.bak` 覆盖恢复后执行 `Start.exe /reload`

## 2026-12-06 - Task: 修复 C1 沙盒 Chrome Profile 绑定 3 项实测问题

### What was done
- **修复测试链接仍打开 Edge**：在 `src/winapi.rs` 新增 `detect_url_progids()`，动态读取 Windows 10/11 的 `UserChoice` 与 `UserChoiceLatest\ProgId`（本机为 `MSEdgeHTM`），在沙盒内一并覆写其 `shell\open\command`，让沙盒内的 `ShellExecute` 与 `cmd start` 均路由至指定 Chrome Profile（绝不修改宿主机注册表）。
- **修复沙盒内写入 `HKCU\Software\Classes` 报 Access Denied**：实测 Sandboxie 5.74.1 对沙盒内直接写 `HKCU\Software\Classes` 返回拒绝访问，而写 `HKEY_CLASSES_ROOT\...` 正常落入沙盒虚拟 `RegHive`；已将写入目标统一改为 `HKEY_CLASSES_ROOT\<ProgId>\shell\open\command`。
- **修复空闲沙盒触发 `SBIE2308 [41 / C0000024]`**：将原先 3 次循环连续调用 `Start.exe /wait reg.exe add` 合并为生成临时 UTF-16LE `.reg` 文件后的**单次** `Start.exe /box:<name> /wait reg.exe import`，彻底消除空闲沙盒内核对象目录销毁/重建竞态与命令行引号转义问题；清除绑定时恢复默认 Chrome 命令，避免产生 `UseRegDeleteV2` 删除墓碑。

### Testing
- 沙盒内 `reg.exe import` 至 `HKEY_CLASSES_ROOT` 实测返回 `exit=0` 且读取值正确。
- `cargo test`：**6 passed; 0 failed**（新增 `test_build_chrome_profile_reg_content` 覆盖 `MSEdgeHTM` 劫持、路径转义与无墓碑清除模式）。
- Release 链接产物（`target\release\deps\AntigravityBoxManager.exe`，4,170,752 字节）已部署至根目录 `AntigravityBoxManager.exe`（`target\release\AntigravityBoxManager.exe` 因宿主机运行占用未能原地替换，需用户关闭旧窗口后直接运行根目录 `AntigravityBoxManager.exe` 验证）。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 新增 `read_reg_named_str` 与 `detect_url_progids()` 动态探测系统 `UserChoice`/`UserChoiceLatest` ProgId
  - `src/sandboxie.rs`: 新增 `build_chrome_profile_reg_content`、UTF-16LE `.reg` 编码与单次 `reg.exe import` 导入逻辑，补齐对应单元测试
  - `progress.md`: 追加本轮修复与验证日志
- 回滚方式：`git revert HEAD`

## 2026-12-06 - Task: 消除冷启动空闲沙盒绑定 Profile 时的 `Start.exe` 管道触发 `SBIE2308`

### What was done
- 查验 `wwcc671\RegHive` 与 `runaanis06\RegHive` 确认 `MSEdgeHTM` 与对应 `--profile-directory` 已成功写入。
- 移除 `apply_box_chrome_profile_in_sandbox` 中对 GUI 子系统程序 `Start.exe` 附加的 `.stdout(Stdio::piped()).stderr(Stdio::piped())` 匿名管道句柄，改用与正常启动一致的无管道 `.status()` 调用，避免空闲沙盒冷初始化对象目录时弹出非致命 `SBIE2308 [41 / C0000024]` 通知。

### Testing
- `cargo test`：**6 passed; 0 failed**。
- `cargo build --release`：**零错误、零警告**完成编译。

### Notes
- 改动文件清单：
  - `src/sandboxie.rs`: 移除 `apply_box_chrome_profile_in_sandbox` 对 `Start.exe` 的管道重定向
  - `progress.md`: 追加本轮日志
- 回滚方式：`git revert HEAD`

## 2026-12-06 - Task: 落地 C1 方案 2（原生 Win32 沙盒内写入 + 空闲沙盒启动时自动自愈）

### What was done
- **移除 `reg.exe import` 与临时 `.reg` 文件**：在 `src/winapi.rs` 新增 `set_hkcr_default_str`，在 `src/main.rs` 新增无窗口子命令 `--action apply-chrome-profile-in-box`（带 `is_in_sandbox()` 硬保护，绝不在宿主机执行），在沙盒内直接调用原生 Win32 API 写入 `HKEY_CLASSES_ROOT\<ProgId>\shell\open\command`。
- **彻底规避 `Start.exe` 空格参数截断**：外部仅传递无空格的 `--box <name> --progids <csv>`，沙盒内子进程直接从 `config.json` 读取完整的 `chromeExe` 与 `boxChromeProfiles[box_name]`（即使路径或 Profile 含空格/中文也能完整保留）。
- **彻底根治空闲沙盒 `SBIE2308` 弹窗**：`apply_box_chrome_profile_smart` 对运行中沙盒即时热应用；对未启动沙盒仅保存配置、不冷启空沙盒，并在 `launch_in_box` 启动 Agent/IDE 时自动顺手应用（清空沙盒内容后下次启动亦可自动自愈）。
- 同步更新 `docs/ARCHITECTURE_AND_GUIDE.md` 与界面说明文案。

### Testing
- `cargo test`：**6 passed; 0 failed**（含 `test_chrome_profile_helpers_and_idle_smart_apply` 验证空闲沙盒不冷启、ProgId 去重与命令拼装）。
- 沙盒内端到端实测：`AntigravityBoxManager.exe --action apply-chrome-profile-in-box --box maquisnoeleen --progids http,https,ChromeHTML,MSEdgeHTM` 执行后，`HKCR\MSEdgeHTM` / `https` / `ChromeHTML` 及 `AssocQueryString("https")` 全部精准返回 `"C:\Program Files\Google\Chrome\Application\chrome.exe" --profile-directory="Profile 16" -- "%1"`。
- Release 成品已部署至项目根目录 `AntigravityBoxManager.exe`（`4,170,240` 字节）。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 抽取 `set_reg_default_str` 并新增 `set_hkcr_default_str`
  - `src/sandboxie.rs`: 用原生 Win32 写入与 `apply_box_chrome_profile_smart` + `launch_in_box` 启动自愈替换 `reg.exe import`，更新单元测试
  - `src/main.rs`: 支持 `--action apply-chrome-profile-in-box` 从 `config.json` 读取完整路径与 Profile
  - `src/ui.rs`: 更新按钮文案为「保存并应用绑定」及运行中/空闲提示
  - `docs/ARCHITECTURE_AND_GUIDE.md` & `progress.md`: 同步文档与验证日志
- 回滚方式：`git revert HEAD`

## 2026-12-06 - Task: 宿主机验收通过并合并 `fix/audit-hardening` 至 `main` (v1.1.0)

### What was done
- 用户在宿主机完成 v1.1.0 全部功能与 C1 方案 2 验收，批准将开发分支 `fix/audit-hardening` 合并至 `main`。

### Testing
- 合并前与合并后于 `main` 执行 `cargo test` 验证全量通过（`6 passed; 0 failed`）。

### Notes
- 改动文件清单：
  - `progress.md`: 记录验收通过与合入 `main`
- 回滚方式：在 `main` 上执行 `git revert -m 1 <merge-commit>` 或 `git reset --hard 2db02da`（v1.0.0 基线）

## 2026-12-06 - Task: 防止同一沙盒重复启动已运行程序（按钮灰显禁用 + 后端二次校验，分支 `feature/prevent-duplicate-launch`）

### What was done
- **精准识别沙盒内已运行程序**：在 `src/winapi.rs` 新增 `get_process_exe_name(pid)`（基于 Win32 `OpenProcess` + `QueryFullProcessImageNameW`），在 `src/sandboxie.rs` 解析 `/listpids` 的全部 PID 并分别判定当前沙盒内 `Antigravity.exe`（Agent）与 `Antigravity IDE.exe`（IDE）是否已在运行。
- **运行状态明细化**：列表「运行状态」列细化显示为 `运行中 (Agent · N)` / `运行中 (IDE · N)` / `运行中 (Agent+IDE · N)` / `未启动`。
- **界面按钮灰显禁用 + 后端防抖兜底**：
  - Agent 已运行时，「启动 Agent (已运行)」与「同时启动 Agent + IDE」自动灰显不可互动（悬停提示原因），仍可单独启动未运行的 IDE；
  - IDE 已运行时，「启动 IDE (已运行)」与「同时启动 Agent + IDE」灰显禁用；
  - 两者均已运行时，三个启动按钮全部灰显禁用；沙盒未启动时「关闭该沙盒进程」同样灰显禁用；
  - `launch_in_box` 启动前实时二次校验运行状态，防止轮询间隙连点造成重复启动。

### Testing
- `cargo test`：**7 passed; 0 failed**（新增 `test_parse_listpids_and_run_status_text` 覆盖 `/listpids` 解析与四态状态文案）。
- `cargo build --release`：**零错误、零警告**完成 Release 编译。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 新增 `get_process_exe_name(pid)`
  - `src/sandboxie.rs`: 新增 `BoxRunningState`、`parse_listpids_output`、`get_box_running_state`，扩展 `SandboxInfo` 与 `launch_in_box` 重复启动拦截，补充单元测试
  - `src/ui.rs`: 新增 `styled_btn_enabled`，按运行状态灰显禁用启动/关闭按钮并拓宽运行状态列
  - `progress.md`: 追加本轮日志
- 回滚方式：`git checkout main` 或 `git revert HEAD`

## 2026-12-06 - Task: 区分前景可见/后台托盘一键唤起、1.5 秒轮询与 `LingerProcess=node.exe` 自动回收

### What was done
- **前景可见 vs 后台托盘一键唤起**：在 `src/winapi.rs` 新增 `has_visible_main_window` 与 `restore_and_focus_window_for_pids`（基于 `EnumWindows` / `IsWindowVisible` / `ShowWindow` / `SetForegroundWindow`），在 `src/sandboxie.rs` 新增 `wake_background_in_box`（先尝试 Win32 还原置顶，若 Electron 窗口已销毁则通过单实例唤起）；界面上前景可见时按钮灰显禁用，后台隐藏时切换为青绿色可点击的「唤起 Agent/IDE (后台)」，列表状态细化显示 `Agent后台` / `IDE后台`。
- **加快退出状态同步**：将 `src/ui.rs` 后台自动轮询间隔从 `3s` 缩短为 `1.5s`，关闭窗口后状态几乎秒级更新。
- **自动回收孤儿主题守护进程**：为托管沙盒新增 `LingerProcess=node.exe` 同步规则与缺失检测（非托管沙盒不受影响），Agent 与 IDE 全部退出后由 Sandboxie 自动结束残留 `node.exe` 主题守护进程，使沙盒干净归零。

### Testing
- `cargo test`：**7 passed; 0 failed**（覆盖 `LingerProcess=node.exe` 仅写入托管沙盒、前台/后台四态文案与 `/listpids` 解析）。
- `cargo build --release`：**零错误、零警告**完成编译。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 新增 `has_visible_main_window` 与 `restore_and_focus_window_for_pids`
  - `src/sandboxie.rs`: 扩展 `BoxRunningState`/`SandboxInfo` 可见性字段，新增 `wake_background_in_box` 与 `LingerProcess=node.exe` 规则，更新单测
  - `src/ui.rs`: 新增 `trigger_wake`、三态启动/唤起/禁用按钮与 1.5 秒后台轮询
  - `docs/ARCHITECTURE_AND_GUIDE.md` & `progress.md`: 同步文档与验证日志
- 回滚方式：`git checkout main` 或 `git revert HEAD`

## 2026-12-06 - Task: 验收通过并合并 `feature/prevent-duplicate-launch` 至 `main`

### What was done
- 用户完成宿主机验收，批准将分支 `feature/prevent-duplicate-launch`（重复启动按钮禁用、前台/后台一键唤起、1.5 秒轮询、`LingerProcess=node.exe` 自动回收）合并至 `main`。

### Testing
- 合并后于 `main` 执行 `cargo test` 全量通过（`7 passed; 0 failed`）。

### Notes
- 改动文件清单：
  - `progress.md`: 记录验收通过与合入 `main`
- 回滚方式：在 `main` 上执行 `git revert -m 1 <merge-commit>`

## 2026-12-07 - Task: 解决多开沙盒相同对话同时显示运行及双账号重复复跑问题（分支 `fix/isolate-summary-share-presence`）

### What was done
- **根因定位**：核查本机多沙盒 `language_server.log`、`conversation_summaries.db`、`presence/*.lock` 与 `language_server.exe` 调用链，证实两类配置错位：
  1. `conversation_summaries.db*` 与 `agyhub_summaries_proto.pb`（及 CLI 同类摘要缓存）原先位于 `OpenFilePath`（多沙盒共享），导致沙盒 A 运行对话写入 `CASCADE_RUN_STATUS_RUNNING` 后，沙盒 B 启动时通过 `jetbox_summaries_store.Init -> InterruptedConversationIDs -> ResumeConversationsFromRestart` 将沙盒 A 正在运行的对话误判为“服务端崩溃中断”并自动以沙盒 B 的账号并发复跑（双账号真实发请求 + 并发写对话库）。
  2. `.gemini\antigravity\presence`（及 CLI `presence`）原先被误归入 `WriteFilePath`（隔离），实际仅存放 0 字节 Windows 独占锁 `<conv_id>.lock`，不含任何账号/Token/端口；隔离它反而失效了 Antigravity 原生 `presenceTracker.acquire -> SetOpenElsewhere(true)` 跨窗占用保护。
- **规则与迁移修复**（因主工作区正处于 `feature/agentbox-v2` 未提交状态，已通过独立 `git worktree` 从 `main` 切出 `fix/isolate-summary-share-presence` 实施修复，未触碰 `feature/agentbox-v2`）：
  - 将 `.gemini\antigravity\{conversation_summaries.db*,agyhub_summaries_proto.pb}` 与 `.gemini\antigravity-cli\{conversation_summaries.db*,jetbox_summaries_proto.pb}` 从 `OpenFilePath` 调整为 `WriteFilePath`（隔离每沙盒运行态与断点续跑状态；历史对话仍通过共享 `conversations/` 自动索引）。
  - 将 `.gemini\antigravity\presence` 与 `.gemini\antigravity-cli\presence` 从 `WriteFilePath` 调整为 `OpenFilePath`（恢复跨窗独占锁与 `OpenElsewhere` 检测），并更新影子检测清单与临时 `.lock` 回填过滤。
  - 新增 `conflicting_rule_keys`：状态扫描（`get_sandbox_snapshot`）自动标出旧对立规则为待修复，同步（`apply_sync_rules_in_memory`）自动清除托管沙盒内的冲突旧规则，非托管沙盒保持逐字不变。
  - 同步更新界面副标题、`docs/ARCHITECTURE_AND_GUIDE.md` 及 `.agents/memory/` 更正记录。

### Testing
- `cargo test`（于 `fix/isolate-summary-share-presence` worktree）：**8 passed; 0 failed**（更新旧单测并新增 `test_migrate_summary_isolation_and_presence_sharing`，覆盖 6 条对立旧规则检测与清理、`presence/*.lock` 隔离区迁移不回填宿主机、沙盒本地摘要库保留与同步后零告警）。
- `cargo build --release`：**零错误、零警告**完成编译（`41.64s`）。
- **验证缺口说明**：当前会话运行在 `kimberlycj354` 沙盒内（加载 `SbieDll.dll`），无法直接写入宿主机 `Sandboxie.ini` 并执行跨沙盒实机验证；需用户在宿主机关闭所有沙盒内 Antigravity 进程后运行新版 `AntigravityBoxManager.exe` 点击「一键同步托管配置」，再按 `docs/ARCHITECTURE_AND_GUIDE.md` 第 4 节第 2 项完成实机验收。

### Notes
- 改动文件清单：
  - `src/sandboxie.rs`: 调整摘要缓存为 `WriteFilePath`、调整 `presence` 为 `OpenFilePath`、新增 `conflicting_rule_keys` 检测与同步清理、更新影子清单与 `.lock` 过滤，新增回归单测
  - `src/ui.rs`: 更新首页副标题隔离说明文案
  - `docs/ARCHITECTURE_AND_GUIDE.md`: 同步隔离/共享边界与宿主机验收清单
  - `.agents/memory/notes/2026-12-07-summary-isolation-presence-lock.md` & `.agents/memory/INDEX.md`: 新增长期记忆更正记录（保留历史记录不改写）
  - `progress.md`: 追加本轮修复与验证日志
- 回滚方式：
  - 源码回滚：`git checkout main` 或 `git revert HEAD`
  - `Sandboxie.ini` 回滚：从 `D:\Program Files\Sandboxie-Plus\Sandboxie.ini.<时间戳>.bak` 覆盖恢复后执行 `Start.exe /reload`

## 2026-12-07 - Task: 宿主机验收通过并合并 `fix/isolate-summary-share-presence` 至 `main`

### What was done
- 用户在宿主机部署新版 `AntigravityBoxManager.exe` 并完成「一键同步托管配置」与多沙盒实机验收：确认 4 个托管沙盒均已隔离 `conversation_summaries.db*` / `*_summaries_proto.pb` 并共享 `presence`，多沙盒启动均 0 次误触发 `Resuming N conversation(s) interrupted by server restart`，提示「在另一窗口中打开了对话」时 0 次重复云端请求，批准合入 `main`。

### Testing
- 实机日志核验：`runaanis06`、`kimberlycj354`、`wwcc671` 启动 `resident: 0 -> 0`，无自动续跑与双账号并发请求。
- 合并后于 `main` 执行 `cargo test` 全量通过（`8 passed; 0 failed`）。

### Notes
- 改动文件清单：
  - `progress.md`: 记录宿主机验收通过与合入 `main`
- 回滚方式：在 `main` 上执行 `git revert -m 1 2a34ac0`

## 2026-12-07 - Task: 项目重命名与泛化升级为 AgentBox v2.0.0 并合并至 `main`（合入 `feature/agentbox-v2` + 完整保留 `0f5be35` 隔离修复）

### What was done
- **项目重命名**：包名升级为 `agent-box` v2.0.0，成品可执行文件更名为 `AgentBox.exe`，窗口标题与单实例互斥锁统一更名为 `AgentBox`。
- **声明式多 Agent 预设架构 (`src/agents.rs`)**：新增内置 6 套主流 AI Agent 预设——**Google Antigravity (Agent + IDE + CLI)、Cursor IDE、Windsurf IDE、Claude Code (CLI)、OpenAI Codex (CLI)、Gemini CLI**，统一声明共享路径、隔离路径、驻留回收进程、可执行文件自动探测（支持 PATH 查找）与只读账号识别探针。
- **合并冲突无损融合**：合并 `feature/agentbox-v2` 与 `main` 上的 `2a34ac0`（`0f5be35`）时，完整保留 Antigravity 的「摘要运行态隔离 + `presence` 跨窗独占锁共享 + `conflicting_rule_keys` 冲突旧规则自动清理 + `.lock` 临时文件过滤」，并补齐对应回归单测。
- **动态多目标引擎与文档**：支持 GUI 防双开/后台唤起、CLI 隔离 PowerShell 终端启动、v1→v2 `config.json` 无损兼容、新建 `README.md`（含 Sandboxie-Plus 致谢）并清理已合并分支。

### Testing
- `cargo test`（合并冲突解决后于 `main`）：**9 passed; 0 failed**（含 `test_migrate_summary_isolation_and_presence_sharing`、`test_v1_config_migration_preserves_antigravity_rules`、`test_multi_agent_presets_and_unmanaged_box_untouched`、`test_duplicate_account_detection_across_presets`）。
- `cargo build --release`：**零错误、零警告**重新编译并部署含合并修复的 `AgentBox.exe`。

### Notes
- 改动文件清单：
  - `Cargo.toml` & `Cargo.lock`: 重命名为 `agent-box` v2.0.0，二进制目标 `AgentBox`
  - `src/agents.rs`: 新增 6 套主流 AI Agent 声明式预设（含合并后的摘要隔离与 `presence` 共享规则）
  - `src/config.rs`: 新增 `enabledAgents` / `customToolPaths` 与 v1 无损兼容升级
  - `src/sandboxie.rs`: 预设驱动的多目标同步、查重、GUI/CLI 启动、后台唤起、`conflicting_rule_keys` 清理与 `.lock` 过滤
  - `src/main.rs` & `src/ui.rs`: 升级为 `AgentBox v2.0.0` 四标签页动态界面
  - `README.md`, `config.example.json`, `docs/ARCHITECTURE_AND_GUIDE.md`, `progress.md`, `.agents/memory/`: 同步全部文档、日志与长期记忆
- 回滚方式：在 `main` 上执行 `git revert -m 1 <merge-commit>` 或回退至合并前 `2a34ac0`

## 2026-12-07 - Task: 设计并应用 AgentBox 软件图标（分支 `feature/app-icon`）

### What was done
- **视觉图标设计**：设计并生成面向 Windows 11 的 **AgentBox** 应用图标（深海军蓝圆角底板 + 青绿/电光蓝透明立体沙盒立方体 + 中心高亮 AI 四芒星），在深浅任务栏及 16x16~256x256 尺寸下均保持清晰锐利、无白边。
- **多规格资产导出**：在 `assets/` 目录生成 `icon.png`（512×512 透明主图）、`icon.ico`（内置 16/24/32/48/64/128/256 七档标准 Windows 分辨率）与 `icon_64.rgba`（64×64 原始 RGBA，16 KB，零外部 crate 依赖）。
- **EXE 资源与运行时窗口双端应用**：
  - 新增 `assets/app.rc` 与 `build.rs`，编译期自动定位 Windows SDK `rc.exe`（GNU 目标回退 `windres`）将 `icon.ico` 与 `VERSIONINFO`（产品名、版本 `2.0.0.0`、文件说明）链接进 `AgentBox.exe`；
  - 在 `src/main.rs` 新增 `load_app_icon()` 并在 `eframe::NativeOptions` 的 `ViewportBuilder` 中调用 `.with_icon(...)` 应用窗口标题栏与任务栏图标，同时补充单测 `app_icon_bytes_match_64x64_rgba`；
  - 在 `README.md` 顶部引入 `assets/icon.png` 作为项目 Logo 展示。

### Testing
- `cargo test`：**10 passed; 0 failed**（零警告）。
- `cargo build --release`：**零错误、零警告**完成编译，并部署新版 `AgentBox.exe` 至仓库根目录。
- 通过 PowerShell `FileVersionInfo` 与 `System.Drawing.Icon::ExtractAssociatedIcon` 验证 `AgentBox.exe` 已成功嵌入图标与版本元数据。

### Notes
- 改动文件清单：
  - `assets/icon.png`、`assets/icon.ico`、`assets/icon_64.rgba`、`assets/app.rc`
  - `build.rs`
  - `src/main.rs`
  - `README.md`
  - `progress.md`
- 回滚方式：`git checkout main` 或 `git revert HEAD`

## 2026-12-07 - Task: 修复代码审查 Blocking 与 Important 项（分支 `fix/code-review-hardening`）

### What was done
- **消除轮询并发覆盖 `self.cfg` 竞态并降耗（Blocking #1 + Important #4）**：
  - 在 `src/ui.rs` 为 `BoxManagerApp` 新增单调递增 `config_epoch`，所有配置修改点均递增 `epoch`；`WorkerEvent::SnapshotReady` 携 `epoch` 回传，若已过期则丢弃并触发重刷，避免 1.5s 后台扫描将 UI 新改配置静默回滚；
  - 新增轻量级 `WorkerEvent::RunningPollReady` 与 `spawn_running_poll`，将 1.5s 后台定时器改为仅轮询沙盒进程/窗口可见状态，不再每 1.5s 重读全量 `Sandboxie.ini`、Chrome `Local State` 与账号 JSON。
- **CLI Agent 改用 PowerShell `-EncodedCommand`（Blocking #2）**：
  - 在 `src/sandboxie.rs` 新增纯 Rust Base64 编码与 `build_powershell_encoded_command`，将工作目录切换与 CLI 启动命令以 UTF-16LE Base64 传入 `-EncodedCommand`，彻底规避 `Start.exe` 对含空格/引号参数的二次拆分与转义风险。
- **Chrome Profile 沙盒内写入结果校验（Blocking #3）**：
  - 为 `spawn_in_box_chrome_profile_apply` 增加 `wait_verify` 参数；界面点击「保存并应用绑定」时在运行中沙盒内轮询等待退出码（最长 3s），并在 `src/main.rs` 的 `apply-chrome-profile-in-box` 入口校验损坏配置保护（非零退出即向用户明确报错）。
- **INI 解析防 panic、重命名边界与过时规则自动清理（Important #1/#2/#3/#5 + Minor #1）**：
  - 修复 `src/sandboxie.rs` 中 `BorderColor=` 使用 `rest.get(..7)` / `rest.get(7..)`，消除非 ASCII 多字节字符切片 panic；
  - 抽出 `resolve_box_data_dir_with_section`，重命名沙盒时优先继承原段级 `FileRootPath` 计算目标目录；新增 `validate_box_name_for_manage` 前后端统一拒绝 `DefaultBox` / `GlobalSettings` 等系统保留段名；
  - 在 `src/config.rs` 新增 `removed_conflict_dll_dirs`，在 `src/sandboxie.rs` 新增 `stale_managed_rule_keys` 与同步后清空，使停用 Agent 预设、移除冲突 DLL 目录、关闭安装目录只读保护后能够真正从 `Sandboxie.ini` 清理旧规则；
  - `is_safe_install_dir` 额外排除用户主目录、`Desktop`、`Downloads`、`Documents`；`ui.rs` 指定 `ag_agent` 路径时先去重再前置插入。

### Testing
- `cargo test`：**14 passed; 0 failed**（零警告，新增 `test_border_color_non_ascii_does_not_panic`、`test_rename_box_with_section_file_root_and_reject_system_names`、`test_powershell_encoded_command_roundtrip`、`test_cleanup_disabled_preset_and_removed_conflict_dir` 4 项回归测试）。
- `cargo build --release`：**零错误、零警告**完成编译（生成 `target\release\AgentBox.exe`，`4,424,704` 字节）。
- **部署提示**：尝试覆盖仓库根目录 `AgentBox.exe` 时因宿主机旧 `AgentBox.exe`（`4,395,008` 字节）正在运行中而报错占用；需用户关闭运行中的 `AgentBox.exe` 后重新复制覆盖即可生效。

### Notes
- 改动文件清单：
  - `src/config.rs`: 新增 `removed_conflict_dll_dirs` 字段（`#[serde(default)]` 兼容旧配置）
  - `src/sandboxie.rs`: 修复上述引擎并发/编码/校验/解析/清理问题并新增 4 个单元测试
  - `src/main.rs`: `apply-chrome-profile-in-box` 损坏配置保护校验
  - `src/ui.rs`: `config_epoch` 防覆盖竞态、1.5s 轻量运行态轮询、名称与冲突目录联动校验、`ag_agent` 去重
  - `progress.md`: 追加本轮修复与验证日志
- 回滚方式：`git checkout main` 或 `git revert HEAD`

## 2026-12-13 - Task: 全面修复 Code Review 识别的 Blocking / Important / Minor 问题

### What was done
- **修复沙盒内写入器异步早退与启动竞态（Blocking #1 & #5）**：为 `spawn_in_box_chrome_profile_apply`（`wait_verify` 时）、`spawn_in_box_antigravity_wincred_clear` 与 `spawn_in_box_relay_proxy_apply` 的 `Start.exe` 参数统一补齐 `/wait` 并透传子进程退出码；`wait_for_in_box_worker` 超时清理子进程；`launch_target_in_box` 将 `ElectronGui` 防双开校验提前到前置写入之前，并改用沙盒内 `.agentbox_wincred_tombstoned` 一次性隔断标记，消除 `ag_ide` 每次启动重复清空沙盒 WinCred 凭据问题，同时不再静默吞掉代理/Chrome/WinCred 提示。
- **修复删除沙盒边界与 CLI 参数注入漏洞（Blocking #2 & #3）**：`remove_existing_sandbox` 强制校验名称合法性、段存在性与 `is_safe_box_data_dir_to_delete` 安全目录拦截，彻底杜绝空沙盒名误删沙盒根目录；`parse_cli_args_from` 遇到 `--` 立即终止参数解析，且宿主机 `antigravity://` 协议拦截命令移除 `-- "%1"` 消除 URI 参数注入面；新增 `delete_hkcu_tree`、`REG_EXPAND_SZ` 支持与 `AgentBoxBackupExisted` 标记以干净恢复宿主机协议项，并在 `ensure_chrome_url_handlers` 增加 `is_in_sandbox()` 防护。
- **修复统一中继代理回滚锁死问题（Blocking #4）**：在沙盒虚拟注册表 `HKCU\Software\AgentBox` 记录 `ManagedRelayActive` / `ManagedRelayPort` 托管标记，离线或禁用中继时按宿主机最新 `ProxyEnable` / `ProxyServer` / `ProxyOverride` 持续同步回滚，并同时清理当前与历史托管端口对应的环境变量。
- **补全安全隔离与边界加固（Important & Minor）**：
  - 在 `claude_code` 预设隔离 `.claude\.credentials.json`；新增 `OpenCredentials=y` 禁用检测与清理并在调用 `CredDeleteW` 前拦截；
  - `stale_managed_rule_keys` 修复停用 GUI 预设后 `ReadFilePath` 残留；`sync_all_sandboxes` 禁止通过新建同名沙盒静默劫持已有非托管沙盒；
  - `backfill_missing_only_from_quarantine` 改用 `symlink_metadata` 跳过符号链接/联接点；
  - `ui.rs` 新增 `pending_refresh` 队列防止 1.5s 轮询丢弃全量刷新，全配置区补充 `!self.is_busy` 互斥、端口框失焦/回车保存、Chrome Profile 保存失败显式告警，以及刷新时不重复生成 `.corrupt-*` 备份；
  - 优化 `BoxGrouping` 括号分组兼容、大小写不敏感 INI 匹配、`%USER%` 从 `user_home` 展开、`winapi::unique_temp_path` 进程内唯一临时文件、隐藏辅助窗口过滤、`show_message_box` 置顶提示与 `resolve_default_config_path` 路径收敛。

### Testing
- `cargo test`：**27 passed; 0 failed**（包含新增 6 项回归测试：CLI `--` 截断防注入、空名/系统名删除保护、禁止重名劫持非托管沙盒、`.claude\.credentials.json` 隔离与 `OpenCredentials=y`/停用 `ReadFilePath` 清理、`BoxGrouping` 括号分组与 `%USER%` 展开、损坏配置防重复备份）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：零错误，仅余 2 条 UI 结构建议性 lint（`large_enum_variant`、`too_many_arguments`）。
- `cargo build --release`：**零错误、零警告**完成编译，产物位于 `target\release\AgentBox.exe`。
- **验证缺口说明**：`Start.exe /wait` 退出码透传、沙盒内写 `HKCU\Software\Classes` 与 `ManagedRelayActive` 在线/离线切换、以及 Electron 托盘隐藏窗口过滤需在宿主机真实 Sandboxie-Plus 环境下关闭正在运行的旧 `AgentBox.exe` 并替换为最新 `target\release\AgentBox.exe` 后实机验证。

### Notes
- 改动文件清单：
  - `src/agents.rs`: 补充隔离 `.claude\.credentials.json`
  - `src/winapi.rs`: 唯一临时文件路径、`REG_EXPAND_SZ` 支持、`delete_hkcu_tree`、协议拦截去参注入与完整恢复、辅助隐藏窗口过滤、消息框置顶与注册表写入沙盒保护
  - `src/config.rs`: 新增 `load_with_backup` 防重复损坏备份、`save` 使用唯一临时文件
  - `src/main.rs`: `parse_cli_args_from` 遇到 `--` 截断、传递 `--fallback-override`、收敛默认配置向上探测范围并新增单测
  - `src/sandboxie.rs`: `/wait` 同步校验、一次性 WinCred 隔断标记与 `OpenCredentials` 拦截、删除目录安全护栏、中继代理托管标记与完整回滚、防劫持非托管沙盒、符号链接跳过、大小写不敏感匹配与 `BoxGrouping` 分组兼容及回归单测
  - `src/ui.rs`: `pending_refresh` 队列、`!self.is_busy` 全面互斥、端口失焦/回车保存、显式保存错误处理
  - `progress.md`: 追加本轮修复与验证记录
- 回滚方式：`git checkout -- src/ progress.md`（若仅回退本次修复）或 `git checkout main`

## 2026-12-13 - Task: 修复二次深度审查发现的 Blocking #1、Important #1–#6 与 Minor #1–#5 缺陷

### What was done
- **合并沙盒冷启动前置动作消除 `SBIE2308` 竞态（Blocking #1）**：
  - 在 `src/sandboxie.rs` 与 `src/main.rs` 新增单次沙盒内预置启动子命令 `--action prepare-box-in-box`（含 `is_in_sandbox()` 硬保护，退出码 `100..=109` 区分部分警告、目标启动失败与宿主机拦截），在同一个沙盒进程内顺序完成「中继代理写入 + Chrome Profile 写入 + 可选 WinCred 隔断」后直接拉起目标程序（`ElectronGui` / `powershell.exe` + 可选 `AntigravityThemeDaemon.vbs`），使沙盒活跃 PID 数保持 `0→1→2→1` 不归零，彻底消除连续 `/wait` 引发的内核对象目录销毁/重建竞态；
  - `launch_target_in_box` 仅在启用中继或沙盒已存在 `RegHive` 时写入代理（未开启中继的全新沙盒不再额外执行中继预写），`reset_box_antigravity_auth_isolation` 亦合并为单次 `prepare-box-in-box`。
- **修复多行 `BoxGrouping=` 语法兼容与重命名索引偏移（Important #1）**：
  - 重写 `ensure_box_in_grouping` 与 `remove_box_from_grouping`，遍历 `[UserSettings_*]` 下全部 `BoxGrouping=` 行并按首个 `:` 解析 `<父组名>:<成员列表>`（同时兼容旧版括号分组语法），重命名/删除子组沙盒时原地更新而不残留死条目或重复追加到根行；调整 `update_existing_sandbox` 先更新 `BorderColor=` 再执行 `ensure_box_in_grouping`，避免上方插入新行导致切片越界。
- **统一 `OpenCredentials` 校验清理与报错文案（Important #2）**：
  - 新增 `is_truthy_open_credentials_line` 与 `check_open_credentials_error`，快照检测与同步清理统一覆盖 `y/yes/1/true`，并对 `[GlobalSettings]` 与 `[box]` 命中返回差异化提示（命中 `[GlobalSettings]` 时明确提示手动修改 `Sandboxie.ini`，不再误导用户点击同步）。
- **补全后台线程 Panic 兜底与异步 UI 状态同步（Important #3 & #4）**：
  - 在 `src/ui.rs` 新增 `WorkerPanicGuard` RAII 守卫与 `WorkerEvent::RefreshAborted` 事件，覆盖全部 8 处后台线程，异常退出时自动解除 `is_busy` / `refresh_in_flight`；
  - 将 `edit-box` 目标选中切换与 `create-box` 输入框清空延迟到 `ActionFinished` 成功态后再执行，取消 UAC 或操作失败时保留当前编辑状态。
- **增强登录态重置容错与路径/窗口边界（Important #5 & #6 + Minor #1–#5）**：
  - 抽取 `clean_sandbox_antigravity_auth_files`，重置时同步清理沙盒内 `.gemini\google_accounts.json` 与 `.gemini\oauth_creds.json`，遇到损坏的 `app_storage.json` 自动移除并告警继续执行 Chrome Profile 重写；
  - 新增 `normalize_windows_dir_path` 保留 `E:\` 等盘符根目录尾斜杠；
  - 修复 `--chrome ""` 空参数回退、沙盒内子进程关闭 `.corrupt-*` 重复备份、`enum_windows_proc` 可见辅助窗口过滤、`SbieCtrl_HideMessage` 大小写不敏感匹配、`backfill_missing_only_from_quarantine` 改用 `symlink_metadata` 检查宿主机路径、以及 `is_busy` 期间锁定编辑/路径表单。

### Testing
- `cargo test`：**34 passed; 0 failed**（零警告；新增 7 项回归测试覆盖 `prepare-box-in-box` 宿主机拦截与 `--` 透传隔离、多行 `BoxGrouping=` 先子组后根行场景、`OpenCredentials` 真值变体与 `[GlobalSettings]`/`[box]` 提示差异、损坏 `app_storage.json` 与 `.gemini` 凭据清理、`E:\` 盘符根路径归一化、`SbieCtrl_HideMessage` 大小写不敏感同步）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：零错误，仅余 2 条已有 UI 结构建议性 lint（`large_enum_variant`、`too_many_arguments`）。
- `cargo build --release --target-dir target\release_stage`：零错误、零警告完成编译（因宿主机 `target\release\AgentBox.exe` 进程 PID 17968 正在运行占用，改用临时构建目录编译并成功覆盖部署至根目录 `AgentBox.exe`，`4,570,624` 字节）。
- **验证缺口说明**：冷沙盒首次启动 `SBIE2308` 零弹窗、统一中继在线/离线切换与托盘隐藏窗口唤起依赖宿主机真实 Sandboxie-Plus 驱动运行态，需关闭宿主机旧版 `target\release\AgentBox.exe` 后直接运行新版根目录 `AgentBox.exe` 实机复核。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: `enum_windows_proc` 在可见/隐藏分支前统一过滤 `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`
  - `src/sandboxie.rs`: 新增 `prepare-box-in-box`、`normalize_windows_dir_path`、`check_open_credentials_error`、`clean_sandbox_antigravity_auth_files`、多行 `BoxGrouping=` 引擎修复与 6 项单元测试
  - `src/main.rs`: 新增 `prepare-box-in-box` CLI 分发与 `--` 透传参数解析，修复 `--chrome ""` 空参回退并禁用沙盒内重复备份，新增 1 项单元测试
  - `src/ui.rs`: 新增 `WorkerPanicGuard`、`ActionFinished` 延迟选框/清输入、`normalize_windows_dir_path` 与 `is_busy` 表单锁定
  - `progress.md`: 追加本轮修复与验证记录
- 回滚方式：`git checkout -- src/ progress.md`（若仅回退本次修复）或 `git checkout main`

## 2026-12-13 - Task: 彻底修复全量潜在风险审计发现的 Blocking #1、Important #1–#6 与 Minor #1–#6

### What was done
- **拦截 Windows NTFS 目录联接点（Blocking #1）**：
  - 在 `src/sandboxie.rs` 新增 `is_reparse_point_or_symlink`（同时校验 `is_symlink()` 与 `FILE_ATTRIBUTE_REPARSE_POINT = 0x0400`），覆盖 `backfill_missing_only_from_quarantine` 与 `clean_sandbox_antigravity_auth_files`，彻底阻断 `node_modules` 等 NTFS 目录联接点向宿主机回写外部文件或陷入环状递归；`quarantine_and_rescue_shadows` 同步改用 `symlink_metadata().is_ok()` 纳入悬空符号链接。
- **加固删除目录护栏与 `FileRootPath` 解析（Important #1）**：
  - `resolve_box_data_dir_with_section` 从 `[GlobalSettings]` 读取 `FileRootPath` 时若模板未含 `%SANDBOX%`，自动追加 `<sandbox>` 防止多个沙盒指向同一父目录；
  - `is_safe_box_data_dir_to_delete` 升级为校验 `Component::ParentDir`（`..`）、正斜杠统一、保护 `cfg.project_dirs` 及其祖先目录，并要求目录末段匹配沙盒名或包含 `RegHive` / `user\current`。
- **修复强制终止后竞态与文件系统重试（Important #2）**：
  - `stop_box_and_wait` 仅在确实存在运行进程时发送 `/terminate`，并在 PID 归零后补充 300ms 驱动卸载稳定等待；重命名与删除沙盒目录接入 `retry_fs_op`（3 次 × 200ms）。
- **修复 `CredDeleteW` 静默吞错、陈旧代理环境变量残留与 ANSI INI 乱码（Important #3, #4, #5）**：
  - `src/winapi.rs` 的 `tombstone_antigravity_wincred_with_guard` 区分 `ERROR_NOT_FOUND (1168)` 与真实错误码；新增 `decode_ansi_acp`（`MultiByteToWideChar(CP_ACP, MB_ERR_INVALID_CHARS)`）供 `read_ini_lines_auto` 解码无 BOM ANSI/GBK 文件并拒绝坏 UTF-8 BOM 替换字符损坏中文路径；
  - `src/sandboxie.rs` 新增 `apply_or_scrub_relay_env`，在统一中继关闭或离线时从 `prepare-box-in-box` 子进程环境清理指向已配置中继端口的陈旧 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY`。
- **修复 UI 沙盒内触发防护、保存失败回滚与渲染期磁盘扫描（Important #6 + Minor #1–#6）**：
  - 在 `src/ui.rs` 新增 `reject_if_in_sandbox` 覆盖全部 5 个非提权触发器，新增 `mutate_and_save_cfg` 在 11 处配置修改点保存失败时自动回滚 `self.cfg` 内存态并弹窗告警，并新增 `resolved_target_exes` 缓存由后台刷新填充；
  - `src/winapi.rs` `run_elevated_self` 空进程句柄返回 `Err`；`src/main.rs` 提权分支改用 `load_with_backup(..., false)`；`src/sandboxie.rs` 新增 `is_safe_http_url` 校验及 `get_sandbox_snapshot` 同名重复段对齐。

### Testing
- `cargo test`：**38 passed; 0 failed**（零警告；新增 4 项回归测试：真实 `mklink /J` NTFS 目录联接点跳过测试、`[GlobalSettings]` 缺少 `%SANDBOX%` 与删除护栏测试、非 UTF-8 ANSI 解码与坏 UTF-8 BOM 拒绝测试、`is_safe_http_url` 与重复段快照一致性测试）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：零错误，仅余 2 条已有 UI 结构 lint（`large_enum_variant`、`too_many_arguments`）。
- `cargo build --release --target-dir target\release_stage`：零错误、零警告完成编译（`4,606,464` 字节）；因宿主机 `AgentBox.exe`（PID `2956`）正在运行占用，暂保留构建产物于 `target\release_stage\release\AgentBox.exe` 待用户关闭旧窗口后替换根目录 `AgentBox.exe`。
- **验证缺口说明**：宿主机真实 Sandboxie-Plus 驱动冷启动零 `SBIE2308`、运行中重置登录态 `/terminate` 衔接窗口、以及含真实 `pnpm` 联接点的多开沙盒实测需在替换新版 `AgentBox.exe` 后实机复核。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 新增 `decode_ansi_acp`、`CredDeleteW` 非 `ERROR_NOT_FOUND` 报错及 `run_elevated_self` 空句柄拦截
  - `src/sandboxie.rs`: NTFS 重解析点拦截、`read_ini_lines_auto` 编码安全、`FileRootPath`/删除护栏加固、`/terminate` 稳定等待与 FS 重试、离线清理陈旧代理 env、`is_safe_http_url`、重复段对齐与 4 项单元测试
  - `src/main.rs`: 提权分支改用 `AppConfig::load_with_backup(..., false)`
  - `src/ui.rs`: `reject_if_in_sandbox`、`mutate_and_save_cfg` 失败回滚与 `resolved_target_exes` 后台缓存
  - `progress.md`: 追加本轮修复与验证记录
- 回滚方式：`git checkout -- src/ progress.md`（若仅回退本次修复）或 `git checkout main`


## 2026-12-14 - Task: 全面修复安全审计与 Codex 高思考度审查检出的 20 项漏洞与高风险 Bug（S-01~S-08、B-01~B-05、I-01~I-07）

### What was done
- **执行调度说明**：先调用本机 `codex exec`（`gpt-6.3-astra`、`high` 思考度、`workspace-write`）下发全量修复规格，因 Codex 远端返回 `401 Unauthorized` 中断，按用户指令自动切换由 Neon XHigh 接管完成全部 20 项修复与 14 项新增回归单测。
- **防御性安全加固（S-01 ~ S-08）**：
  - **S-01（提权边界与删除守卫）**：新增 `detect_trusted_sandboxie_dir` / `is_trusted_elevated_sandboxie_dir` 校验 `SbieSvc` 服务安装路径，提权 worker 校验默认 `config.json` 与受信任 Sandboxie 目录；`is_safe_box_data_dir_to_delete` 增加全路径重解析点检测、`canonicalize` 及受保护目录内部子路径拦截（兼容 `D:\Program Files\Sandbox\<box>`）。
  - **S-02（INI 注入防护）**：新增 `is_safe_ini_line` 与 `is_safe_user_dir_for_ini_rule`，拦截换行/空字符/通配符/环境变量及指向 `user_home`/`Windows`/`sandboxie_dir` 的 `OpenFilePath` 规则；`write_ini_lines_atomic` 写盘前执行硬不变量校验。
  - **S-03（祖先重解析点与临时文件防 TOCTOU）**：新增 `path_has_reparse_point_between` 覆盖影子迁移、宿主机回补、登录态清理与 WinCred 标记写入；新增 `create_unique_temp_file`（高熵随机名 + `CREATE_NEW`）替换 `File::create`；回补复制改用 `create_new(true)` + `io::copy`。
  - **S-04（Chrome Profile 与 ProgId 校验）**：新增 `is_valid_chrome_profile_dir`、`is_valid_progid`、`is_safe_exe_path_str` 并在绑定写入、列表枚举与宿主机修复入口严格拦截引号、反斜杠与非法控制字符。
  - **S-05（PowerShell 弯单引号转义）**：`escape_ps_single_quoted` 同时双写全部 5 种 PowerShell 单引号分隔符（`'`、`U+2018`、`U+2019`、`U+201A`、`U+201B`）并剔除 `\0`。
  - **S-06（`OpenCredentials` Fail-Closed 与模板递归）**：`check_open_credentials_error` 在 INI 读取失败时拒绝放行，并递归检查 `Template=` 引用节与 `[TemplateSettings]`。
  - **S-07（`theme-patch` 只读降权与默认关闭 CDP）**：将 `.gemini\antigravity\theme-patch` 迁入 `readonly_user_rel_paths`（`ReadFilePath`）并在同步时自动清理旧 `OpenFilePath`；`enable_cdp_theme_daemon` 默认值改为 `false`。
  - **S-08（移除 `cmd.exe /c start` 与统一 `box_name` 校验）**：新增沙盒内 `--action open-url-in-box` 调用 `ShellExecuteExW` 替代 `cmd.exe`，收紧 `is_safe_http_url`，所有 `/box:` 入口统一校验 `is_valid_box_name`。
- **高风险与重要 Bug 修复（B-01 ~ B-05、I-01 ~ I-07）**：
  - **B-01**：新增 `load_backup_path` 与 `AppConfig::reset_corrupt_config_safely`，重置前强制核实/现场备份原文件，保存成功后才解除损坏保护。
  - **B-02**：`block_host_antigravity_protocol` / `restore_host_antigravity_protocol` 完整备份原键存在性、`URL Protocol` 及 `REG_SZ`/`REG_EXPAND_SZ` 类型，恢复时仅安全清理空子键而不再误删整个 `antigravity` 键树。
  - **B-03**：新增 `BackfillFailure` 并挂载至 `SyncResult`，同步反馈明确报告回补失败明细而非静默吞错。
  - **B-04**：进程探测升级为三态 `BoxPidProbe`（`Stopped` / `Running` / `Unknown`）与 `StopBoxOutcome`，抽象 `BoxRuntimeOps` 供单测确定性注入；状态未知时 UI 标黄并阻断迁移/重命名/删除/重置。
  - **B-05**：`BoxManagerApp` 新增 `pending_config_reload` 与 `updated_cfg` 回传，在后台管理操作刷新最新配置落盘前锁定写操作，消除旧配置覆盖竞态。
  - **I-01 ~ I-07**：传播配置保存与重命名回滚错误；`仅删配置` 不再强杀运行中进程；重置弹窗如实披露 Gemini CLI 清理并将损坏 `app_storage.json` 移出为 `.corrupt-*`；`read_ini_lines_auto` 严格校验 UTF-16LE/BE 偶数长度与合法代理项；新增 `run_command_output_with_timeout`、`run_elevated_self` 120s 超时及异步测试链接触发；`reload_sandboxie` 返回 `Result` 并在 UI 分离呈现重载状态；`backup_ini_timestamped` 仅轮换程序自身时间戳格式备份以保护用户手动备份。

### Testing
- `cargo test`：**52 passed; 0 failed**（零警告；较基线 38 项新增 14 项安全与稳定性回归测试，覆盖 S-01~S-08、B-01/B-03/B-04、I-02/I-04/I-05/I-06/I-07，含真实 `mklink /J` 中间目录 Junction 拦截与超时查杀测试）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误**，仅余 1 条既有 UI 函数参数数量 lint（`too_many_arguments`）。
- `cargo build --release`：**零错误、零警告**完成编译，产物 `target\release\AgentBox.exe`（`4,699,648` 字节）。
- **验证缺口说明**：当前会话运行于沙盒环境，未触碰宿主机真实 `Sandboxie.ini`、UAC 提权、`SbieSvc` 注册表或宿主机 `antigravity://` 协议恢复往返；上述真实运行态路径需在宿主机替换最新 `AgentBox.exe` 后实机复核。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 新增 `create_unique_temp_file`、`open_http_url_via_shell`、`detect_trusted_sandboxie_dir` / `is_trusted_elevated_sandboxie_dir`、无损协议备份恢复与 120s 提权等待超时
  - `src/config.rs`: `enable_cdp_theme_daemon` 默认 `false`、`load_backup_path`、`reset_corrupt_config_safely`、`create_unique_temp_file` 保存与 Chrome Profile 名称过滤
  - `src/agents.rs`: 新增 `readonly_user_rel_paths` 并将 `.gemini\antigravity\theme-patch` 迁为只读规则
  - `src/sandboxie.rs`: 全量 S-01~S-08 / B-03~B-04 / I-01~I-07 核心引擎加固、`BoxRuntimeOps` 三态探测与 14 项新增回归测试
  - `src/main.rs`: 新增 `open-url-in-box` action、提权 `--config` 与受信任 Sandboxie 目录校验、回补失败与重载失败提示
  - `src/ui.rs`: `pending_config_reload` 防竞态锁、异步测试链接触发、三态运行展示、部分完成/重载失败告警、目录安全拦截及重置/删除弹窗文案对齐
  - `docs/ARCHITECTURE_AND_GUIDE.md`: 同步更新安全边界与 Fail-Closed 设计说明
  - `progress.md`: 追加本轮修复与验证记录
- 回滚方式：`git checkout -- src/ docs/ARCHITECTURE_AND_GUIDE.md progress.md` 或回退至提交 `d190539`


## 2026-12-14 - Task: 实现 OpenAI GPT / Codex（桌面端 + CLI）沙箱多账号隔离管理

### What was done
- **确立并落地「桌面端 + CLI 按账号分沙盒隔离」核心原则**：
  - 将既有 `id: "codex"` 预设升级为 **OpenAI GPT / Codex (桌面端 + CLI)**（向后兼容 `enabledAgents: ["codex"]`），包含 `gpt_desktop`（`ChatGPT.exe` / `Codex.exe`）与 `codex_cli`（`codex.exe` / `codex.cmd`）双启动目标；同一托管沙盒内桌面端与 CLI 共用该沙盒的独立 GPT 账号，跨沙盒及与宿主机严格隔离。
  - **隔离规则扩展（`src/agents.rs`）**：补齐 `.codex\{auth.json*,models_cache.json,installation_id,cap_sid,secrets,.sandbox-secrets,mcp-oauth-locks,app-server-control,app-server-daemon,process_manager,.codex-global-state.*,state_*.sqlite*,thread_history_*.sqlite*,logs_*.sqlite*,goals_*.sqlite*,queue_*.sqlite*,turn_metadata_*.sqlite*,session_index.jsonl*,slash_command_usage.json*,sqlite,thread-writer-locks,project-metadata-locks,rollout-migrations,automations,browser,computer-use,ambient-suggestions,cache,log,tmp,.tmp}` 与桌面端 `%AppData%\{Codex,ChatGPT,OpenAI}`、`%LocalAppData%\OpenAI\Codex`、`%LocalAppData%\Packages\OpenAI.{Codex,ChatGPT}_*` 的 `WriteFilePath`；保留 `.codex\{AGENTS.md,config.toml,skills,rules,plugins,memories,sessions,archived_sessions,history.jsonl}` 与 `.agents` 的 `OpenFilePath` 共享直通。
  - **桌面端探测与 MSIX 兼容（`src/winapi.rs`、`src/agents.rs`、`src/config.rs`、`src/sandboxie.rs`）**：新增 `detect_openai_desktop_exe`（通过 `HKCU\...\AppModel\Repository\Packages` 识别 `OpenAI.Codex_*` / `OpenAI.ChatGPT_*` 安装路径）与 `agents::is_launchable_file`（兼容 `WindowsApps` 下 0 字节 `IO_REPARSE_TAG_APPEXECLINK` 重解析点别名）；`is_safe_install_dir` 显式跳过 `WindowsApps` 避免误写 `ReadFilePath`。
  - **只读 JWT 账号识别与防串号查重（`src/agents.rs`、`src/sandboxie.rs`）**：新增 `probe_codex_auth_json_display` 仅从 `.codex\auth.json` 的 `id_token` JWT 载荷提取邮箱与套餐类型（如 `alice@example.com (Pro)`，绝不读取或暴露任何 Token/API Key），并将 0 字节 Sandboxie 删除墓碑识别为未登录（`None`）；新增 `normalize_account_identity_for_dedup` 剥离套餐后缀后参与宿主机及跨沙盒防串号告警。
  - **Fail-Closed 隔离预检与沙盒内原生删除墓碑（`src/winapi.rs`、`src/sandboxie.rs`、`src/main.rs`）**：
    - 新增 `check_gpt_auth_isolation_error`：启动 `gpt_desktop` / `codex_cli`、`GPT 独立登录` 或重置登录态前，强制核验无 `OpenCredentials`（含 GlobalSettings 与递归 `Template=`）、已同步完整 GPT `WriteFilePath` 规则、且无冲突 `OpenFilePath`，任一不满足立即安全中止；
    - 新增 `is_openai_wincred_target` / `tombstone_openai_wincred_with_guard` 与 `tombstone_openai_auth_files_with_guard`（通过 `--clear-openai-wincred` / `--clear-openai-auth-files` 接入 `prepare-box-in-box`，严格受 `is_in_sandbox()` 保护）：全新沙盒首次启动或点击重置时，在沙盒内执行 OpenAI WinCred 隔断与 `.codex\auth.json` + 桌面端会话目录删除，由 Sandboxie 驱动生成原生删除墓碑，彻底阻断 Copy-on-Write 透读宿主机账号，同时完整保留共享配置与 `%LocalAppData%\OpenAI\Codex\bin` helper 二进制及 NTFS Junction 拦截防护；
    - 新增 `build_powershell_codex_login_command` 与 `launch_codex_login_in_box` 支持在沙盒隔离终端一键发起 `codex login`。
  - **GUI 交互集成（`src/ui.rs`）**：启用 `codex` 预设时，在启动页新增「GPT 独立登录」与「重置 GPT 登录态」按钮，在管理页新增「重置 GPT 登录态」按钮与确认弹窗（`ConfirmResetBoxGptAuth`），并在预设页 `gpt_desktop` 下补充 MSIX 兼容与独立版路径指引。

### Testing
- `cargo test`：**58 passed; 0 failed**（零警告；较 52 项基线新增 6 项专项测试 + 扩展 CLI 参数测试，覆盖 JWT 邮箱/套餐提取与 0 字节墓碑识别、跨沙盒去套餐后缀查重、桌面端+CLI 隔离规则与 `WindowsApps` 保护、`check_gpt_auth_isolation_error` Fail-Closed 与模板继承拦截、沙盒内登录态清理保留共享/helper 文件与真实 `mklink /J` Junction 阻断、`codex login` PowerShell 命令转义及 OpenAI WinCred 宿主机守卫）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误**，仅余 1 条既有 UI 函数参数数量 lint（`too_many_arguments`）。
- `cargo build --release`：**零错误、零警告**完成编译，产物 `target\release\AgentBox.exe`（`4,784,640` 字节）。
- **验证缺口说明**：当前会话运行于沙盒环境，尚未在宿主机真实 Sandboxie-Plus 驱动下实测 MSIX `ChatGPT.exe` 拉起、真实 `codex login` OAuth 回调与跨沙盒双开，以及宿主机 `Sandboxie.ini` 同步写入；需用户在宿主机替换最新 `AgentBox.exe` 后按验收清单复核。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 新增 `detect_openai_desktop_exe`、`is_openai_wincred_target`、`tombstone_openai_wincred_with_guard` / `tombstone_openai_wincred_in_sandbox`
  - `src/agents.rs`: 升级 `codex` 预设（桌面端 + CLI 双目标与完整运行态隔离路径）、`is_launchable_file`、`probe_codex_auth_json_display`、`normalize_account_identity_for_dedup` 与 0 字节墓碑识别
  - `src/config.rs`: `resolve_target_exe` 兼容 `agents::is_launchable_file`
  - `src/sandboxie.rs`: 新增 `check_gpt_auth_isolation_error`、`clean_sandbox_gpt_auth_files`、`tombstone_openai_auth_files_with_guard`、`reset_box_gpt_auth_isolation`、`build_powershell_codex_login_command`、`launch_codex_login_in_box`、首次启动自动隔断与 6 项新增单元测试
  - `src/main.rs`: 新增 `--clear-openai-wincred`、`--clear-openai-auth-files` 与 `clear-openai-wincred-in-box` 入口及参数单测扩展
  - `src/ui.rs`: 新增「GPT 独立登录」、「重置 GPT 登录态」按钮、后台触发器、`ConfirmResetBoxGptAuth` 弹窗与 `gpt_desktop` 说明
  - `README.md` & `docs/ARCHITECTURE_AND_GUIDE.md`: 同步 GPT/Codex 桌面端 + CLI 隔离边界与使用说明
  - `.agents/memory/INDEX.md` & `.agents/memory/notes/2026-12-14-gpt-desktop-cli-isolation.md`: 沉淀架构决策记忆
  - `progress.md`: 追加本轮实现与验证记录
- 回滚方式：`git checkout -- src/ README.md docs/ARCHITECTURE_AND_GUIDE.md progress.md .agents/memory/` 或回退至提交 `d190539`


## 2026-12-15 - Task: 实现可切换 Codex 认证档案库、Google × Codex 独立自由组合及宿主机认证切换

### What was done
- **定位并根治沙盒内 Agent 指挥 Codex 报未授权问题**：确认 Sandboxie-Plus 的 `WriteFilePath=C:\Users\cc\.codex\auth.json` 为 Box-Only 隔离语义，对未注入独立 `auth.json` 的沙盒完全隐藏宿主机认证文件，导致沙盒内 `codex` 返回 `Not logged in` / `401 Unauthorized`。
- **建立独立 Codex 认证档案库与安全边界（`src/config.rs`、`src/sandboxie.rs`）**：
  - 在 `AppConfig` 新增 `boxCodexAuthProfiles`（每沙盒 Codex 绑定：`None` 沙盒独立 / `"@host"` 同步宿主机快照 / `"<profile_id>"` 指定档案）与 `hostCodexAuthProfile`（宿主机当前追踪档案），同步覆盖重命名、移除沙盒与删除档案时的引用清理；
  - 将多个独立 Codex 认证文件集中托管于 `%LocalAppData%\AgentBox\codex_auth_profiles\<profile_id>.json`（位于用户本地目录而非仓库），并在 `required_closed_paths` 始终加入 `ClosedFilePath=%LocalAppData%\AgentBox\codex_auth_profiles\*` 阻断任意沙盒跨档案偷读；
  - 支持从宿主机 `auth.json`、本地 JSON 文件、任意已登录沙盒提取导入，以及删除档案；全程校验合法 JSON、安全档案名与路径 NTFS 重解析点（Junction/Symlink），绝不暴露 Token。
- **沙盒热切换、全目标启动自愈与宿主机一键切换（`src/sandboxie.rs`）**：
  - 新增 `apply_codex_auth_profile_to_box`：通过宿主机侧原子替换 `<box>\user\current\.codex\auth.json` 实现运行中沙盒即时热切换（无需重启 Antigravity、无需 UAC）；`launch_in_box` 启动**任意目标**（含 Antigravity Agent/IDE、Claude、Codex CLI/桌面端等）前自动校验并注入已绑定的 Codex 认证，并跳过首次启动 `clear_openai_auth_files` 墓碑删除以免误清刚注入的认证；
  - 新增 `apply_codex_auth_profile_to_host`：支持将档案库中的任意认证档案（包括从沙盒提取保存的认证）一键应用为宿主机 `%USERPROFILE%\.codex\auth.json`，首次切换前自动将未纳管的宿主机原认证备份为 `host_backup_<时间戳>`；
  - 沙盒或宿主机切换走原绑定档案前，自动比对账号归一化标识与 `last_refresh`/mtime，将刷新后的同账号 OAuth Token 自动回写更新档案库（不同账号绝不误覆盖）；
  - 同步优化重复账号告警（显式绑定 `@host` 或同档案时不再误报宿主机未独立登录），并在 `stale_managed_rule_keys` 中自动标记遗留不安全 `OpenFilePath=<user_home>` 规则以便同步清理。
- **GUI 组合管理与快捷切换（`src/ui.rs`）**：
  - 启动页沙盒列表新增 `Codex 档案` 标签，并在操作区新增「当前沙盒 Codex 认证」快捷下拉与「热切换 Codex 认证」按钮；
  - 管理页选中沙盒区新增与 Chrome Profile 并列的「Codex 认证档案绑定」，并新增独立「Codex 认证档案库 & 宿主机认证切换」卡片，支持导入宿主机/本地 JSON/沙盒认证、查看使用分布、一键应用到宿主机及确认删除；重置 GPT 登录态时同步解除对应沙盒的 Codex 档案绑定。

### Testing
- `cargo test`：**62 passed; 0 failed**（零警告；新增 4 项回归测试覆盖档案库 CRUD/校验/重命名与删除引用清理、沙盒热切换与同账号 OAuth Token 回写及跨账号防误覆盖、`@host` 快照防误报、宿主机首次自动备份与回写、真实 `mklink /J` NTFS Junction 拦截以及不安全 `OpenFilePath=<user_home>` 自动清理）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误**（仅余 2 条既有 UI `too_many_arguments` 建议性 lint，新增代码零告警）。
- `cargo build --release`：**零错误、零警告**完成编译，产物位于 `target\release\AgentBox.exe`（`4,910,080` 字节；因宿主机正运行旧版根目录 `AgentBox.exe` 占用文件，未直接覆盖根目录文件）。
- **验证缺口说明**：当前会话运行于沙盒 `maquisnoeleen` 内，无法在宿主机执行真实 `Sandboxie.ini` 同步写入与跨沙盒端到端 `codex exec` 热切换复核；需关闭旧版 `AgentBox.exe` 后在宿主机运行新版 `target\release\AgentBox.exe` 实机验收。

### Notes
- 改动文件清单：
  - `src/config.rs`: 新增 `CodexAuthProfileInfo`、`box_codex_auth_profiles`、`host_codex_auth_profile` 及配套存取/清理辅助方法
  - `src/sandboxie.rs`: 新增 Codex 认证档案库 CRUD、沙盒热切换/启动自愈、宿主机一键切换（自动备份+Token 回写）、`ClosedFilePath` 档案库保护、遗留不安全 `OpenFilePath` 清理及 4 项单元测试
  - `src/ui.rs`: 新增启动页 Codex 认证标签与快捷热切换、管理页 Codex 认证绑定与「Codex 认证档案库 & 宿主机认证切换」完整交互及删除确认弹窗
  - `README.md` & `docs/ARCHITECTURE_AND_GUIDE.md`: 同步 Google × Codex 独立账号集合自由组合、档案库安全边界与宿主机切换说明
  - `.agents/memory/notes/2026-12-15-codex-auth-vault-composition.md` & `.agents/memory/INDEX.md`: 沉淀架构决策长期记忆
  - `progress.md`: 追加本轮实现与验证记录
- 回滚方式：`git checkout -- src/config.rs src/sandboxie.rs src/ui.rs README.md docs/ARCHITECTURE_AND_GUIDE.md progress.md .agents/memory/`


## 2026-12-15 - Task: 全面重构 AgentBox 5 标签页界面、双栏沙盒工作台与独立认证中心

### What was done
- **窗口与统一暗色设计体系升级（`src/main.rs`、`src/ui.rs`）**：
  - 将默认窗口尺寸扩充至 `1140 × 760`（最小 `960 × 650`）；统一暗色色板 Token、封装可复用的 `pill_badge`、`section_title`、`sub_panel`、`tab_btn_badge` 组件；底部状态栏支持长文案自动截断防挤压；顶部 Header 实时呈现运行中沙盒数、启用预设、后台探测的统一中继在线状态（`relay_online`），以及带待处理数量角标的动态「一键同步托管配置」按钮与 `Sandboxie` 控制面板快捷入口。
- **重排为 5 个职责清晰的标签页（`src/ui.rs`）**：
  1. **「沙盒工作台」**：改为**左列表 + 右详情控制面板（Master-Detail）双栏工作台**。顶部展示宿主机 AG/Codex 状态条；左栏为带边框色竖条、运行状态胶囊、`Chrome` / `Codex` / 同步状态徽章的沙盒卡片列表；右栏独立分区呈现「① 身份组合（Chrome Profile + Codex 认证同屏热切换与一键提取入库）」「② 启动隔离工具（GUI 桌面应用与 CLI 终端分层分组 + 中继/CDP 紧凑选项）」「③ 进程控制与登录态维护（独立分区防误触）」及「打开沙盒目录 / 隔离区 / 编辑名称颜色」快捷入口，彻底解决旧版底部按钮拥挤溢出问题。
  2. **「认证中心 (Google × Codex)」**：全新独立专页，集中管理宿主机 Codex 认证切换、本机 Chrome Profile 集合折叠总览、Codex 认证档案库（支持留空时自动按邮箱/套餐生成安全档案名、支持一键「应用到宿主机」或「应用到当前选中沙盒」）以及 **Google × Codex 组合总览矩阵表**。
  3. **「沙盒与目录」**：精简专注修改/新建/纳管沙盒与共享代码目录管理，对 `projectDirs` 中遗留的不安全规则（如整用户主目录 `C:\Users\cc`）高亮告警并提供「一键清理不安全目录」按钮。
  4. **「Agent 预设」**：强化已启用卡片高亮边界与路径探测状态胶囊，补齐自定义可执行路径的「恢复自动探测」按钮。
  5. **「系统与安全」**：分组呈现基础路径、宿主机浏览器/协议辅助及 `ClosedFilePath` 冲突目录，并补充 Codex 认证档案库内置自动保护只读提示。
- **后端体验与稳定性加固（`src/sandboxie.rs`）**：
  - 新增 `suggest_codex_profile_id` 供留空档案名时自动按账号/套餐去重命名；公开 `resolve_box_data_dir_best_effort` 支持一键在资源管理器打开沙盒数据目录；
  - 用 `SnapshotPayload` / `PrivilegedActionReq` / `Option<Box<AppConfig>>` 消除全部 Clippy `too_many_arguments` 与 `large_enum_variant` 告警；
  - 修复 `run_command_output_with_timeout` 超时路径中阻塞等待 `out_thread.join()`/`err_thread.join()` 可能因孙进程继承管道句柄而无限挂起的隐患。

### Testing
- `cargo test`：**62 passed; 0 failed**（`0.86s`，零警告；已包含 `suggest_codex_profile_id` 去重命名与 `test_i05_command_timeout_kills_hung_process` 回归验证）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误、零警告**。
- `cargo build --release`：**零错误、零警告**完成编译，产物位于 `target\release\AgentBox.exe`。
- **验证缺口说明**：当前会话运行于沙盒内，GUI 视觉排布、窗口缩放手感与宿主机端到端交互需关闭旧版 `AgentBox.exe` 后在宿主机运行新版 `target\release\AgentBox.exe` 实机验收。

### Notes
- 改动文件清单：
  - `src/main.rs`: 默认窗口尺寸扩至 `1140 × 760`（最小 `960 × 650`）
  - `src/sandboxie.rs`: 新增 `suggest_codex_profile_id` 自动命名、公开 `resolve_box_data_dir_best_effort`、修复 `run_command_output_with_timeout` 超时管道线程防挂起并补充单测
  - `src/ui.rs`: 全面升级 5 标签页架构、双栏「沙盒工作台」、独立「认证中心」、不安全共享目录一键清理、预设「恢复自动探测」、统一暗色组件库并清零全部 Clippy 警告
  - `progress.md`: 追加本轮重构与验证日志
- 回滚方式：`git checkout -- src/main.rs src/sandboxie.rs src/ui.rs progress.md`


## 2026-12-15 - Task: 修复「沙盒工作台」双栏拥挤/按钮下拉框重叠裁切问题，改为全宽上下舒展布局

### What was done
- **根治「沙盒工作台」双栏挤压与重叠裁切（`src/ui.rs`）**：
  - 将原先在窄屏/高 DPI 下容易互相挤压裁切的左右双栏布局改为**全宽上下结构（外层顺滑滚动）**：顶部宿主机紧凑条 + 上部全宽托管沙盒列表（自适应高度滚动，无 `right_to_left` 越界）+ 下部全宽当前沙盒控制面板；
  - 将「① 身份组合配置 (Google × Codex)」从易撑爆列宽的 `egui::Grid` 替换为两条独立全宽 `sub_panel` 流式行（`340px` 宽下拉框 + 按钮留白充足，绝不重叠或裁切），同时保留② 启动隔离工具与③ 进程控制与登录态维护的清晰分层。
- **消除其余标签页的潜在 `right_to_left` 遮挡风险（`src/ui.rs`）**：
  - 「认证中心」的 Codex 档案卡片改为上信息行 + 下操作行两层排布，避免长邮箱/多沙盒标签与右侧操作按钮撞车；组合总览矩阵套入水平滚动容器防止长文本挤出右侧按钮；
  - 「Agent 预设」每个目标条改为首行标签/徽章/路径按钮 + 次行完整路径，杜绝长路径与「指定路径.../恢复自动探测」重叠。

### Testing
- `cargo test`：**62 passed; 0 failed**（`0.64s`，零警告）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误、零警告**。
- `cargo build --release`：**零错误、零警告**完成编译。
- **验证缺口说明**：当前会话运行于沙盒内，实际 DPI 缩放与宿主机点击体验需在宿主机打开最新 `AgentBox.exe` 复核。

### Notes
- 改动文件清单：
  - `src/ui.rs`: 将「沙盒工作台」改为全宽上下流式布局，移除易冲突的窄双栏 `Grid` 与多处 `right_to_left` 排布
  - `progress.md`: 追加本轮布局修复与验证记录
- 回滚方式：`git checkout -- src/ui.rs progress.md`


## 2026-12-15 - Task: 修复「GPT 独立登录」未按绑定 Chrome Profile 打开及中继离线代理超时问题

### What was done
- **修复沙盒内写入 Chrome Profile URL 绑定失败（根因 #1，`src/winapi.rs`、`src/sandboxie.rs`）**：
  - 实测 Sandboxie 5.74 沙盒内访问 `HKCU\Software\Classes` 返回 `ERROR_FILE_NOT_FOUND (2)` / `ERROR_ACCESS_DENIED (5)`，导致 `set_hkcu_classes_default_str` 全线失败（`PREPARE_BIT_CHROME_FAILED = 102`），`codex login` 弹浏览器时退回系统默认浏览器/默认 Profile；而向 `HKEY_CLASSES_ROOT` 写入返回 `ERROR_SUCCESS (0)` 且安全隔离在沙盒虚拟 `RegHive` 中；
  - 新增 `winapi::set_sandbox_classes_default_str`（强制 `is_in_sandbox()` 守卫，优先写 `HKEY_CLASSES_ROOT\<subkey>`，仅失败时回退 `HKCU\Software\Classes\<subkey>`），并在 `apply_chrome_profile_in_current_process` 中切换调用。
- **消除 `Start.exe` 空格参数二次拆分隐患（根因 #2，`src/main.rs`、`src/sandboxie.rs`）**：
  - 为 `prepare-box-in-box` 新增 `--chrome-b64` / `--profile-b64` UTF-8 Base64 传参通道（保留 `--chrome` / `--profile` 兼容），`spawn_in_box_prepare` 改用 Base64 传递含空格的 `C:\Program Files\...\chrome.exe` 与 `Profile 14`。
- **修复统一中继离线时 `codex login` 访问 `auth.openai.com` 超时（根因 #3，`src/sandboxie.rs`）**：
  - 新增 `parse_wininet_proxy_for_env` 与 `resolve_effective_cli_proxy_urls`：当统一中继（如 `:17890`）离线或未启用时，若宿主机启用了系统 WinINET 代理（如 `127.0.0.1:7897`），自动将其转换为 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` 并附带 `NO_PROXY=localhost,127.0.0.1,::1` 注入 `codex login` 与 CLI 进程，避免 `codex`（Rust reqwest）直连超时；
  - 优化 `build_powershell_codex_login_command_with_context` 登录提示，清晰打印当前生效的绑定 Chrome Profile 与代理地址，并提示支持手动复制 `auth.openai.com` 链接到无痕/其他浏览器完成 `localhost:1455` 回调。

### Testing
- `cargo test`：**62 passed; 0 failed**（`0.73s`，零警告；扩展 `test_powershell_codex_login_command_and_openai_wincred_guard` 覆盖 Base64 往返、WinINET 多种代理格式解析与注入拦截、以及中继离线回退代理注入）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误、零警告**。
- `cargo build --release`：**零错误、零警告**完成编译（`29.84s`），并成功覆盖部署至根目录 `AgentBox.exe`（SHA-256 前缀 `B14D7C73D912DAEB`，与 `target\release\AgentBox.exe` 一致）。
- **沙盒内实测验证（`runaanis06`）**：
  - 执行 `target\release\AgentBox.exe --action prepare-box-in-box --box runaanis06 --apply-chrome --chrome-b64 ... --profile-b64 ... --progids http,https,ChromeHTML,MSEdgeHTM` 返回 **`EXIT=0`**；
  - 复核 `HKCR\{http,https,ChromeHTML,MSEdgeHTM}\shell\open\command` 全部为 `"C:\Program Files\Google\Chrome\Application\chrome.exe" --profile-directory="Profile 14" -- "%1"`；
  - 调用 Windows Shell `AssocQueryStringW(0, ASSOCSTR_COMMAND, "https", "open")` 返回 `hr=0x00000000`，解析结果完全匹配 `"C:\Program Files\Google\Chrome\Application\chrome.exe" --profile-directory="Profile 14" -- "%1"`。
- **验证缺口说明**：从宿主机 `AgentBox.exe` 图形界面发起的端到端「应用 Chrome 绑定 + GPT 独立登录」及 OAuth 浏览器回调落盘需由用户在宿主机打开最新 `AgentBox.exe` 实机复核。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 引入 `HKEY_CLASSES_ROOT`，以 `set_sandbox_classes_default_str` 替换失效的 `set_hkcu_classes_default_str`
  - `src/main.rs`: 支持 `--chrome-b64` / `--profile-b64` 参数解析与解码
  - `src/sandboxie.rs`: 切用 `set_sandbox_classes_default_str`、`spawn_in_box_prepare` 改走 Base64 参数、新增 `decode_base64_utf8` / WinINET 代理回退解析 / 登录上下文提示并补充单测
  - `AgentBox.exe`: 已更新为最新 Release 构建产物
  - `progress.md`: 追加本轮修复与验证日志
- 回滚方式：`git checkout -- src/winapi.rs src/main.rs src/sandboxie.rs progress.md`


## 2026-12-15 - Task: 实现沙盒 Chrome 多 Profile 扩展本体与扩展数据复用（零登录态）

### What was done
- **扩展清单扫描与配置持久化（`src/config.rs`）**：
  - 在 `AppConfig` 新增 `chrome_ext_source_profile`（默认 `"Default"`）与 `chrome_shared_extension_ids`（`#[serde(default)]` 兼容旧配置）；
  - 新增 `ChromeExtensionInfo`、`is_valid_chrome_extension_id`（严格校验 32 位 `a..=p`）及 `list_chrome_extensions_in_root` / `list_chrome_extensions`，自动选取最新版本目录、解析 `_locales`（优先 `zh_CN`/`zh`/`default_locale`/`en`）本地化扩展名称、识别 `Local`/`Sync`/`IndexedDB` 数据占用并跳过 Chrome 内置 `nmmhkkegccagdldgiimedpiccmgmieda` 组件与 `Temp` 目录。
- **第 1 层：Chrome 官方策略 `ExtensionInstallForcelist` 托管（`src/winapi.rs`、`src/main.rs`）**：
  - 新增 `merge_chrome_forcelist_entries`、`read_chrome_extension_forcelist_ids`、`read_managed_chrome_extension_policy_ids` 与 `apply_chrome_extension_forcelist`（内置 `is_in_sandbox()` 与 `is_admin()` 守卫）；
  - 写入 `HKLM\SOFTWARE\Policies\Google\Chrome\ExtensionInstallForcelist` 时通过 `HKLM\SOFTWARE\AgentBox\ManagedChromeExtForcelist` 追踪托管项，无损保留宿主机原有外部策略，清空托管策略时若无外部项则自动删除空策略键；
  - 在 `src/main.rs` 提权分发器新增 `--action apply-chrome-ext-policy` 与 `--action clear-chrome-ext-policy`，直接读取经安全校验的默认 `config.json` 执行。
- **第 2 层：严格白名单扩展数据同步引擎（`src/sandboxie.rs`）**：
  - 新增 `is_chrome_process_running`（Fail-Closed 检测 `chrome.exe`，运行中强制拦截防 LevelDB 损库）与 `sync_chrome_extension_data_in_root` / `sync_chrome_extension_data`；
  - 严格限定仅同步已勾选扩展的 4 个白名单子目录（`Local Extension Settings\<id>`、`Sync Extension Settings\<id>`、`IndexedDB\chrome-extension_<id>_0.indexeddb.{leveldb,blob}`），跳过 LevelDB `LOCK`、全路径拦截 NTFS 重解析点/联接点、覆盖前将目标旧数据备份至 `<User Data>\AgentBoxExtSyncBackup\<时间戳>`（自动轮转保留最近 3 份），结构上绝不触碰 `Cookies`、`Extension Cookies`、`Login Data`、`Web Data`、`Local/Session Storage`、`Preferences`、`Secure Preferences` 等任何登录态文件。
- **「认证中心」可视化交互（`src/ui.rs`）**：
  - 在「认证中心」新增「Chrome 扩展与扩展数据复用（零登录态）」卡片：支持切换源 Profile、一键「全选 / 全选(排除ChatGPT) / 清空勾选」、查看各扩展数据标记与策略生效状态、对可能含扩展内会话的扩展给出醒目提示，并提供「应用/清空扩展自动安装策略 (UAC)」与「按全部或单个已绑定沙盒 Profile 同步所选扩展数据」操作。

### Testing
- `cargo test`：**64 passed; 0 failed**（`0.85s`，零警告；新增 2 项回归测试 `test_chrome_extension_scanner_and_forcelist_policy_merge` 与 `test_chrome_extension_data_whitelist_sync_excludes_login_state_and_blocks_junction`，验证 `_locales` 中文名解析、外部策略保留与注入拦截、白名单扩展数据复制+`LOCK` 跳过+自动备份、登录态与 `Bookmarks` 零触碰以及 NTFS 联接点安全拦截）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误、零警告**。
- `cargo build --release`：**零错误、零警告**完成编译（`35.45s`），产物位于 `target\release\AgentBox.exe`。
- **部署与验证缺口说明**：尝试覆盖根目录 `AgentBox.exe` 时因宿主机旧 `AgentBox.exe` 进程正在运行被锁定；需关闭宿主机运行中的 `AgentBox.exe` 后将 `target\release\AgentBox.exe` 覆盖至根目录 `AgentBox.exe`，并在宿主机实机复核 UAC 策略写入与关闭 Chrome 后的扩展数据同步效果。

### Notes
- 改动文件清单：
  - `src/config.rs`: 新增 `ChromeExtensionInfo`、`chrome_ext_source_profile`、`chrome_shared_extension_ids`、ID 校验与扩展目录/本地化名称扫描器
  - `src/winapi.rs`: 新增 `HKLM` `ExtensionInstallForcelist` 策略读取/合并/写入/清空辅助函数
  - `src/main.rs`: 提权 worker 新增 `apply-chrome-ext-policy` 与 `clear-chrome-ext-policy`
  - `src/sandboxie.rs`: 新增 Chrome 进程 Fail-Closed 检测、白名单扩展数据同步与备份轮转引擎及 2 项单元测试
  - `src/ui.rs`: 在「认证中心」新增「Chrome 扩展与扩展数据复用（零登录态）」面板与异步后台任务
  - `docs/ARCHITECTURE_AND_GUIDE.md` & `progress.md`: 同步新功能文档与变更日志
- 回滚方式：`git checkout -- src/config.rs src/winapi.rs src/main.rs src/sandboxie.rs src/ui.rs docs/ARCHITECTURE_AND_GUIDE.md progress.md`


## 2026-12-15 - Task: 修复非域控个人 Windows 上 Chrome 屏蔽 `ExtensionInstallForcelist` 导致扩展未出现的问题

### What was done
- **定位根因**：实机核查显示第 2 层扩展数据同步已成功写入 `Profile 14 / 16 / 17`（且已生成备份 `AgentBoxExtSyncBackup\20261215-183707`），`HKLM\SOFTWARE\Policies\Google\Chrome\ExtensionInstallForcelist` 亦已写入全部 4 项扩展，但在个人非域控 Windows 上 Chrome 159 将 `ExtensionInstallForcelist` 归类为企业敏感策略并静默拦截忽略，导致目标 Profile 的 `Extensions` 目录未拉取扩展。
- **改用 Chrome 官方外部扩展注册表（HKCU，无需管理员权限）**：
  - 在 `src/winapi.rs` 新增 `compute_chrome_external_ext_diff`、`read_chrome_external_extension_ids`、`read_managed_chrome_external_extension_ids` 与 `apply_chrome_external_extensions`，将勾选的扩展写入 `HKCU\Software\Google\Chrome\Extensions\<id>`（`update_url = https://clients2.google.com/service/update2/crx`），并通过 `HKCU\Software\AgentBox\ManagedChromeExternalExtensions` 追踪托管项以支持无损增量更新与清空（不影响其他程序写入的外部扩展）。
  - 在 `src/ui.rs` 将「认证中心」第 1 层切换为「注册自动安装扩展 (无需 UAC)」与「清空托管外部扩展」，当检测到此前遗留的 `HKLM` 托管策略时额外展示「清理旧 HKLM 策略 (UAC)」快捷按钮，并补充首次打开目标 Profile 后在右上角菜单或 `chrome://extensions` 启用一次的操作指引。
  - 在 `src/sandboxie.rs` 扩展 `test_chrome_extension_scanner_and_forcelist_policy_merge` 覆盖 `compute_chrome_external_ext_diff` 增量/清空/非法 ID 拦截校验。

### Testing
- `cargo test`：**64 passed; 0 failed**（`1.09s`，零警告）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误、零警告**。
- `cargo build --release`：**零错误、零警告**完成编译（`33.17s`），并同步部署或保留在 `target\release\AgentBox.exe`。
- **验证缺口说明**：当前会话位于沙盒内，需在宿主机运行新版 `AgentBox.exe` 点击「注册自动安装扩展 (无需 UAC)」（及可选「清理旧 HKLM 策略」）后打开 `Profile 14 / 16 / 17` 实机验证 Chrome 拉取与启用效果。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 新增 HKCU 外部扩展注册表读写/增量更新/清理函数并移除未使用读策略函数
  - `src/ui.rs`: 第 1 层切至 HKCU 外部扩展（免 UAC）并保留旧 HKLM 策略一键清理入口
  - `src/sandboxie.rs`: 补充 `compute_chrome_external_ext_diff` 回归断言
  - `docs/ARCHITECTURE_AND_GUIDE.md` & `progress.md`: 同步说明与记录
- 回滚方式：`git checkout -- src/winapi.rs src/ui.rs src/sandboxie.rs docs/ARCHITECTURE_AND_GUIDE.md progress.md`


## 2026-12-15 - Task: 移除易误触的扩展清理/策略操作，收敛为「只增不删」单一按钮一键同步 Chrome 扩展与数据

### What was done
- **彻底移除会触发 Chrome 卸载扩展的危险清理操作（`src/winapi.rs`、`src/main.rs`、`src/ui.rs`）**：
  - 删除 `HKLM\...\ExtensionInstallForcelist` 写入/清理代码及 `apply-chrome-ext-policy` / `clear-chrome-ext-policy` 提权动作；
  - 删除会移除 `HKCU\Software\Google\Chrome\Extensions\<id>` 键的「清空托管外部扩展」逻辑，将注册收敛为**严格只增不删**的 `register_chrome_external_extensions_additive`，从根源上杜绝 Chrome 因注册表删除而卸载宿主机 `Default` 或其他 Profile 的扩展并清空数据。
- **合并为单一「一键同步所选扩展与数据」入口（`src/sandboxie.rs`、`src/ui.rs`）**：
  - 在 `src/sandboxie.rs` 新增统一入口 `sync_chrome_extensions_and_data`：确认非沙盒且 `chrome.exe` 未运行后，顺序执行「白名单扩展数据同步（自动备份旧数据、零登录态）」+「只增不删注册所选扩展到 `HKCU\Software\Google\Chrome\Extensions`（无需 UAC）」；
  - 在 `src/ui.rs`「认证中心」将原两层多按钮面板精简为单一「选择同步目标 + 一键同步所选扩展与数据（需先关闭 Chrome）」操作行。
- **宿主机 `Default` 恢复确认**：复核宿主机 `Default` 扩展数据目录已恢复完好（ZeroOmega `Local 7.33 MB / IDB 3.06 MB`、沉浸式翻译 `Local 7.74 MB / IDB 176 KB`、油猴 `Local 6.21 MB`）。

### Testing
- `cargo test`：**64 passed; 0 failed**（`0.73s`，零警告）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误、零警告**。
- `cargo build --release`：**零错误、零警告**完成编译（`31.27s`）。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 移除 HKLM 策略与注册表删除逻辑，保留只增不删 `register_chrome_external_extensions_additive`、`normalize_chrome_extension_ids` 与 `read_chrome_external_extension_ids`
  - `src/main.rs`: 移除 `apply-chrome-ext-policy` / `clear-chrome-ext-policy` 提权分发
  - `src/sandboxie.rs`: 合并为 `sync_chrome_extensions_and_data` 并更新回归单测
  - `src/ui.rs`: 精简「认证中心」Chrome 扩展同步卡片为单一安全一键按钮
  - `docs/ARCHITECTURE_AND_GUIDE.md` & `progress.md`: 同步精简后的架构说明与变更日志
- 回滚方式：`git checkout -- src/winapi.rs src/main.rs src/sandboxie.rs src/ui.rs docs/ARCHITECTURE_AND_GUIDE.md progress.md`


## 2026-12-15 - Task: 彻底修复 `codex login` 登录认证未拉起沙盒绑定 Chrome Profile 的问题（`webbrowser-rs` `ASSOCSTR_EXECUTABLE` 剥离参数）

### What was done
- **定位根因**：分析 `codex.exe` 二进制与本机 `AssocQueryStringW` 实测确认：`codex login` 内置 Rust `webbrowser-1.2.4` 在 Windows 上调用 `AssocQueryStringW(ASSOCF_NONE, ASSOCSTR_EXECUTABLE, "http", NULL)` 获取默认浏览器可执行文件路径，Windows 会从 `"chrome.exe" --profile-directory="Profile 16" -- "%1"` 中**只提取 `arg0`（`chrome.exe`）并剥离所有参数（包括 `--profile-directory=...`）**，随后直接执行 `chrome.exe <url>`，导致始终落回 Chrome 上次/默认 Profile 而非沙盒绑定的 Chrome Profile。
- **实现沙盒内原生 URL 转发器（`src/sandboxie.rs`、`src/main.rs`）**：
  - 在 `apply_chrome_profile_in_current_process` 中将当前沙盒的 `BoundChromeExe` 与 `BoundChromeProfile` 写入该沙盒隔离的 `HKCU\Software\AgentBox`，并将 `HKCR\{http,https,ChromeHTML,MSEdgeHTM,...}\shell\open\command` 设为 `"<AgentBox.exe>" "%1"`；
  - 无论调用方走 `ShellExecuteW`（`ASSOCSTR_COMMAND`）还是 Rust `webbrowser-rs` / `codex login`（`ASSOCSTR_EXECUTABLE`），均会在沙盒内静默唤起 `AgentBox.exe "<url>"`（GUI 子系统无黑框闪烁）；
  - 在 `src/main.rs` 入口（早于 `SingleInstanceGuard` 与界面初始化）新增 `extract_sandbox_relay_url_from`，当 `is_in_sandbox()` 为真且参数为合法 `http/https` URL 时，调用 `open_url_in_bound_chrome_from_sandbox` 读取本沙盒的 `BoundChromeExe` 与 `BoundChromeProfile`，严格校验 URL/路径/Profile 后直接拉起 `chrome.exe --profile-directory="<Profile>" -- "<url>"`（经 `BreakoutProcess=chrome.exe` 准确在对应 Chrome Profile 中打开授权页）；
  - 同步将 `spawn_in_box_chrome_profile_apply` 与 `apply-chrome-profile-in-box` 升级为 `--chrome-b64` / `--profile-b64` 传参，消除 `Start.exe` 空格拆分。

### Testing
- `cargo test`：**66 passed; 0 failed**（`0.81s`，零警告；新增 `extract_sandbox_relay_url_accepts_http_urls_and_rejects_actions_or_unsafe_schemes` 与 `test_sandbox_url_relay_command_and_bound_chrome_args` 2 项回归测试）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误、零警告**。
- `cargo build --release --target-dir target\release_stage`：**零错误、零警告**完成编译（`36.09s`；因宿主机正运行旧 `target\release\AgentBox.exe` 占用该路径，经暂存目录编译后成功覆盖部署至根目录 `AgentBox.exe`，SHA-256 前缀 `7205E85BD5193059`）。
- **沙盒内实测验证（`maquisnoeleen`）**：
  - 执行根目录 `AgentBox.exe --action prepare-box-in-box --box maquisnoeleen --apply-chrome --chrome-b64 ... --profile-b64 ... --progids http,https,ChromeHTML,MSEdgeHTM` 返回 `EXIT=0`；
  - 复核沙盒隔离 `HKCU\Software\AgentBox`：`BoundChromeExe = C:\Program Files\Google\Chrome\Application\chrome.exe`、`BoundChromeProfile = Profile 16`；
  - 复核 `AssocQueryStringW(ASSOCSTR_COMMAND, "http"/"https")` 返回 `"E:\Projects\AgentBox\AgentBox.exe" "%1"`，且 `AssocQueryStringW(ASSOCSTR_EXECUTABLE, "http"/"https")` 返回 `E:\Projects\AgentBox\AgentBox.exe`（不再剥离绑定 Profile）。
- **验证缺口说明**：从宿主机关闭旧版 `target\release\AgentBox.exe` 后直接运行新版根目录 `AgentBox.exe` 发起「GPT 独立登录」并验证 Chrome 自动在目标 Profile 弹出 OpenAI 授权页与回调写入，需在宿主机实机复核。

### Notes
- 改动文件清单：
  - `src/sandboxie.rs`: 新增 `sandbox_url_relay_command_value`、`build_bound_chrome_launch_args`、`open_url_in_bound_chrome_from_sandbox`；更新 `apply_chrome_profile_in_current_process` 与 `spawn_in_box_chrome_profile_apply` 并新增单测
  - `src/main.rs`: 新增沙盒 URL 转发拦截（早于单实例锁）、支持 `apply-chrome-profile-in-box` 的 `--chrome-b64`/`--profile-b64` 并新增单测
  - `AgentBox.exe`: 已更新为最新 Release 构建产物（`7205E85BD5193059`）
  - `docs/ARCHITECTURE_AND_GUIDE.md` & `progress.md`: 同步架构说明与变更日志
- 回滚方式：`git checkout -- src/sandboxie.rs src/main.rs docs/ARCHITECTURE_AND_GUIDE.md progress.md`


## 2026-12-15 - Task: 修复沙盒 URL 转发拦截 OAuth 链接 `&`/`%` 导致拉起管理界面的 Bug

### What was done
- **定位根因**：`extract_sandbox_relay_url_from` 与 `build_bound_chrome_launch_args` 复用了面向 `cmd.exe` 的 `is_safe_http_url`，该函数拒绝 `&` 与 `%` 字符；而 OpenAI OAuth 链接必然包含查询参数 `&` 与百分号编码（如 `redirect_uri=http%3A%2F%2Flocalhost%3A1455%2Fauth%2Fcallback`），导致校验返回 `false`，未能拦截转发并落回启动 `AgentBox.exe` 图形管理界面。
- **修复校验并兼容更多调用参数形式（`src/sandboxie.rs`、`src/main.rs`）**：
  - 新增专用于 `CreateProcessW` 直接传参（不经过 `cmd.exe`）的 `is_safe_browser_http_url`：严格校验 `http://` / `https://`、长度上限 `16384`、禁止空白符/控制字符/`"`/`\`，完整放行标准 RFC 3986 查询参数与百分号编码（`&`、`%`、`=`、`+` 等）；
  - `extract_sandbox_relay_url_from` 切用 `is_safe_browser_http_url`，显式排除 `--action` 内部调用，并兼容单参数、`-- <url>` 与 `--single-argument <url>`；
  - 扩展单测覆盖真实 OpenAI OAuth 含 `&`/`%3A%2F%2F`/`%20` 链接与非法 `"`/`file://` 拦截。
- **根目录占用自动重命名部署**：按用户要求，当根目录 `AgentBox.exe` 被运行中进程占用时自动重命名为 `AgentBox.old.<时间戳>.exe`，并将新编译产物直接部署至根目录 `E:\Projects\AgentBox\AgentBox.exe`（同时自动清理旧的未占用 `.old.*.exe`）。

### Testing
- `cargo test`：**66 passed; 0 failed**（`0.73s`，零警告）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误、零警告**。
- `cargo build --release --target-dir target\release_stage`：**零错误、零警告**完成编译（`31.05s`）。
- **根目录部署实测**：旧占用的 `AgentBox.exe` 自动重命名为 `AgentBox.old.20261215-193503.exe`，新版已部署至根目录 `E:\Projects\AgentBox\AgentBox.exe`（SHA-256 前缀 `108A585AE8324E7D`，与暂存产物校验一致）。
- **验证缺口说明**：宿主机点击新版根目录 `AgentBox.exe` 的「GPT 独立登录」验证 Chrome 绑定 Profile 实际弹出并完成回调落盘，需在宿主机实机复核。

### Notes
- 改动文件清单：
  - `src/sandboxie.rs`: 新增 `is_safe_browser_http_url`，更新 `build_bound_chrome_launch_args` 与回归单测
  - `src/main.rs`: 更新 `extract_sandbox_relay_url_from` 切用 `is_safe_browser_http_url`、支持 `--single-argument` 并更新单测
  - `AgentBox.exe`: 已更新为最新 Release 构建产物（`108A585AE8324E7D`）
  - `progress.md`: 追加本轮修复与部署记录
- 回滚方式：`git checkout -- src/sandboxie.rs src/main.rs progress.md`


## 2026-12-15 - Task: 修复 `codex login` 登录成功后界面未自动出现/点亮「提取当前登录入库」的问题

### What was done
- **定位根因**：实查 `runaanis06\user\current\.codex\auth.json` 已于 `19:59:07` 成功写入有效 Plus 账号登录态（`4484` 字节，`codex-login.log` 记录 `oauth token exchange succeeded`），但 `src/ui.rs` 的 1.5 秒后台轮询 `spawn_running_poll` 此前仅轮询运行 PID/窗口而不重探 `preset_accounts`，导致登录完成后界面不会自动感知新写入的 `.codex\auth.json`（需手动点「刷新」），且「提取当前登录入库」按钮呈暗灰色并位于分区①远离「GPT 独立登录」。
- **界面自动实时感知与醒目就近入口（`src/ui.rs`）**：
  - 在 `spawn_running_poll` / `WorkerEvent::RunningPollReady` 中轻量并行探测每个托管沙盒的 `codex` 与 `antigravity` 登录态；一旦检测到账号变化（特别是从无到有完成 `codex login`），1.5 秒内自动更新 `info.preset_accounts`、在状态栏提示新检测到的账号并触发一次全量刷新以同步查重与档案状态；
  - 将有登录态时的「提取当前登录入库」按钮改为醒目绿色（`ACCENT_GREEN`）并在悬停提示展示当前检测到的 Codex 账号，同时在分区③「GPT 独立登录」按钮紧邻右侧同步提供「提取当前登录入库」快捷按钮。

### Testing
- `cargo test`：**66 passed; 0 failed**（`0.79s`，零警告）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误、零警告**。
- `cargo build --release --target-dir target\release_stage`：**零错误、零警告**完成编译（`35.50s`），并按占用重命名规则部署至根目录 `E:\Projects\AgentBox\AgentBox.exe`。

### Notes
- 改动文件清单：
  - `src/ui.rs`: 1.5s 轮询自动探测 `codex`/`antigravity` 登录态变化并自动刷新；分区①与分区③「GPT 独立登录」旁均提供醒目绿色「提取当前登录入库」按钮
  - `AgentBox.exe`: 已更新至根目录最新 Release 构建产物
  - `progress.md`: 追加本轮修复与验证记录
- 回滚方式：`git checkout -- src/ui.rs progress.md`


## 2026-12-15 - Task: 重构 4 标签页高内聚界面、工作台去冗并实现「账号与认证」一键无污染自动入库 Codex 登录

### What was done
- **后端：不依赖特定沙盒的「一键隔离登录并自动入库」引擎（`src/sandboxie.rs`）**：
  - 新增 `VaultCodexLoginSession`、`pick_codex_login_runner_box`（按「空闲无登录 > 空闲 > 运行中无登录 > 任意可用」优先级自动挑隔离沙盒）、`start_vault_codex_login`、`is_vault_codex_login_auth_ready`、`finalize_vault_codex_login` 与 `restore_codex_login_runner_box`；
  - 发起登录前先快照备份临时沙盒原有的 `.codex\auth.json`（不改 `config.json` 中该沙盒的 Chrome 绑定），登录按用户在「账号与认证」选择的浏览器 Profile 打开 OpenAI 授权页；
  - 后台 1.5 秒轮询自动检测到新 `auth.json` 写入后，自动命名提取入库至 Codex 认证档案库，并立即原子还原临时沙盒原本的 `.codex\auth.json` 与 Chrome Profile 绑定（支持中途「取消并还原」），完全不污染任何已有沙盒；
  - 新增单元测试 `test_vault_codex_login_runner_selection_and_non_polluting_finalize` 验证沙盒选择优先级、登录完成识别、自动入库及临时沙盒原 `auth.json` 无损还原。
- **界面与功能设置重构为 4 个高内聚标签页（`src/ui.rs`）**：
  1. **「工作台」**：彻底去冗，移除重复的「GPT 独立登录」「提取当前登录入库」与低频中继/CDP 开关，聚焦「选沙盒 → 组合 Google × Codex（带快捷入口「新增 / 管理档案 →」）→ 一键启动工具 → 关闭进程 / 登录态重置」。
  2. **「账号与认证」**：重构页面信息优先级——顶部宿主机 Codex 认证切换与折叠 Chrome Profile 集合 → 核心置顶「Codex 认证档案库」（内置醒目「选择登录浏览器 Profile + 登录新增 Codex 账号（自动隔离入库）」与登录中实时等待/取消条，保留手动导入宿主机/JSON/已有沙盒提取）→「Google × Codex 组合总览矩阵」→「Chrome 扩展与数据一键同步（只增不删 · 零登录态）」。
  3. **「沙盒与规则」**：统一全部会写入 `Sandboxie.ini` 的管理项——修改/新建/纳管/删除沙盒 + 共享代码目录（`OpenFilePath`）+ 迁入原系统页的沙盒屏蔽目录（`ClosedFilePath`）。
  4. **「工具与系统」**：合并原「Agent 预设」与「系统与安全」及原工作台低频开关——顶部「网络中继与运行选项」（统一中继开关/端口/实时在线状态、Antigravity CDP 守护、GUI 安装目录只读保护即时保存）→「主流 AI Agent 适配预设」→「基础路径与宿主机辅助」。

### Testing
- `cargo test`：**67 passed; 0 failed**（`0.78s`，零警告；新增 `test_vault_codex_login_runner_selection_and_non_polluting_finalize`）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**零错误、零警告**。
- `cargo build --release --target-dir target\release_stage`：**零错误、零警告**完成编译（`33.66s`），并按占用重命名规则部署至根目录 `E:\Projects\AgentBox\AgentBox.exe`。
- **验证缺口说明**：宿主机 4 标签页视觉排布与「登录新增 Codex 账号（自动隔离入库并还原沙盒）」端到端交互需在宿主机打开最新根目录 `AgentBox.exe` 实机验收。

### Notes
- 改动文件清单：
  - `src/sandboxie.rs`: 新增无污染 Codex 档案库登录会话管理与还原逻辑及回归单测
  - `src/ui.rs`: 重构为 4 标签页（「工作台」「账号与认证」「沙盒与规则」「工具与系统」）、工作台去冗并接入一键自动入库登录流
  - `AgentBox.exe`: 已更新至根目录最新 Release 构建产物
  - `docs/ARCHITECTURE_AND_GUIDE.md` & `progress.md`: 同步新架构与变更日志
- 回滚方式：`git checkout -- src/sandboxie.rs src/ui.rs docs/ARCHITECTURE_AND_GUIDE.md progress.md`

## 2026-12-15 - Task: P0-01 自动登录独占

### What was done
- 限制候选沙盒并在启动前复核，隐藏占用沙盒的操作入口。

### Testing
- 工作副本使用 rustc --test 编译并运行 vault_codex_login，1 项通过。Cargo 查询 rustc 版本失败。

### Notes
- `src/sandboxie.rs` 筛选空闲沙盒，补充排除用例。
- `src/ui.rs` 标记占用并限制操作。
- `docs/ARCHITECTURE_AND_GUIDE.md` 同步使用说明。
- `progress.md` 追加本轮记录。
- `AgentBox-P0.patch` 包含上述源码和文档差异。原目录拒绝写入，尚未应用。
- 应用后可用 `git apply -R AgentBox-P0.patch` 整体回滚本轮代码和文档。

## 2026-12-15 - Task: P0-02 登录恢复与分阶段反馈

### What was done
- 在启动登录前写入恢复记录，分开反馈入库与还原。顶部提供接管、超时续等与还原重试。

### Testing
- 工作副本 rustc --test 定向 vault_codex_login 通过，包含持久化、备份缺失导致还原失败、恢复重试与清理。

### Notes
- `src/sandboxie.rs` 落盘并校验会话，返回分阶段结果。
- `src/ui.rs` 增加顶部恢复与等待操作。
- `docs/ARCHITECTURE_AND_GUIDE.md` 同步使用说明。
- `progress.md` 追加本轮记录。
- `AgentBox-P0.patch` 包含上述源码和文档差异。原目录拒绝写入，尚未应用。
- 应用后可用 `git apply -R AgentBox-P0.patch` 整体回滚本轮代码和文档。

## 2026-12-15 - Task: P0-03 绑定保存顺序

### What was done
- 后台用配置副本执行 Chrome 应用、Codex 切换与 GPT 重置。成功才保存，保存失败单独告警。

### Testing
- 工作副本 rustc --test 运行 binding_failure、test_chrome_profile_helpers、vault_codex_login 共 3 项通过。验证三类失败不改原绑定与磁盘配置。

### Notes
- `src/ui.rs` 合并后台应用与保存流程并验证失败路径。
- `src/sandboxie.rs` 传递绑定标记移除失败与状态未知错误。
- `docs/ARCHITECTURE_AND_GUIDE.md` 同步使用说明。
- `progress.md` 追加本轮记录。
- `AgentBox-P0.patch` 包含上述源码和文档差异。原目录拒绝写入，尚未应用。
- 应用后可用 `git apply -R AgentBox-P0.patch` 整体回滚本轮代码和文档。

## 2026-12-15 - Task: P0-04 区分配置读取、规则和重载

### What was done
- 读取失败与重载失败独立展示，重载失败跨刷新保留。凭据隔断失败显示弹窗。

### Testing
- 工作副本 rustc --test 运行 snapshot_reports_ini、test_b04、vault_codex_login 共 3 项通过。未操作真实 UAC 与 Sandboxie。

### Notes
- `src/sandboxie.rs` 保留 INI 错误与隔断失败标记并补读失败测试。
- `src/ui.rs` 分别展示异常与空名单。
- `src/main.rs` 管理操作重载失败返回退出码 2。
- `docs/ARCHITECTURE_AND_GUIDE.md` 同步使用说明。
- `progress.md` 追加本轮记录。
- `AgentBox-P0.patch` 包含上述源码和文档差异。原目录拒绝写入，尚未应用。
- 应用后可用 `git apply -R AgentBox-P0.patch` 整体回滚本轮代码和文档。

## 2026-12-15 - Task: P0-05 首次安装使用空名单

### What was done
- 全新安装和损坏重置显式保存空名单，已存在的旧配置保留一次迁移语义。

### Testing
- 工作副本 rustc --test 运行 only_existing_legacy、test_b01、test_v1_config 共 3 项通过。确认 UI 重置直接使用安全重置的返回值。

### Notes
- `src/ui.rs` 重置后提示手动纳管。
- `src/config.rs` 区分新安装、损坏重置和旧配置。
- `src/sandboxie.rs` 验证新旧配置迁移与持久化重置。
- `docs/ARCHITECTURE_AND_GUIDE.md` 同步使用说明。
- `progress.md` 追加本轮记录。
- `AgentBox-P0.patch` 包含上述源码和文档差异。原目录拒绝写入，尚未应用。
- 应用后可用 `git apply -R AgentBox-P0.patch` 整体回滚本轮代码和文档。

## 2026-12-15 - Task: P0-06 扩展同步回滚与部分结果

### What was done
- 逐目录还原失败副本，分别报告每个目标，注册仅限所选商店扩展。切源后剔除失效 ID，单目标失效时清空。

### Testing
- 工作副本 rustc --test 验证复制失败回滚、商店筛选、目标失效、联接点防护。完整套件 71 通过、1 失败。原始代码在 E 盘临时目录同样未通过 test_normalize_windows_dir_path_preserves_drive_root，未更改该用例。直接 clippy-driver 检查普通与测试目标无输出。Cargo 子进程及原目录写权限受限，尚未完成指定 Cargo 验证。补丁通过 git apply --check --whitespace=error，副本正向应用与反向回滚均逐字节核对通过。

### Notes
- `src/sandboxie.rs` 按目标汇总与还原，限制注册范围，补充失败测试。
- `src/ui.rs` 约束选择、更新提示并展示部分结果。
- `docs/ARCHITECTURE_AND_GUIDE.md` 同步使用说明。
- `progress.md` 追加本轮记录。
- `AgentBox-P0.patch` 包含上述源码和文档差异。原目录拒绝写入，尚未应用。
- 应用后可用 `git apply -R AgentBox-P0.patch` 整体回滚本轮代码和文档。

## 2026-12-15 - Task: 第一阶段 P0-01 ~ P0-06 补丁落地、边界加固、Cargo 全量验证与根目录部署

### What was done
- 完整审查并应用 Codex（`gpt-6.3-astra`，`high` 思考度）产出的 `P0-01 ~ P0-06` 补丁至仓库源码与架构文档，并移除根目录临时补丁文件。
- 补充 4 项审查发现的边界加固：为损坏/失效的登录恢复记录增加 `clear_invalid_pending_login` 与顶部「清理无效记录」操作，避免永久锁死登录入口；点击「重新接管检测」时重置 10 分钟超时计时起点；还原清理时幂等忽略已缺失的恢复记录文件；在启动、唤起、重置及提权操作处理器补充 `login_occupies` 纵深防护。
- 编译 Release 产物并按占用重命名规则部署至根目录 `AgentBox.exe`（旧占用进程文件重命名为 `AgentBox.old.20261215-234459.exe`，SHA-256 校验一致）。

### Testing
- `cargo test`：72 passed, 0 failed（含 5 项 P0 回归测试、损坏恢复记录清理断言与既有全部 67 项测试）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：0 errors, 0 warnings。
- `cargo build --release --target-dir target\release_stage`：编译通过（0 errors, 0 warnings），根目录 `AgentBox.exe` SHA-256 = `4235CC9222C446B2DED8B02B543716A69CD026962E3D370DB864EA1E372C00F6`（5,192,704 bytes）。
- 宿主机 GUI 实时交互与 UAC 提权重载（退出码 2 链路）受当前沙盒运行环境限制，尚未在宿主机窗口实测，待用户在宿主机关闭旧窗口后启动新 `AgentBox.exe` 验证。

### Notes
- 改动文件清单：
  - `src/config.rs`: 首次安装与损坏配置安全重置均写入空托管白名单 `Some(vec![])`，保留旧版无字段配置的迁移兼容。
  - `src/main.rs`: 提权工作进程区分重载失败退出码 `2`（与成功 `0`、失败 `1` 分离）。
  - `src/sandboxie.rs`: 实现 P0-01/P0-02/P0-04/P0-06 核心逻辑与回归测试，新增 `clear_invalid_pending_login` 与还原清理幂等处理。
  - `src/ui.rs`: 实现 P0-01~P0-06 界面状态机、顶部三态告警与登录恢复条（含「清理无效记录」）、身份先应用后落盘以及 `login_occupies` 纵深防护。
  - `docs/ARCHITECTURE_AND_GUIDE.md`: 同步 6 项 P0 行为与安全边界说明，收紧过强文案承诺。
  - `progress.md`: 追加本轮最终落地与验证记录。
- 回滚方式：可通过 `git checkout -- src/config.rs src/main.rs src/sandboxie.rs src/ui.rs docs/ARCHITECTURE_AND_GUIDE.md` 还原源码与文档（或反向应用已归档补丁），并将 `AgentBox.old.20261215-234459.exe` 恢复为 `AgentBox.exe`。

## 2026-12-16 - Task: 解决多开沙箱使用不同 Codex 认证时的并发隔离与冲突防护

### What was done
- 按用户确认的隔离策略，将 `.codex\sessions`、`.codex\archived_sessions`、`.codex\memories`、`.codex\history.jsonl` 从共享直通（`OpenFilePath`）迁移为每沙箱独立隔离（`WriteFilePath`），彻底消除双沙箱与孤立索引/写锁的脑裂及 `memories/.git` 并发锁冲突；保留 `AGENTS.md`、`config.toml`、`skills`、`rules`、`plugins`、`.agents` 共享。
- 补齐实际 `.codex` 目录中漏隔离的运行态文件到 `WriteFilePath`：`*.sqlite*`（覆盖 `memories_1.sqlite*` 及未来新增 SQLite 库）、`.sqlite-maintenance.lock`、`slash_command_usage.lock`、`auth.json.*`、`.agentbox_codex_profile`、`tui-thread-reference-capabilities`、`node_repl`、`.sandbox`、`dictation-history`、`transcription-history.jsonl`、`chrome-native-hosts-v2.json`、`version.json`，并同步升级 `check_gpt_auth_isolation_error` Fail-Closed 校验。
- 将 `clear_openai_wincred` 隔断触发扩展到所有启用 Codex 预设的沙箱启动目标（含 Antigravity / IDE / Claude 等间接调用 `codex` 场景），确保不透读宿主机 Windows 凭据管理器。
- 新增跨端最新 OAuth Token 自动回写（向其他目标分配某 Codex 档案前先同步已有活跃端刷新后的 `last_refresh`）与并发同档案 / `@host` 互踢提醒（快照告警、分配提示与启动前告警）。
- 编译 Release 产物并部署至根目录 `AgentBox.exe`（旧占用文件重命名为 `AgentBox.old.20261216-110819.exe`）。

### Testing
- `cargo test`：73 passed, 0 failed（含新增回归测试 `test_multi_sandbox_codex_wincred_and_cross_target_writeback_and_conflict_warnings` 以及更新后的 Codex 预设与 Fail-Closed 校验测试）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：0 errors, 0 warnings。
- `cargo build --release --target-dir target\release_stage`：编译通过（0 errors, 0 warnings），根目录 `AgentBox.exe` SHA-256 = `602D5A81D76126ED9A21F478867DAF43D45485FB87D2A945FA2A1D5ACCBD3DD4`（5,209,600 bytes）。
- 宿主机点击「一键同步托管配置」更新 `Sandboxie.ini` 并双开两个不同 Codex 账号沙箱实测受当前沙盒环境限制，待用户在宿主机启动新 `AgentBox.exe` 后实测验证。

### Notes
- 改动文件清单：
  - `src/agents.rs`: 调整 Codex 预设共享与隔离路径清单（隔离会话/记忆/历史、全部 `*.sqlite*` 与漏隔离锁/标记文件，保留 `config.toml` 共享）。
  - `src/sandboxie.rs`: 升级 `check_gpt_auth_isolation_error` 与冲突规则检测；新增 `should_clear_openai_wincred_on_launch`、`sync_back_freshest_codex_profile_across_targets`、`find_codex_profile_shared_peers` 与 OAuth 互踢告警；补充多沙箱回归测试。
  - `docs/ARCHITECTURE_AND_GUIDE.md`: 同步更新第 2.7 节 Codex 多开隔离路径、WinCred 触发边界与 OAuth 并发提示说明。
  - `progress.md`: 追加本轮变更与验证记录。
- 回滚方式：执行 `git checkout -- src/agents.rs src/sandboxie.rs docs/ARCHITECTURE_AND_GUIDE.md` 还原源码与文档，并将 `AgentBox.old.20261216-110819.exe` 恢复为 `AgentBox.exe`。

## 2026-12-16 - Task: 提交前全量五维代码审查与阻断/重要缺陷修复

### What was done
- 对 `src/agents.rs`、`src/config.rs`、`src/main.rs`、`src/sandboxie.rs`、`src/ui.rs`、`src/winapi.rs` 及文档完成五维代码审查，并全部修复查出的 8 项 Blocking 缺陷与多项重要缺陷：
  - **WinAPI / 入口安全**：加固 `is_trusted_elevated_sandboxie_dir`（拒绝相对/穿越路径、重解析点 Fail-Closed、仅限系统盘 `Program Files` 兜底、补齐 `parse_service_image_exe_path` 的 `%ProgramFiles%` 与引号 `\??\` 解析）；为 `antigravity://` 协议屏蔽命令补齐 `--` 并在 CLI 解析遇到协议拦截动作后立即中止解析；`open_http_url_via_shell` 补充 `SEE_MASK_NOASYNC` 与内部 scheme 校验；`read_chrome_external_extension_ids` 扩至 256 宽字符并处理 `ERROR_MORE_DATA`；`apply-chrome-profile-in-box` 对损坏配置一律 Fail-Closed；改用 `args_os()` 并拦截沙盒内非预期参数落入 GUI；记录 `CredEnumerateW` 非 `ERROR_NOT_FOUND` 错误。
  - **核心沙箱引擎**：拆分 OpenAI WinCred 与登录态文件墓碑双标记，彻底修复先启非 GPT 目标或复用空登录沙盒时跳过文件隔断的问题；收紧 `check_live_auth_newer_than_vault` 仅在双侧均解析出同一非空身份时回写；修复 GPT 隔离预检的部分通配符、`OpenFilePath =` 空格、`OpenPipePath=` 与逗号/`..` 注入绕过；宿主机切换档案时对未入库或身份不一致的宿主机账号执行自动备份；登录还原前先终止残留进程、缺失 Chrome 时不死锁并调整清理顺序避免悬挂记录；修复 `prepare_box_with_guard` 短路 `||`、`apply_relay_proxy_with_guard` 错误吞没、`spawn_in_box_chrome_profile_apply` 显式透传 `profile_dir` 与 `--clear-profile`；Chrome 扩展同步实现唯一备份目录、单扩展 IndexedDB 成对目录整体回滚及按时间戳格式过滤轮转。
  - **UI 状态机与防绕过**：提权返回 `require_config_reload` 时递增 `config_epoch` 并阻止 `RefreshAborted` 过早解锁；`sync-all` 与顶部同步按钮全面纳入 `pending_vault_codex_login` 独占锁；为 `mutate_and_save_cfg`、`ConfirmResetCorruptConfig` 与自动迁移补齐 `in_sandbox` 防护；管理员启动 `SandMan.exe` 前执行受信任目录校验；为 `LoginState::RestoreFailed` 增加「强制清理恢复记录」出口；轮询自动入库绑定 `(runner_box, started_at)` 会话键；修复工作台身份下拉框保存后回弹、强类型化 `CodexImportSource`、补齐删除/切宿主机前 `load_error` 拦截、保留损坏备份路径以及为长弹窗添加滚动区。
  - **配置与文档**：收紧 `is_web_store` 前缀校验与 `default_locale` 字符集校验，同步更新 `README.md` 与本记录。

### Testing
- `cargo test`：79 passed, 0 failed（覆盖新增的 `winapi::tests` 4 项、`main` 2 项、`sandboxie` 审查加固回归测试与 `ui` 状态守卫断言）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：0 errors, 0 warnings。
- `cargo build --release --target-dir target\release_stage`：编译通过（0 errors, 0 warnings），根目录 `AgentBox.exe` SHA-256 = `AB09DCA287549B26469B93A077EE8F73F7E0E6C25B2C0E9DB27559610A4D4300`（5,240,320 bytes）。
- 宿主机 UAC 提权、真实 Sandboxie RegHive/WinCred 写入及 GUI 窗口实机交互受当前沙盒环境限制，待用户在宿主机运行新 `AgentBox.exe` 后实测验证。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 提权受信任目录、协议 `--`、`SEE_MASK_NOASYNC`、注册表枚举、WinCred 枚举报错与单元测试。
  - `src/main.rs`: `args_os()` 安全解析、`--clear-profile`、损坏配置 Fail-Closed、协议动作早停、沙盒非预期参数拦截与单测。
  - `src/config.rs`: `is_web_store` 严格前缀校验与 `default_locale` 路径遍历防护。
  - `src/sandboxie.rs`: 双墓碑拆分、Vault 回写严格身份匹配、GPT 预检通配符/规则加固、宿主机自动备份、登录还原终止进程与清理顺序、Chrome 扩展成对回滚与回归单测。
  - `src/ui.rs`: `config_epoch`/重载竞态修复、`sync-all` 与提取入库锁覆盖、`in_sandbox` 与管理员 `SandMan.exe` 防护、恢复失败出口、会话键轮询防竞态与单测。
  - `README.md`: 同步 Codex 最新隔离与共享路径表。
  - `progress.md`: 追加本轮审查修复与验证记录。
- 回滚方式：可通过 `git revert <commit_sha>` 安全回退本地提交（本轮仅本地提交，未执行 `git push`）。


## 2026-12-16 - Task: 彻底移除代理功能并按 Less-is-More 重构三标签页极简 UI（分支 `refactor/no-proxy-less-is-more-ui`）

### What was done
- **Codex（`gpt-6.3-astra`，`high` 思考度）架构设计与分阶段落地**：
  - **阶段 1（设计）**：由 Codex 以只读模式产出完整架构设计，确认零代理清理边界、`AGENTBOX_REG_KEY` 保留、位掩码兼容及 4 → 3 标签页 Less-is-More 交互规范。
  - **阶段 2A（彻底去除全部代理与中继逻辑，提交 `68dc0d6`）**：
    - `src/config.rs`：删除 `enable_local_relay` / `local_relay_port` 及默认函数，依赖 `serde` 默认忽略未知字段实现旧 `config.json` 无损加载与保存自动清理；
    - `src/winapi.rs`、`src/sandboxie.rs`、`src/main.rs`：删除宿主机 WinINET 代理探测、中继 TCP 探活、RegHive `ProxyEnable`/`ProxyServer`/`ManagedRelayActive` 读写、`--apply-relay-proxy` / `apply-relay-proxy-in-box` CLI 入口，以及 GUI/CLI/`codex login` 全部代理环境变量与参数注入；保留 `AGENTBOX_REG_KEY = r"Software\AgentBox"` 供 `BoundChromeExe`/`BoundChromeProfile` 使用，并保持 `PREPARE_BIT_CHROME_FAILED = 1 << 1` / `PREPARE_BIT_WINCRED_FAILED = 1 << 2` 位值不变；新增 5 项零代理回归与旧配置兼容单元测试（`+118 / -790` 行）。
  - **阶段 2B（Less-is-More 三标签页 UI 重构）**：
    - `src/ui.rs`：将原 4 标签页收敛为 **「工作台 / 账号 / 管理」** 3 标签页（净减 **906 行**）：
      - **工作台**：左侧 236px 沙盒列表 + 右侧当前沙盒操作面板（状态、`更多 ▾` 次级菜单、Chrome/Codex 身份绑定及仅变更时启用的 `应用` 按钮、GUI/CLI 启动行；被登录占用时完整锁定）；
      - **账号**：合并 4 种账号添加入口为单一 `+ 添加账号` **内联面板**（`AddAccountMode { Login, Host, File, Box }`，非弹窗以保证 1.5s 后台登录轮询持续运行），移除冗余 Google×Codex 组合矩阵，默认折叠 `Chrome Profiles` 与 `Chrome 扩展同步`；
      - **管理**：合并沙盒新建/纳管/编辑、单行 `Agent 预设`（可展开编辑路径）、行内 `[移除]` 的共享/冲突目录（发现不安全目录自动展开），以及默认折叠的 `运行选项` / `基础路径` / `宿主机协议辅助` 与底部 `打开 Sandboxie` 按钮；
      - 完整保留全部 P0-01 ~ P0-06 安全与状态机不变量，新增 8 项 UI 回归测试（含 `960×650` 与 `1140×760` 双窗口无头 `egui` 布局无重叠校验）。
  - **阶段 3（全量审查与文案一致性收口）**：同步更新 `src/main.rs` 与 `src/sandboxie.rs` 中指向旧页签/旧按钮（「适配 Agent 预设」「沙盒与规则」「工具与系统」「一键同步托管配置」）的全部用户提示文案，使其与新 UI（「管理」「同步配置」）100% 一致。
- **文档、记忆与发布产物**：同步更新 `README.md`、`docs/ARCHITECTURE_AND_GUIDE.md`、`.agents/memory/notes/2026-12-16-no-proxy-less-is-more-ui.md`、`.agents/memory/INDEX.md`，并重新编译部署根目录 `AgentBox.exe`。

### Testing
- `cargo test`：**88 passed; 0 failed**（0.98s；涵盖 5 项零代理/旧配置兼容测试与 10 项 UI 状态机/双窗口无头布局回归测试）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**0 errors; 0 warnings**。
- 静态残留扫描（`src/*.rs`）：生产代码代理相关符号与旧页签文案均为 **0 命中**（仅保留 5 行单元测试验证旧 `config.json` 字段兼容性）。
- `git diff --check`：**0 异常**。
- `cargo build --release --target-dir target\release_stage`：**0 errors; 0 warnings**（32.33s）；部署至根目录 `AgentBox.exe`（`5,181,952` bytes），SHA-256 = `F277A91FB91584204EEB6BF554F0E80F4440314A4CEE1C91A17A03CCFA11F7EC`（与构建源逐字节校验一致）。
- **验证缺口说明**：当前会话运行在 Sandboxie 沙盒环境中，未在宿主机真实桌面环境实测 GUI 视觉渲染、UAC 提权同步 `Sandboxie.ini`、实机 `codex login` 浏览器回调与跨沙盒交互，需用户在宿主机双击根目录新 `AgentBox.exe` 按验收清单复核。

### Notes
- 改动文件清单：
  - `src/config.rs`：移除本地中继配置字段，保持旧 `config.json` 兼容。
  - `src/winapi.rs`：移除 WinINET 代理读取与写入逻辑，保留 `AGENTBOX_REG_KEY` 供 Chrome 绑定使用。
  - `src/sandboxie.rs`：移除中继探测/代理注入逻辑、新增 5 项零代理与兼容性单测，并同步 9 处用户提示文案为新页签/按钮名。
  - `src/main.rs`：移除代理相关 CLI 子命令与参数，并同步 1 处影子迁移弹窗按钮文案。
  - `src/ui.rs`：按 Less-is-More 重构为「工作台 / 账号 / 管理」3 标签页极简界面并新增 8 项 UI 回归测试（净减 906 行）。
  - `README.md` & `docs/ARCHITECTURE_AND_GUIDE.md`：更新零代理边界、3 标签页界面说明与宿主机验收清单。
  - `.agents/memory/notes/2026-12-16-no-proxy-less-is-more-ui.md` & `.agents/memory/INDEX.md`：记录零代理边界与 Less-is-More UI 架构约定。
  - `progress.md`：追加本轮重构、审查与部署验证记录。
- 回滚方式：当前所有改动均在独立本地分支 `refactor/no-proxy-less-is-more-ui`（未推送远端、未合并 `main`），可随时 `git checkout main` 切回原主线，或 `git revert` 对应提交。

## 2026-12-16 - Task: 工作台直达「结束沙盒」按钮与三标签页现代暗色组件美化（分支 `refactor/no-proxy-less-is-more-ui`）

### What was done
- 由 Codex（`gpt-6.3-astra`，`high` 思考度）按现代暗色 Slate 设计规范落地并经逐行审查应用：
  - **工作台直达「结束沙盒」按钮**：将「结束沙盒」（`BtnVariant::DangerSubtle`）置于工作台标题栏右侧「更多 ▾」旁，与状态徽章（`运行中 · N` / `已停止` / `待同步` / `状态未知`）同排左截断对齐；仅在运行中、状态已知、宿主机且配置未锁定时启用，其余状态保持原位灰显并给出明确悬停原因；`login_occupies` 期间同时隐藏「结束沙盒」与「更多 ▾」以守住 P0-01 恢复锁；移除「更多 ▾」中重复的「关闭沙盒进程」条目。
  - **全局 `egui 0.31` 样式重写与统一组件体系**：
    - `setup_dark_style` 全面配置中文排版阶梯（`Heading 17.5 / Body 13.5 / Button 13.0 / Small 11.5 / Monospace 12.5`）、统一 `30px` 控件高度与内边距、`7px`/`8px`/`12px` 圆角、零抖动悬停（`expansion = 0.0`）、柔和阴影与细滚动条；
    - 建立 7 语义变体 `BtnVariant`（`Primary` / `Secondary` / `Ghost` / `Teal` / `Warning` / `Danger` / `DangerSubtle`），通过 `ui.scope` 提供真实悬停/按下过渡、指针光标与窄窗自动按实际宽度换行，清除全部裸 `ui.button` / `ui.small_button`；
    - 顶栏与「+ 添加账号」升级为分段胶囊切换器（`segments`），左侧沙盒列表支持悬停高亮与选中左色条，输入框与下拉框统一 `30px` 对齐基线，所有次级折叠区统一封装为 `collapsible_card`，列表行封装为 `row_frame`，告警横幅升级为柔和深色底 + 1px 描边；顺手补齐冲突目录的不安全路径自动展开与清理参数传递。

### Testing
- `cargo test`：**90 passed; 0 failed**（1.03s；含 10 项 UI 回归测试，新增 `stop_button_respects_process_state_and_ownership` 与 `account_and_management_controls_fit_both_window_sizes`，覆盖 `960×650` 与 `1140×760` 全三页防重叠/防裁切检查）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**0 errors; 0 warnings**。
- 裸按钮与零代理扫描：`src/ui.rs` 0 处裸 `ui.button`/`ui.small_button`，生产代码 0 代理符号残留；`git diff --check` 0 异常。
- `cargo build --release --target-dir target\release_stage`：**0 errors; 0 warnings**（32.30s）；部署至根目录 `AgentBox.exe`（`5,208,064` bytes），SHA-256 = `A889028C5E3291BAC583BB397038E5552EEECDFA6D9C05EDB1A904BF428675B8`（与构建源逐字节一致）。
- **验证缺口说明**：当前会话位于 Sandboxie 沙盒内，实际桌面视觉观感、鼠标悬停/下拉动画与点击「结束沙盒」终止真实沙盒进程需用户在宿主机双击根目录新 `AgentBox.exe` 实机复核。

### Notes
- 改动文件清单：
  - `src/ui.rs`：新增工作台直达「结束沙盒」按钮、现代暗色 Slate 样式体系与统一按钮/分段/卡片/下拉组件，并扩展 2 项 UI 回归测试。
  - `docs/ARCHITECTURE_AND_GUIDE.md`：同步工作台「结束沙盒」按钮说明与宿主机验收清单。
  - `progress.md`：记录本轮美化与验证部署结果。
- 回滚方式：可通过 `git revert <commit_sha>` 回退至提交 `00a6d33`（未推送远端、未合并 `main`）。

## 2026-12-17 - Task: 沙盒全盘直通宿主机目录与原生用户令牌（分支 `feature/sandbox-full-host-access`）

### What was done
- 从 `main` (`2cd1713`) 在独立工作区 `E:\Projects\AgentBox-full-host-access` 检出新分支 `feature/sandbox-full-host-access`（保护原工作区 `feature/agent-updater` 未提交改动不受影响）。
- 实现默认开启、可无损双向切换的「沙盒全盘直通宿主机目录（开发无阻）」能力（`fullHostAccess: true`）：
  - 向托管沙盒写入全盘 `OpenPipePath=A:\`..`Z:\`（*Open for All*，覆盖宿主机程序与沙盒内新编译/安装的二进制，且不放通 `\Device\NamedPipe\*`）及 `OpenPipePath=\Device\Mup\*`（放通 WSL `\\wsl.localhost\...` 与 UNC 网络路径）。
  - 写入 `DontOpenForBoxed=n`、`BlockNetworkFiles=n`（同步自动清理冲突的 `BlockNetworkFiles=y` / `DontOpenForBoxed=y` / `OriginalToken=n`）及免费版 Sandboxie-Plus 支持的 `OriginalToken=y`（保留宿主机原生用户令牌，消除 `mklink`/junction 与开发工具链受限令牌阻拦）。
  - 强化高优先级多账号与跨盒隔离护栏：新增 OS Web Vault（`%LocalAppData%\Microsoft\Vault` / `%AppData%\Microsoft\Vault`）与 Antigravity 更新器（`%LocalAppData%\antigravity-updater`）`WriteFilePath` 隔离；开启全盘直通时自动生成跨沙盒根目录 `ClosedFilePath=<sandboxRootDir>\*`（同步覆盖 `[GlobalSettings] FileRootPath` 并拦截危险根路径）以及 `ReadFilePath=<sandboxieDir>\Sandboxie.ini`；关闭开关并同步可无损清理全部全盘规则并回退至 `projectDirs` 白名单模式。
  - 精化 GPT/Codex Fail-Closed 预检 `check_gpt_auth_isolation_error`：在核验 12 项核心 GPT `WriteFilePath` 与无 `OpenCredentials` 后，仅放行直接位于 `[box_name]` 上、无进程前缀的裸盘符根路径 `OpenPipePath=X:\`，对其余通配/进程作用域/继承开放/目录重叠规则一律继续拦截。
- 在「管理 → 运行选项」新增「沙盒全盘直通宿主机目录（开发无阻）」开关与「共享目录」标题直通状态标识，并同步更新 `config.example.json`、`README.md`、`docs/ARCHITECTURE_AND_GUIDE.md` 与项目共同记忆。

### Testing
- `cargo test`：**94 passed; 0 failed**（1.03s；含新增 3 项沙盒规则/切换对称性/GPT 预检/跨盒根保护单测与 1 项 UI 开关回归测试）。
- `cargo clippy --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**0 errors; 0 warnings**（3.58s）。
- `git diff --check`：**0 异常**。
- `cargo build --release`：**0 errors; 0 warnings**（52.55s）；已复制产物至工作区根目录 `E:\Projects\AgentBox-full-host-access\AgentBox.exe`（`5,229,056` bytes，SHA-256 = `4EEA47C09FD30111D8674D2BBF8F11B6916E52F4A6F098465352E77F93AF2226`）。
- **验证缺口说明**：当前未直接修改宿主机真实 `Sandboxie.ini` 或在宿主机实机重载 Sandboxie-Plus 驱动，需用户在宿主机运行新构建的 `AgentBox.exe` 点击「同步配置」并按 `docs/ARCHITECTURE_AND_GUIDE.md` 宿主机验收清单实测跨盘读写、`mklink`、跨盒阻断与多账号隔离效果。

### Notes
- 改动文件清单：
  - `src/config.rs`：新增 `full_host_access`（`fullHostAccess`，默认 `true`）配置项并兼容旧配置。
  - `src/agents.rs`：在 `antigravity` 预设 `isolated_raw_paths` 中补充 `%LocalAppData%\antigravity-updater`。
  - `src/sandboxie.rs`：新增全盘 `OpenPipePath`、原生令牌与网络策略规则生成/冲突清理/对称回退、跨盒根目录 `ClosedFilePath`、`Sandboxie.ini` `ReadFilePath`、OS Vault `WriteFilePath`、精化 GPT Fail-Closed 预检及 3 项单元测试。
  - `src/ui.rs`：在「管理 → 运行选项」增加全盘直通开关、在「共享目录」标题增加开启提示并补充 UI 回归测试。
  - `config.example.json`：补充 `"fullHostAccess": true` 示例字段。
  - `README.md` & `docs/ARCHITECTURE_AND_GUIDE.md`：更新全盘直通边界说明与宿主机验收清单。
  - `.agents/memory/notes/2026-12-17-sandbox-full-host-access.md` & `.agents/memory/INDEX.md`：沉淀全盘直通与多账号隔离共存的长期架构决策。
  - `progress.md`：追加本轮实施与验证记录。
- 回滚方式：所有改动均在本地独立分支 `feature/sandbox-full-host-access`（未推送远端、未合并 `main`），可随时通过 `git worktree remove E:\Projects\AgentBox-full-host-access` + `git branch -D feature/sandbox-full-host-access` 丢弃，或在 UI 关闭「沙盒全盘直通宿主机目录」开关后点击「同步配置」无损回退 `Sandboxie.ini`。

## 2026-12-17 - Task: 新增本机 AI Agent 程序更新中心（检查更新、下载校验、冲突进程确认与静默部署，分支 `feature/agent-updater`）

### What was done
- **与 Codex（`gpt-6.3-astra`，`high` 思考度）完成只读架构评审并分阶段落地**：
  - **Stage 1 + Stage 1.5（后端更新引擎、WinAPI、Config 与本机实测接口修正，提交 `1993e86`）**：
    - 零新增第三方 crate，仅在现有 `windows-sys 0.59` 补充 7 个本地缓存 Win32 特性（`WinHttp`、`Cryptography`、`WinTrust`、`Catalog`、`Sip`、`ToolHelp`、`Appx`），保持零代理配置边界；
    - 新增 `src/updater.rs` 及 `src/updater/{detect,source,transport,trust,engine,tests}.rs`，独立维护 9 个内置程序（Antigravity Agent / IDE / `agy` CLI、OpenAI Codex CLI & 桌面端、Claude Code CLI、Gemini CLI、Cursor IDE、Windsurf IDE）与 4 类结构化自定义来源（`npm` / `WinGet` / `GitHub Release` / `HTTPS 直链`）；
    - 按本机实测官方接口与签名修正 `ag_agent` YAML `files[0].url` 解析、`ag_ide` 仅 `win32-{arch}-user` + 空格 `%20` 编码 + `/stable/<ver>-` 真实版本提取、`product.json` `ideVersion`/`windsurfVersion` 优先读取、`agy.exe` `%LocalAppData%\agy\bin\agy.exe` 探测与 `Google LLC` 验签后 `--version` 查询、无签名本地主 exe 与无上游哈希 Cursor 机器级安装器放行、已校验缓存复用、内置域名兼容系统代理/TUN Fake-IP 与自定义直链公网 IP 反 SSRF 校验；
    - 实现 ToolHelp32 `(PID, 创建时间, 完整路径)` + 严格 Sandboxie `/listpids` 精确归属冲突关闭（先 `WM_CLOSE`、超时后二次确认强杀，绝不误杀共享 `node.exe` 或整箱终止）、缓存目录逐层重解析点与硬链接防护、NSIS 尾参 `/D=` / Inno `/NOCLOSEAPPLICATIONS /DIR=` / 串行 npm / WinGet Store / Portable 部署引擎，以及 `customUpdaterItems` 逐条容错持久化与内容指纹信任机制。
  - **Stage 2 + 代码审查收口（第四标签页「更新」UI 与双尺寸无头回归，提交 `a8cb118`）**：
    - 在 `src/ui.rs` 扩展顶栏为 **「工作台 / 账号 / 更新 / 管理」** 4 标签页，沿用现代暗色 Slate 组件体系（0 处裸 `ui.button`/`ui.small_button`）；
    - 接入独立更新状态机（独立事件通道、单调 `job_id`、取消令牌、`UpdateWorkerPanicGuard` 异常守卫），确保检查/下载期间不阻塞 1.5s 后台轮询与 Codex 登录轮询，冲突关闭/部署/`DeploymentUnknown` 期间与登录/配置写操作双向互锁；
    - 实现检查全部、一键更新全部（仅选已安装已信任 `Available` 项）、仅下载预缓存、内联自定义条目编辑器、禁用/损坏自定义条目隔离展示与移除、两阶段精确冲突确认弹窗、缓存打开/安全清理，以及部署后自动重探路径并提示「同步配置」；
    - 审查阶段修复 `RowCommand::Reveal` 调用 `explorer.exe /select,"<path>"` 参数拆分问题（改用 `safe_path` 校验 + `raw_arg` 单参数并补 `has_cache()` 守卫，避免意外拉起已下载 `.exe`）。
- **编译部署与文档同步**：编译 Release 产物部署至根目录 `AgentBox.exe`（旧占用文件已安全备份为 `AgentBox.old.20261217-023651.exe`），同步更新 `README.md`、`docs/ARCHITECTURE_AND_GUIDE.md`、`.agents/memory/notes/2026-12-17-agent-updater.md` 与 `.agents/memory/INDEX.md`。

### Testing
- `cargo test --offline`：**164 passed; 0 failed**（1.96s；涵盖原有 90 项 + Stage 1/1.5 新增 59 项离线单测 + Stage 2 新增 15 项双尺寸 `960×650`/`1140×760` 四标签页无头布局、真实指针点击、互锁与 panic 守卫测试）。
- `cargo clippy --offline --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**0 errors; 0 warnings**。
- 静态检查：`src/ui.rs` 0 处裸 `ui.button`/`ui.small_button`，`git diff --check` 0 异常（全仓仅 `src/updater/transport.rs` 为 WinHTTP 复用系统网络栈使用 `WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`，无任何代理配置或中继逻辑）。
- `cargo build --release --offline --target-dir target\release_stage`：**0 errors; 0 warnings**（45.84s）；已部署根目录 `AgentBox.exe`（`5,631,488` bytes），SHA-256 = `B3748761601F206E1CD8F41C1D58A05D715548249A277D5E2F7A4A028604CDCE`（与构建源逐字节校验一致）。
- **验证缺口说明**：当前会话位于 Sandboxie 沙盒内，自动化测试均为离线与无头验证；真实宿主机联网下载大文件、真实进程关闭、UAC 机器级静默覆盖安装、Store/WinGet 升级与 GUI 桌面渲染需关闭旧窗口后在宿主机双击根目录新 `AgentBox.exe` 按 `docs/ARCHITECTURE_AND_GUIDE.md` 第 3 节清单实机复核。

### Notes
- 改动文件清单：
  - `Cargo.toml`：在现有 `windows-sys 0.59` 补充 7 个本地缓存 Win32 特性，零新增第三方 crate。
  - `src/main.rs`：注册 `mod updater;`（未新增通用提权 CLI 入口）。
  - `src/config.rs`：新增逐条容错的 `customUpdaterItems`（含内容指纹信任与 `from_spec`）与 `managedInstallDirHistory` 字段，旧配置无损兼容。
  - `src/winapi.rs`：新增 ToolHelp32 全机进程快照、`(PID, 创建时间, 完整路径)` 复核与精准关闭、`GetFileVersionInfoW` PE 版本读取与 WinGet 注册表身份读取。
  - `src/sandboxie.rs`：新增严格 `/listpids` 完整性解析、`process_owners` 沙盒归属分类、`required_read_paths` 与旧托管安装目录规则清理。
  - `src/updater.rs` & `src/updater/{detect,source,transport,trust,engine,tests}.rs`：新增完整本机 AI Agent 更新后端引擎与 59 项离线单测。
  - `src/ui.rs`：新增第 4 标签页「更新」、独立状态机、双向互锁、内联自定义编辑器、两阶段冲突确认弹窗、`explorer.exe /select` 安全参数构造及 15 项双尺寸无头回归测试。
  - `README.md`、`docs/ARCHITECTURE_AND_GUIDE.md`、`.agents/memory/notes/2026-12-17-agent-updater.md`、`.agents/memory/INDEX.md`、`progress.md`：同步功能文档、宿主机验收清单、长期记忆与进度日志。
- 回滚方式：当前改动全部位于本地功能分支 `feature/agent-updater`（未合并 `main`、未推送远端），可执行 `git checkout main` 切回原主线，或按提交 `git revert`；根目录可执行文件可将 `AgentBox.old.20261217-023651.exe` 恢复为 `AgentBox.exe`。


## 2026-12-17 - Task: 将 `feature/agent-updater` 主功能（`21b7437`）合并至 `main` 并整合全盘直通能力

### What was done
- 按用户确认将 `feature/agent-updater` 至 `21b7437`（含更新器后端与第四标签页「更新」，不含 `0d47cbb`）通过 `--no-ff` 合并至 `main`（提交 `17cc841`），逐项无损解决与 `093b44c`（`feature/sandbox-full-host-access`）在 `src/sandboxie.rs`、`src/ui.rs`、`README.md`、`docs/ARCHITECTURE_AND_GUIDE.md`、`.agents/memory/INDEX.md`、`progress.md` 的 6 处叠加冲突，完整保留双特性；未推送远端、未删除任何分支。
- 基于合入后的 `main` 重新编译部署根目录 `AgentBox.exe`。

### Testing
- `cargo test --offline`：**168 passed; 0 failed**（1.95s；完整覆盖全盘直通与更新中心全部回归单测）。
- `cargo clippy --offline --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**0 errors; 0 warnings**。
- `cargo build --release --offline --target-dir target\release_stage`：**0 errors; 0 warnings**（38.95s）；根目录 `AgentBox.exe`（`5,653,504` bytes），SHA-256 = `4E558E24B29B038F081EE5391D7A36595C110AAC225BE2025F878751DD70EF4F`（逐字节一致）。

### Notes
- 改动文件清单：
  - `progress.md`：追加 `feature/agent-updater`（`21b7437`）合入 `main` 记录。
- 回滚方式：在 `main` 上执行 `git revert -m 1 17cc841` 可安全回退本次合并（原 `0d47cbb` 仍保留在 `feature/agent-updater` 分支未删除）。


## 2026-12-17 - Task: 本机程序更新多副本冲突根因诊断与官方路径安全清理（分支 `feature/updater-conflict-cleanup`）

### What was done
- **零配置污染实现根因诊断与官方标准路径判定**：
  - 在 `src/winapi.rs` 新增 `is_registered_uninstall_dir`（同时兼容 Inno `InstallLocation` 与 NSIS `UninstallString` 可执行文件父目录匹配，识别 Windows Uninstall 正式安装目录）。
  - 在 `src/updater/detect.rs` 新增 `ConflictDiagnosis`、`CopyDiagnosis`、`CopyRole`（`OfficialCanonical` / `RemovableDuplicate` / `ManualReview`）、`CleanupMethod` 与 `diagnose_conflict`：
    - `agy_cli`：对照官方文档标准路径 `%LocalAppData%\agy\bin\agy.exe` 与迁移前遗留路径 `%UserProfile%\.gemini\bin\agy.exe`，自动说明迁路径冲突根因并推荐保留官方副本、清理非官方旧副本（若非官方副本版本严格更新则自动降级为人工核对）。
    - `codex_cli` / `gemini_cli` / `claude_cli`：结合官方原生路径（`%UserProfile%\.local\bin\claude.exe`）与系统 `PATH` 生效顺序判定唯一生效副本与被遮蔽的冗余 npm / WinGet / 便携副本。
    - `ag_agent` / `ag_ide` / `cursor` / `windsurf` / `gpt_desktop`：结合 Windows Uninstall 注册表正式目录、官方默认用户目录与 Store MSIX（`OpenAI.Codex_2p2nqsd0c76g0`）定位主副本，原生多文件目录绝不推荐暴力删除。
- **Fail-Closed 非官方冗余副本清理引擎**：
  - 在 `src/updater/engine.rs` 与 `src/updater.rs` 新增 `clean_duplicate_copies`、`CleanOutcome` 与模块级 `DEPLOYMENT` 互斥锁（防止清理与部署并发冲突）：
    - 强制守卫：须在普通权限宿主机且配置正常下运行；清理前实时重探并校验待删路径均为当前冲突子集、绝不删除官方保留副本、至少保留 1 份有效副本、先检运行中冲突进程；
    - 便携单文件（如 `.gemini\bin\agy.exe`）：校验用户级与非系统宿主，逐层祖先无重解析点锁定，以 `share_mode(0)` + `FILE_FLAG_OPEN_REPARSE_POINT` + `nNumberOfLinks == 1`（拒硬链接）经 `FileDispositionInfo` 精确删除（仅在旧 `.gemini\bin` 完全为空时温和移除空目录）；
    - 冗余 `npm` / `WinGet` 副本：分别校验 `OpenJS/Node.js Foundation` 与 `Microsoft Corporation` 数字签名后调用官方 `npm uninstall --global --prefix` / `winget uninstall --exact --disable-interactivity`；原生多文件安装目录或系统级副本拒绝自动删除。
- **更新页极简交互与显式确认弹窗**：
  - 在 `src/ui.rs` 扩展 `UpdatePhase::Cleaning`（纳入 `is_config_locked()` 写锁）、`UpdateEvent::Cleaned`、`ModalState::ConfirmCleanDuplicateCopies` 及 `UpdateRow.diagnosis` 缓存（避免渲染帧重复枚举注册表，并修复后台刷新对冲突副本已探测版本号的保留）。
  - 冲突行显示 **「解决冲突」** 按钮（点击自动展开诊断卡片并补探缺失版本如 `agy --version`），卡片展示冲突原因、官方标准路径、各副本角色与 `PATH 生效` 标识、**「一键清理非官方旧副本」**、单副本 **「清理此副本…」** 及 **「打开目录」**；执行清理前必须经确认弹窗核对保留副本、待清理路径与清理方式。
- 同步更新 `docs/ARCHITECTURE_AND_GUIDE.md`、`.agents/memory/notes/2026-12-17-agent-updater.md` 与 `progress.md`，并重新编译部署根目录 `AgentBox.exe`。

### Testing
- `cargo test --offline`：**175 passed; 0 failed**（1.72s；新增 7 项回归单测，覆盖 `winapi` NSIS/Inno 注册表识别、`agy_cli` 官方路径与旧路径诊断及新版保护、`npm` 多 prefix 诊断、GUI 原生目录防删、便携精确删除与硬链接/Junction/共享宿主/系统级拦截、`clean_duplicate_copies` 全守卫与重探，以及 `960×650` & `1140×760` 双尺寸无头指针点击诊断卡片与确认弹窗测试）。
- `cargo clippy --offline --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**0 errors; 0 warnings**。
- `git diff --check`：**0 异常**；`src/ui.rs` 裸 `ui.button`/`ui.small_button` 扫描：**0 命中**。
- `cargo build --release --offline --target-dir target\release_stage`：**0 errors; 0 warnings**（40.16s）；已部署根目录 `AgentBox.exe`（`5,766,144` bytes），SHA-256 = `956088512F30909945C16039A18DC398AE6C96AC8CDC8F24A7C8B8F2C66C83F5`（逐字节一致；旧占用进程文件已备份为 `AgentBox.old.20261217-032032.exe`）。
- **验证缺口说明**：自动化测试未直接删除你宿主机真实的 `C:\Users\cc\.gemini\bin\agy.exe`，需你在宿主机重启新版根目录 `AgentBox.exe` → 进入「更新」页点击 `Antigravity CLI (agy)` 的「解决冲突」→「一键清理非官方旧副本」实机验收。

### Notes
- 改动文件清单：
  - `src/winapi.rs`：新增 `is_registered_uninstall_dir` 及单元测试。
  - `src/updater/detect.rs`：新增 `ConflictDiagnosis`、`CopyDiagnosis`、`CopyRole`、`CleanupMethod`、`diagnose_conflict` 及 3 项离线诊断单测。
  - `src/updater/engine.rs`：新增 `remove_exact_file`、`clean_copy`（便携精确删除 / 验签 npm 卸载 / 验签 WinGet 卸载 / 原生目录拒绝直删）及离线安全边界单测。
  - `src/updater.rs` & `src/updater/tests.rs`：导出诊断与清理 API，提升全局 `DEPLOYMENT` 互斥锁，新增 `clean_duplicate_copies` Fail-Closed 编排与单测。
  - `src/ui.rs`：新增 `UpdatePhase::Cleaning`、`ModalState::ConfirmCleanDuplicateCopies`、冲突行「解决冲突」按钮、根因诊断卡片、确认清理弹窗及双尺寸无头 UI 测试。
  - `docs/ARCHITECTURE_AND_GUIDE.md`、`.agents/memory/notes/2026-12-17-agent-updater.md`、`progress.md`：同步文档、长期架构决策与进度日志。
- 回滚方式：改动全部位于本地独立分支 `feature/updater-conflict-cleanup`（未合并 `main`、未推送远端），可随时 `git checkout main` 切回主线，并将 `AgentBox.old.20261217-032032.exe` 恢复为 `AgentBox.exe`。


## 2026-12-17 - Task: 修复全盘直通下沙盒反重力拉起宿主机登录态与绑定错乱（Codex 实施 + 审查收口，分支 `fix/antigravity-auth-isolation`）

### What was done
- **实时采证定位 4 项根因并由 Codex（`gpt-6.3-astra`，`high`）实施修复 + 主协调者代码审查收口**：
  1. **修复 Sandboxie PStore (`%SystemRoot%\SbiePst.dat*`) 被 `OpenPipePath=C:\` 绕过（致命根因）**：
     - 在 `src/sandboxie.rs` 将 `PSTORE_PATH = r"%SystemRoot%\SbiePst.dat*"` 加入全局必选 `CREDENTIAL_PATHS`（始终写入 `WriteFilePath`），确保开启全盘直通（`OpenPipePath=A:\..Z:\`）后 Sandboxie 自身的 WinCred/PStore 虚拟凭据存储仍严格重定向至各沙盒 `<box>\drive\C\Windows\SbiePst.dat`，恢复已有沙盒独立凭据并阻止 `CredReadW` / `CredEnumerateW` 读穿宿主机凭据管理器。
  2. **补齐 Antigravity 2.41+ Unified Session 隔离与老沙盒无损增量隔断**：
     - 在 `src/agents.rs` 的 `antigravity` 预设补充 `.gemini\antigravity-unified-session*` 隔离规则；
     - 在 `src/winapi.rs` 新增 `AntigravityIsolation::{Full, UnifiedOnly}`，补齐 `"gemini:antigravity-unified"`、`"gemini:antigravity-ide"` canonical 目标；在 `src/main.rs` 新增 `--isolate-ag-unified`；
     - 在 `src/sandboxie.rs` 新增 `antigravity_launch_isolation`：全新沙盒执行 `Full` 全量隔断，已有老沙盒（存在 `SbiePst.dat` / `app_storage.json` / 旧标记但尚无沙盒本地 `antigravity-unified-session`）仅执行 `UnifiedOnly` 增量隔断以阻断读穿宿主机 `gemini:antigravity-unified` 且绝不误删老盒原有 `gemini:antigravity`；启用 `antigravity` 预设后启动任意目标及 Codex 登录终端均统一执行保护；
     - 升级 `clean_sandbox_antigravity_auth_files` 与重置弹窗说明（`src/ui.rs`），清理 `app_storage.json` 登录字段、`credential-user-scope`、`.gemini\antigravity-unified-session*`、Gemini 登录文件及其临时副本与隔断标记，并在工作台对 AG 宿主机重号给出明确「同步配置 + 重置 AG 登录态」指引。
  3. **修复原子写入临时文件跨界重命名失败**：
     - 在 `src/agents.rs` 为 6 个内置预设的原子写隔离文件补齐 `*` 通配后缀（如 `agyhub_summaries_proto.pb*`、`antigravity_state.pbtxt*`、`installation_id*`、`models_cache.json*`、`ide_state.json*`、`.claude.json*` 等），并在 `stale_managed_rule_keys_with_ini` 自动淘汰旧精确文件名规则，同时保持共享目录不被误覆盖。
  4. **补齐 Antigravity / GPT 统一 Fail-Closed 预检与启动防泄漏收口（含代码审查修正）**：
     - 新增 `check_antigravity_auth_isolation_error`（并与 `check_gpt_auth_isolation_error` 共用 `check_auth_isolation_error`），除校验 `%SystemRoot%\SbiePst.dat*`、Credentials/Vault 与预设核心 `WriteFilePath` 外，同步拦截 `OpenCredentials`、`Template=OpenProtectedStorage`、`NoSecurityIsolation`、`OpenProtectedStorage`、冲突 `OpenIpcPath`（`\RPC Control\protected_storage`）与冲突 `OpenKeyPath`（`HKCU\Software\AgentBox` / `antigravity` / `http` / `https` / `ChromeHTML`）；
     - 审查修正 Codex 初版中对 Antigravity 过度无条件拦截 `fullHostAccess` 盘符根直通的回归问题：改为与 GPT 一致，仅在全部核心 `WriteFilePath`（含 `SbiePst.dat*` 与 `antigravity-unified-session*`）已完整同步到 `[box_name]` 且 `fullHostAccess=true` 时放行无进程前缀裸盘符根 `OpenPipePath=X:\`，其余未同步、继承、进程限定、通配 `C:\*` 与 `OpenFilePath=C:\` 一律保持 Fail-Closed 拦截；
     - `prepare_box_with_guard` / `spawn_in_box_prepare` 改为在凭据隔断失败或已绑定 Chrome Profile 写入失败时直接阻止拉起目标进程。
- 同步更新 `docs/ARCHITECTURE_AND_GUIDE.md`、`.agents/memory/notes/2026-12-17-sandbox-full-host-access.md` 与 `progress.md`，并编译部署根目录 `AgentBox.exe`。

### Testing
- `cargo test --offline`：**179 passed; 0 failed**（1.76s；新增 4 项回归测试，覆盖 `AntigravityIsolation::{Full, UnifiedOnly}`、`failed_isolation_or_bound_browser_prevents_launch`、`atomic_write_rules_upgrade_and_roll_back_without_touching_shared_files`、`antigravity_preflight_and_migration_are_independent_of_launch_target`，涵盖 `full_host_access=true` 同步后放行、缺失 `SbiePst.dat*` 拦截、不安全直通变体拦截及旧盒 `UnifiedOnly` 增量迁移）。
- `cargo clippy --offline --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**0 errors; 0 warnings**。
- `git diff --check`：**0 异常**；`src/ui.rs` 裸按钮扫描：**0 命中**。
- `cargo build --release --offline --target-dir target\release_stage`：**0 errors; 0 warnings**（39.56s）；已部署根目录 `AgentBox.exe`（`5,789,696` bytes），SHA-256 = `04D61DA89D41EBCCC277E35EE4132ADF027B101C93F00AA76F099E59CC84ADD7`（逐字节一致）。
- **验证缺口说明**：离线测试未直接修改宿主机真实 `Sandboxie.ini` 或重启运行中沙盒；需用户在宿主机双击新版根目录 `AgentBox.exe` → 点击右上角 **「同步配置」**（将 `WriteFilePath=%SystemRoot%\SbiePst.dat*` 与 `.gemini\antigravity-unified-session*` 写入 `Sandboxie.ini` 并重载）→ 结束并重开沙盒实机验收（已被宿主机邮箱污染的沙盒如 `kimberlycj354` 若仍显示宿主机账号，可在同步后点击「更多 → 重置 AG 登录态」再重新登录）。

### Notes
- 改动文件清单：
  - `src/agents.rs`：补充 `.gemini\antigravity-unified-session*` 及 6 预设原子写入通配规则。
  - `src/winapi.rs`：新增 `AntigravityIsolation::{Full, UnifiedOnly}`、补齐 `gemini:antigravity-unified` / `gemini:antigravity-ide` 及单测。
  - `src/main.rs`：新增 `--isolate-ag-unified` 预置参数与单测。
  - `src/sandboxie.rs`：新增 `%SystemRoot%\SbiePst.dat*` 必选隔离、`check_antigravity_auth_isolation_error` 与统一安全预检、`antigravity_launch_isolation` 增量隔断、Fail-Closed 启动拦截、重置清理升级、旧精确规则淘汰及回归测试。
  - `src/ui.rs`：同步重置 Antigravity 登录态确认弹窗文案。
  - `docs/ARCHITECTURE_AND_GUIDE.md`、`.agents/memory/notes/2026-12-17-sandbox-full-host-access.md`、`progress.md`：同步架构说明、长期记忆与进度日志。
- 回滚方式：改动全部位于本地独立分支 `fix/antigravity-auth-isolation`（基于 `feature/updater-conflict-cleanup`，未合并 `main`、未推送远端），可随时 `git checkout main` 或 `git revert` 回退。


## 2026-12-17 - Task: 将 `feature/updater-conflict-cleanup`（`26c9820`）与 `fix/antigravity-auth-isolation`（`b653531`）合并至 `main`

### What was done
- 按用户确认将 `fix/antigravity-auth-isolation`（包含其父提交 `26c9820` 多副本官方路径冲突诊断/安全清理，以及 `b653531` 全盘直通下 `SbiePst.dat*` 与 Antigravity Unified Session 隔离修复）通过 `--no-ff` 无冲突合并至 `main`（合并提交 `2011bdd`）。
- 未推送远端、未删除任何本地分支。

### Testing
- `cargo test --offline`（在 `main` 上）：**179 passed; 0 failed**（1.80s）。
- `cargo clippy --offline --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**0 errors; 0 warnings**。
- 源码树与 `b653531` 逐文件一致（`git diff b653531..HEAD` 为空）；根目录 `AgentBox.exe`（`5,789,696` bytes）SHA-256 = `04D61DA89D41EBCCC277E35EE4132ADF027B101C93F00AA76F099E59CC84ADD7`，与 Release 构建产物逐字节一致。

### Notes
- 改动文件清单：
  - `progress.md`：追加 `2011bdd` 合入 `main` 记录。
- 回滚方式：在 `main` 执行 `git revert -m 1 2011bdd` 可完整回退本次合并（原分支 `feature/updater-conflict-cleanup` 与 `fix/antigravity-auth-isolation` 均保留未删除）。


## 2026-12-17 - Task: 适配 npm 原生二进制包装包内部硬链接部署与校验展示（分支 `fix/updater-npm-hardlink`）

### What was done
- **定位根因**：`@anthropic-ai/claude-code`（v2.1.302+）等原生二进制 npm 包装包在 `postinstall`（`install.cjs`）中通过 `fs.linkSync` 将 `optionalDependencies` 下的平台二进制（`node_modules\@anthropic-ai\claude-code-win32-x64\claude.exe`）硬链接到 `bin\claude.exe`（`nNumberOfLinks = 2`），导致 `engine::deploy` 对本地目标文件调用单链接 `identity(&local)` 时触发 `拒绝硬链接` 误拦。
- **精准安全适配（零新增依赖）**：
  - 在 `src/updater/engine.rs` 新增 `file_info`、`hardlink_paths`（基于已有 `windows-sys 0.59` `FindFirstFileNameW` / `FindNextFileNameW` / `FindClose`）、`path_under_dir` 与 `verify_local_install_file`：
    - 缓存构件（`a.path`）、临时文件、精确删除路径及非 npm（`Portable` / `Native`）目标仍严格维持 `nNumberOfLinks == 1`；
    - 仅针对 `InstallKind::NpmGlobal { prefix, .. }` 的本地入口文件，在锁定文件句柄与 `bin` 父目录防重解析点后，枚举全部硬链接并前后双次复核 `BY_HANDLE_FILE_INFORMATION`（防 TOCTOU）；仅当全部硬链接均严格位于 `<prefix>\node_modules\` 之下（兼容嵌套与提升的 `optionalDependencies`）方予放行，任何逃逸出 `node_modules` 的外部硬链接一律拒绝；
    - 为 `Method::Npm` 的 `node.exe npm-cli.js install` 调用补充 `CREATE_NO_WINDOW`，避免部署时闪烁黑框。
  - 在 `src/ui.rs` 优化 npm 包详情校验文案：当构件为 `Method::Npm`（`.tgz`，走 SHA-512 SRI 校验、无 Windows Authenticode 签名）时显示 `校验  Verified · SHA-512 完整性校验（npm 包）`，替代易产生误解的 `签名发布者  未知`。
- 同步更新 `docs/ARCHITECTURE_AND_GUIDE.md`、`.agents/memory/notes/2026-12-17-agent-updater.md` 与 `progress.md`，并重新编译部署根目录 `AgentBox.exe`。

### Testing
- `cargo test --offline`：**180 passed; 0 failed**（1.89s；新增真实 NTFS 硬链接离线测试 `npm_intra_node_modules_hardlink_is_allowed_while_external_and_portable_hardlinks_are_blocked`，完整验证嵌套硬链接放行、提升硬链接放行、逃逸 `node_modules` 外部硬链接拒绝与 `Portable` 硬链接拒绝）。
- `cargo clippy --offline --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**0 errors; 0 warnings**。
- `git diff --check`：**0 异常**；`src/ui.rs` 裸按钮扫描：**0 命中**。
- `cargo build --release --offline --target-dir target\release_stage`：**0 errors; 0 warnings**（39.29s）；已部署根目录 `AgentBox.exe`（`5,798,400` bytes），SHA-256 = `349772363EAD0CF26851CF08AE442C3B38221EDD01C9312D1991B5F44E7B3200`（逐字节一致；原占用进程文件已备份为 `AgentBox.old.20261217-041036.exe`）。
- **验证缺口说明**：离线测试未在宿主机真实覆盖升级 `E:\Env\nodejs\node_modules\@anthropic-ai\claude-code`，需用户在宿主机关闭旧窗口后双击根目录新版 `AgentBox.exe` →「更新」页点击 `Claude Code (终端)` 的「更新」实机复核。

### Notes
- 改动文件清单：
  - `src/updater/engine.rs`：新增 `file_info`、`hardlink_paths`、`path_under_dir`、`verify_local_install_file`、`CREATE_NO_WINDOW` 及真实 NTFS 硬链接单测。
  - `src/ui.rs`：优化 npm 包 SHA-512 完整性校验展示文案。
  - `docs/ARCHITECTURE_AND_GUIDE.md`、`.agents/memory/notes/2026-12-17-agent-updater.md`、`progress.md`：同步文档、长期记忆与进度日志。
- 回滚方式：改动全部位于本地分支 `fix/updater-npm-hardlink`（未合并 `main`、未推送远端），可随时 `git checkout main` 切回主线，并将 `AgentBox.old.20261217-041036.exe` 恢复为 `AgentBox.exe`。


## 2026-12-17 - Task: 将 `fix/updater-npm-hardlink`（`8ddddb8`）合并至 `main`

### What was done
- 按用户确认将 `fix/updater-npm-hardlink`（`8ddddb8`，适配 npm 原生二进制包装包 `node_modules` 内部硬链接与 SHA-512 校验展示）通过 `--no-ff` 无冲突合并至 `main`（合并提交 `af09a78`）。
- 未推送远端、未删除任何本地分支。

### Testing
- `cargo test --offline`（在 `main` 上）：**180 passed; 0 failed**（1.92s）。
- `cargo clippy --offline --all-targets -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find`：**0 errors; 0 warnings**。
- 源码树与 `8ddddb8` 逐文件一致（`git diff 8ddddb8..HEAD` 为空）；根目录 `AgentBox.exe`（`5,798,400` bytes）SHA-256 = `349772363EAD0CF26851CF08AE442C3B38221EDD01C9312D1991B5F44E7B3200`，与 Release 构建产物逐字节一致。

### Notes
- 改动文件清单：
  - `progress.md`：追加 `af09a78` 合入 `main` 记录。
- 回滚方式：在 `main` 执行 `git revert -m 1 af09a78` 可完整回退本次合并（原分支 `fix/updater-npm-hardlink` 保留未删除）。

## 2026-12-17 - Task: 修复全盘直通下 Antigravity 欢迎页无法保存

### What was done
- 在 `codex/fix-antigravity-atomic-save` 上保留盘符直通和原有文件隔离，增加仅匹配 Antigravity 状态父目录的规则，让沙盒可以原子替换状态和摘要文件。
- 旧配置缺少规则时提示同步，关闭全盘直通或停用预设后同步清理规则。未替换主工作区程序，未合并或发布。

### Testing
- 回归测试先在旧代码上因缺少精确规则失败，修复后 `cargo test --offline --quiet` 通过 181 项。覆盖旧配置检测、同步、预检、共享子路径和开关回退。
- `cargo build --release --offline --locked --quiet` 通过。`cargo clippy --offline --locked --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings` 通过。相对 main 审查未发现阻断项。
- Sandboxie-Plus 1.19.1 单盒对照保留 C 盘直通。原配置下测试临时文件落盒后首次替换失败。仅加一条精确父目录规则后，状态和摘要测试文件首次创建、再次替换均成功且仅落盒，presence 与宿主机临时目录测试文件仍落宿主机。已清理测试标记。
- Antigravity 2.41.2 在该规则下重新启动，已完成引导的账号直接进入主界面，摘要更新，状态及摘要重命名错误均为 0。仍有 play.googleapis.com 解析报错。首次 Continue 在前次关闭 C 盘直通的对照中已通过，本轮未重置账号重复引导。未进行多账号同时登录测试。
- 实机临时修改的 Sandboxie.ini 已恢复、重载并与原备份逐字节核对，宿主机状态文件哈希未变。

### Notes
- `src/sandboxie.rs` 增加精确目录规则、启动检查、规则清理及回归测试。
- `docs/ARCHITECTURE_AND_GUIDE.md` 补充规则范围、升级同步与实机验收方法。
- `.agents/memory/notes/2026-12-17-sandbox-full-host-access.md` 追加文件通配与父目录匹配的区别。
- `.agents/memory/INDEX.md` 增加更正记录入口。
- `progress.md` 追加本轮验证与回滚记录。
- 回滚点为本地 main 的 `9ede05d`。仅需撤销本次提交时执行 `git revert <本次修复提交号>`。实机测试配置已回滚，无需另外恢复。

## 2026-12-17 - Task: 将 Antigravity 保存修复迁入 E:\Projects\AgentBox

### What was done
- 将修复分支 `codex/fix-antigravity-atomic-save` 的 `831b4ce` 无冲突合入本地 `main`，将该分支的 Release 程序迁至项目根目录。保留原配置、用户未提交的规范修改和原工作树。
- 仅迁移项目与程序，未同步外部沙盒配置、推送或发布。新版启用时需同步配置并重新启动相关沙盒。

### Testing
- 合并暂存树在追加本记录前与 `831b4ce` 完全一致。目标目录运行 `cargo test --offline --locked --quiet` 通过 181 项，`cargo build --release --locked --offline --quiet` 成功。
- 根目录程序和源工作树的 Release 产物逐字节一致，SHA-256 为 `25e58e588b9b86850fedcdcd4ffbe0fc22c8e802daa6cd080c52ca97ec795ada`。E 盘另行复编的产物哈希不同，保留在 target 下，未用于替换根目录程序。
- 核对旧程序备份与迁移前文件一致，AGENTS.md 和 config.json 的 SHA-256 均保持原值。

### Notes
- `src/sandboxie.rs` 合入精确父目录规则、启动检查、规则清理和回归测试。
- `docs/ARCHITECTURE_AND_GUIDE.md` 合入旧配置升级及验证说明。
- `.agents/memory/INDEX.md` 合入状态保存更正记录入口。
- `.agents/memory/notes/2026-12-17-sandbox-full-host-access.md` 合入父目录规则说明。
- `progress.md` 合入修复记录并追加本次迁移结果。
- `AgentBox.exe` 使用修复分支构建的程序，未纳入 Git。
- `AgentBox.old.20261217-133528.exe` 是原程序的本地备份，未纳入 Git。
- 源码回滚点为 `9ede05d`，可用 `git revert -m 1 <本次合并提交号>`。程序回滚时退出 AgentBox，在项目根目录执行 `cp -p AgentBox.old.20261217-133528.exe AgentBox.exe`。


## 2026-12-17 - Task: 与 Codex 协作完成全仓 5 维度 Code Review 并修复全部阻断与重要缺陷

### What was done
- 在独立分支 `fix/comprehensive-code-review`（基于 `main` 的 `e12d386`）与本地 Codex（`gpt-6.3-astra` / `high`）及 3 个专项审查视角完成全仓深度代码审查、方案对齐与全量修复，覆盖沙盒隔离边界、更新引擎与 WinAPI 安全、UI 状态机与并发一致三大模块：
  - **沙盒隔离与启动预检（`src/sandboxie.rs`、`src/agents.rs`、`src/main.rs`）**：
    - 统一 `check_preset_auth_isolation_error` 直接由 `BUILTIN_PRESETS` 派生隔离/必需路径，在 `launch_target_in_box` 与 `wake_target_in_box` 双路径对目标所属预设、Antigravity 与 Codex 均执行 Fail-Closed 预检；绑定 Codex 档案写入失败改为强制阻断启动；
    - 补全 `Sandboxie.ini` 重复段扫描、全非系统段 `FileRootPath` 跨沙盒 `ClosedFilePath` 保护（无法确认安全根目录时 Fail-Closed）、`ReadFilePath=<config.json>` 与 `ClosedFilePath=%LocalAppData%\AgentBox\updater_trust.json*`；
    - 强化 `expand_sandboxie_path_for_check` / `overlaps_isolated_path` / `normalize_openkey_path_for_check`：处理带完整路径的进程前缀、`\??\` 前缀、`|` 精确目录规则、`\Device\Harddisk*` 与未展开 `%VAR%`、`\Registry\User\` / `HKEY_USERS\` 与系统全部 URL ProgId，拒绝 `user_home` 中的 `|` 并统一尾部 `\` 规整；
    - 修复 `--isolate-ag-unified` 不降级已设定的 `Full` 模式、`prepare-box-in-box` / `apply-chrome-profile-in-box` 解码失败 Fail-Closed、提权入口 `is_in_sandbox()` 前置拦截、`antigravity_launch_isolation` 不再把孤立 `SbiePst.dat` 误判为旧盒、Gemini-CLI-only 重置支持、`restore_codex_login_runner_box` 在 `Start.exe` 缺失或进程 `Unknown` 时 Fail-Closed、Codex 凭据校验拒绝空/占位 JSON，以及子进程管道 4 MiB 捕获上限与退出后 2s 排空超时防句柄继承挂死。
  - **更新器信任边界、传输与清理引擎（`src/config.rs`、`src/winapi.rs`、`src/updater.rs`、`src/updater/{transport,source,detect,engine,tests}.rs`）**：
    - 将自定义更新源信任指纹从 `config.json` 迁出至宿主机独立文件 `%LocalAppData%\AgentBox\updater_trust.json`（含重解析点校验与原子替换，沙盒内 `ClosedFilePath` 阻断；`config.json` 中植入 `trustedFingerprint` 不再授予信任）；
    - 加固 WinHTTP 与下载：自定义直链 SSRF 固定公网 IP 改走 `WINHTTP_ACCESS_TYPE_NO_PROXY`、修复 IPv4/IPv6 非公网段判定（`192.0.0.0/24`、`192.88.99.0/24`、`192.168.0.0/16`、`3fff::/20`）、URL 仅对路径段拦截 `.`/`..`/`%2e`/`%2f`/`%5c` 保留签名查询串、精确限定 Anthropic Claude Code GCS 桶前缀、设置 1 GiB 体积上限与 10 分钟总超时、无摘要构件禁止复用磁盘缓存；
    - 修复便携更新 TOCTOU：改用独占句柄（`share_mode(0)`）+ `SetFileInformationByHandle(FileRenameInfo)` 原子覆盖；修正 `stage()` 先检查 `permitted()` 再下载、`winget` `0x8A150014` 与 `winget`/`msstore` 占位版本解析、`CREATE_NO_WINDOW`、大小写无关发布者与 GitHub 仓库前缀校验、`\\?\` 硬链接路径支持；
    - 全面加固 Win32 注册表/进程与多副本清理：统一扫描 HKCU / HKLM 64/32 位并支持 `REG_EXPAND_SZ` 与 UTF-16 完整性检查、修复 `GetFileVersionInfoSizeW` 有效 `lpdwHandle`、`extract_node_entry_script_from_argv` 正确跳过 Node 参数、`close_update_processes_batch` 统一关闭共享 5s 等待且不把 `ERROR_ACCESS_DENIED` 误判为已退出；`CleanPlan` 冻结副本快照强制用户作用域 + WinGet 包/版本绑定 + 缺失版本拒清 + 删后存在性复核。
  - **UI 状态机与并发一致性（`src/ui.rs`）**：
    - `last_reload_error` 阻断工作台启动/唤起、Codex 登录与重置；`is_busy` 期间延后合并 `SnapshotReady` 并在结束后自动触发补刷；统一 `is_config_locked()` 覆盖所有写/盒操作及确认弹窗二次校验；
    - 完善 `DeploymentUnknown` 状态与顶部提示条（部署失败转入未知态、「重新验证」始终合并目录，且在非冲突且无目标进程运行时提供显式解除写入锁）；修复 `UpdateEvent::Cleaned` 缺 epoch 校验与自愈、详情面板自动探测缺失版本、`Archive`/`ChannelManaged`/`Cancelled` 状态与数字版本对比、单帧 `command`/`remove` 互斥以及 `Chrome 扩展同步` 沙盒/加载失败守卫。
- 将本次 Release 产物部署至根目录 `E:\Projects\AgentBox\AgentBox.exe`（原程序重命名为 `AgentBox.old.20261217-145549.exe`），同步更新 `docs/ARCHITECTURE_AND_GUIDE.md`。保留用户未提交的 `AGENTS.md` 修改未触动；未提交、未合并 `main`、未推送远端。

### Testing
- `cargo test --offline --quiet`：**186 passed; 0 failed; 0 ignored**（1.31s，较 `e12d386` 新增 5 组跨沙盒隔离、独占句柄替换、信任隔离、URL/SSRF、Node argv 解析与 UI 恢复回归测试）。
- `cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**退出码 0（0 errors, 0 warnings）**。
- `cargo build --release --offline --target-dir target/release_stage`：**成功**（42.72s）。
- 根目录部署校验：`E:\Projects\AgentBox\AgentBox.exe`（`5,901,312` bytes）与 `target\release_stage\release\AgentBox.exe` SHA-256 逐字节一致，均为 `6A910D47EC78C9D530E05C1F59F43A7330D8283BC17A878B1164F91BC2031375`。
- 宿主机实机未验证项（当前代理运行于沙盒 `maquisnoeleen` 内）：宿主机真实 Sandboxie-Plus 1.19.1 同步重载、真实 WinHTTP/WinGet/npm 联网更新与 UAC 提权流程、以及桌面 GUI 实机交互需在宿主机直接启动根目录 `AgentBox.exe` 复测。

### Notes
- 本轮与 Codex 对齐后刻意保留未动项：`831b4ce` 的 `WriteFilePath=|<user_home>\.gemini\antigravity` 精确父目录规则保持原样（未经宿主机 Sandboxie 1.19.1 A/B 实测不改为 `NormalFilePath=|` 或扩至其他目录），且未引入未经实测的 `CredWriteW` 主动墓碑写入。
- 破坏性兼容提示：自定义更新源信任已迁至宿主机独立文件 `%LocalAppData%\AgentBox\updater_trust.json`，升级后原有自定义更新项需在宿主机重新点击一次「确认信任」。
- 改动文件清单：
  - `src/agents.rs`、`src/config.rs`、`src/main.rs`、`src/sandboxie.rs`、`src/ui.rs`、`src/winapi.rs`、`src/updater.rs`、`src/updater/detect.rs`、`src/updater/engine.rs`、`src/updater/source.rs`、`src/updater/tests.rs`、`src/updater/transport.rs`
  - `docs/ARCHITECTURE_AND_GUIDE.md`、`progress.md`
  - 运行产物（未纳入 Git）：`AgentBox.exe`（旧备份 `AgentBox.old.20261217-145549.exe`）
- 回滚方式：当前改动位于本地未提交分支 `fix/comprehensive-code-review`（基线 `main` `e12d386`）；如需回退程序，退出 `AgentBox.exe` 后将 `AgentBox.old.20261217-145549.exe` 恢复为 `AgentBox.exe`；源码可随时切回 `main`（注意保留用户本地未提交的 `AGENTS.md`）。


## 2026-12-17 - Task: 将 `fix/comprehensive-code-review`（`95d473a`）合并至 `main`

### What was done
- 按用户确认将 `fix/comprehensive-code-review`（`95d473a`，全仓 5 维度 Code Review 沙盒隔离/更新器与 WinAPI 安全/UI 状态机加固）通过 `--no-ff` 无冲突合并至 `main`（合并提交 `9d651f9`）。
- 未推送远端、未删除任何本地分支；保留用户未提交的 `AGENTS.md` 修改未触动（SHA-256 前后一致：`61AF4C93CC4B8A51DE9622D0D1D628AB39CC0C524FE212B4B1C9B2698AAE8C54`）。

### Testing
- `cargo test --offline --quiet`（在 `main` 上）：**186 passed; 0 failed; 0 ignored**（1.42s）。
- `cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**退出码 0（0 errors, 0 warnings）**。
- 合并树与 `95d473a` 逐文件一致（`git diff 95d473a..9d651f9` 为空）；根目录 `AgentBox.exe`（`5,901,312` bytes）SHA-256 保持 `6A910D47EC78C9D530E05C1F59F43A7330D8283BC17A878B1164F91BC2031375`，与 Release 构建产物逐字节一致。

### Notes
- 改动文件清单：
  - `progress.md`：追加 `9d651f9` 合入 `main` 记录。
- 回滚方式：在 `main` 执行 `git revert -m 1 9d651f9` 可完整回退本次合并（原分支 `fix/comprehensive-code-review` 保留未删除）；程序回退可将 `AgentBox.old.20261217-145549.exe` 恢复为 `AgentBox.exe`。


## 2026-12-17 - Task: 按 Tier 1 + Tier 2(1, 2) 完成功能精简与沙盒/控面边界加固

### What was done
- 在独立分支 `refactor/simplify-surface-and-harden`（基线 `main` `6ea14bb`）完成批准方案 **Tier 1 + Tier 2(1, 2)** 的代码精简、配置无损迁移与安全边界加固，共净精简 Rust 源码 **3,916** 行（`src/` 下 12 个文件改动：+607 / -4,523，当前总计 27,481 行）：
  - **Tier 1 — 废弃开关收敛、控面合并与死代码清理**：
    - 移除「共享目录」（`projectDirs`）与「冲突目录」（`conflictDllDirs`）的 UI 卡片及持久化写入（保留一次性 `#[serde(skip_serializing)]` 反序列化迁移入 `removedProjectDirs` / `removedConflictDllDirs` 清理队列，下次同步自动从 `Sandboxie.ini` 无损清理并清除队列；同时保留 `config.rs` 中的 `detect_mactype_dll_dirs()` 在后台静默注入 MacType `ClosedFilePath`）。
    - 将 `fullHostAccess` 与 `protectInstallDirs` 从 UI/配置开关升级为**永久内置开启**的安全不变量（旧 JSON 中的对应字段反序列化时忽略且保存时不再写回；旧 v1 `ideExe` / `agentCandidates` 延续一次性反序列化迁移）。
    - 合并托管控面闭锁规则为统一 `AGENTBOX_LOCAL_DATA_CLOSED_RULE`（`ClosedFilePath=%LocalAppData%\AgentBox\*`），替代原先更窄的 `codex_auth_profiles\*` 与 `updater_trust.json*` 规则，并在 `stale_managed_rule_keys_with_ini` 中自动淘汰历史窄规则；同步完成后自动清空 `managedInstallDirHistory`。
    - 移除已失效的宿主机 HKCU「修复宿主机链接用 Chrome 打开」（`ensure_chrome_url_handlers`、`ConfirmFixChromeRegistry`）；将「屏蔽/恢复 `antigravity://`」收纳并门控在 `is_agent_enabled("antigravity") || antigravity_protocol_blocked`。
    - 清理遗留死代码与重复逻辑：删除 `clear-antigravity-wincred-in-box` / `clear-openai-wincred-in-box` / `apply-chrome-profile-in-box` CLI 子命令及 `--chrome`/`--profile`/`--clear-profile` 参数（Profile 应用统一收口至 `spawn_in_box_prepare`）、移除 `winapi.rs` 重复/废弃函数（`close_update_process`、重复的 `path_has_any_reparse_point_from_root` 委托给 `winapi::path_has_reparse_point_from_root_ex`）、移除 `should_clear_openai_wincred_on_launch` 的冗余二次检查。
    - UI 与预设细节打磨：「工作台」仅在 Codex 启用或已有绑定时显示 Codex 绑定行、`更多 ▾` 仅在隔离区存在时显示「打开隔离区」；「账号」宿主机状态栏按已启用预设动态展示；`CODEX_TARGETS[0].process_names` 补充 `"chatgpt-desktop.exe"`。
  - **Tier 2(1, 2) — 内置官方更新器收敛与冲突只读化**：
    - (1) 移除自定义更新条目体系（`CustomUpdaterItem`、`CustomSpec`、`updater_trust.json` 持久化、UI `UpdateEditor` / `+ 添加`、`Status::NeedsTrust` 以及 `transport.rs` 的自定义直链 SSRF DNS 固定路径），收敛为仅维护 9 个内置官方 AI 工具。
    - (2) 移除高风险自动多副本删除/卸载器（`CleanPlan`、`CleanupMethod`、`ConflictDiagnosis`、`diagnose_conflict*`、`clean_copy`、`is_registered_uninstall_dir`、`ConfirmCleanDuplicateCopies`），保留 Fail-Closed `Detection::Conflict` 拦截并在详情区提供只读副本路径与「打开目录」。
  - **按约定显式保留项**：保留 `enableCdpThemeDaemon`（仅在启用 `antigravity` 时于「管理 → 运行选项」展示）及「Chrome 扩展同步」完整功能。
- 更新 `docs/ARCHITECTURE_AND_GUIDE.md` 以反映最新模块职责、安全边界及宿主机验收清单；将本次 Release 产物部署至根目录 `E:\Projects\AgentBox\AgentBox.exe`（原程序重命名为 `AgentBox.old.20261217-205123.exe`，并清理历史未锁定的 `AgentBox.old.20261217-145549.exe`）。保留用户工作区内未提交的 `AGENTS.md` 修改未触动；未提交、未合并 `main`、未推送远端。

### Testing
- `cargo test --offline --quiet`：**173 passed; 0 failed; 0 ignored**（0.81s，涵盖更新后的配置迁移、全盘直通不变量、统一 `AGENTBOX_LOCAL_DATA_CLOSED_RULE`、旧规则淘汰与 UI 门控单测）。
- `cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**退出码 0（0 errors, 0 warnings）**。
- `cargo build --release --offline --target-dir target/release_stage`：**成功**（50.77s）。
- 根目录部署校验：`E:\Projects\AgentBox\AgentBox.exe`（`5,609,472` bytes，较前版 `5,901,312` bytes 缩减 291,840 bytes）与 `target\release_stage\release\AgentBox.exe` SHA-256 逐字节一致，均为 `76C7A8A2EEF644F7A7C16E183BA50F36D289C1DC9516C5A0FC9E6A2C47768646`。
- 宿主机实机未验证项（当前代理运行于沙盒 `maquisnoeleen` 内）：宿主机直接启动新 `AgentBox.exe` 的桌面 UI 交互、真实 Sandboxie-Plus 配置同步与重载（含 `removedProjectDirs` / `removedConflictDllDirs` 清理与 MacType 静默规则）、以及真实 Chrome/Agent 拉起与更新检查流程需由用户在宿主机完成复测。

### Notes
- 改动文件清单：
  - `src/agents.rs`、`src/config.rs`、`src/main.rs`、`src/sandboxie.rs`、`src/ui.rs`、`src/winapi.rs`、`src/updater.rs`、`src/updater/detect.rs`、`src/updater/engine.rs`、`src/updater/source.rs`、`src/updater/tests.rs`、`src/updater/transport.rs`
  - `docs/ARCHITECTURE_AND_GUIDE.md`、`progress.md`
  - 运行产物（未纳入 Git）：`AgentBox.exe`（旧备份 `AgentBox.old.20261217-205123.exe`）
- 回滚方式：当前改动位于未提交分支 `refactor/simplify-surface-and-harden`（基线 `main` `6ea14bb`）；若需回退可执行程序，退出 `AgentBox.exe` 后将 `AgentBox.old.20261217-205123.exe` 恢复为 `AgentBox.exe`；若需撤销源码改动，可检出/切回 `main`（注意保留工作区未提交的 `AGENTS.md`）。


## 2026-12-19 - Task: 将 `refactor/simplify-surface-and-harden`（`fd90d79`）合并至 `main`

### What was done
- 将未提交的 `refactor/simplify-surface-and-harden` 改动（14 个文件：Tier 1 配置/规则/UI 精简加固与 Tier 2(1,2) 内置官方更新器收敛及多副本冲突只读化）提交为 `fd90d79`，并通过 `--no-ff` 无冲突合并至 `main`（合并提交 `5304395`）。
- 未推送远端、未删除任何本地分支；保留用户工作区未提交的 `AGENTS.md` 修改未触动（SHA-256 前后一致：`61AF4C93CC4B8A51DE9622D0D1D628AB39CC0C524FE212B4B1C9B2698AAE8C54`）。

### Testing
- `cargo test --offline --quiet`（在 `main` 上）：**173 passed; 0 failed; 0 ignored**（1.42s）。
- `cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`（在 `main` 上）：**退出码 0（0 errors, 0 warnings）**。

### Notes
- 改动文件清单：
  - `progress.md`：追加 `refactor/simplify-surface-and-harden` 合入 `main` 的验证与回滚记录。
- 回滚方式：在 `main` 上执行 `git revert -m 1 5304395` 即可安全撤销本次合入而不改写历史。


## 2026-12-19 - Task: 新增「各账号各自额度查询」功能（独立「额度」标签页 + 只读额度引擎 + Codex Swarm 并行开发与对抗审查加固）

### What was done
- 基于已合并的最新 `main`（`295f61f`）创建功能分支 `feature/account-quota`，冻结 `src/quota.rs` 契约骨架后编排 **3 路本地 Codex CLI 并行开发**（`swarm/quota-http`、`swarm/quota-ag`、`swarm/quota-ui` 各自独立 worktree）与 **第 4 路 Codex 对抗安全审查**，并完成全部 18 项（7 P0 + 7 P1 + 4 P2）审查加固与回归测试：
  - **纯只读多厂商额度查询引擎（`src/quota.rs`、`src/quota/{http,codex,claude,antigravity,tests}.rs`）**：
    - 零新增第三方 crate，覆盖 **Antigravity**（各托管沙盒与宿主机 via `agy usage --json`）、**OpenAI Codex**（认证档案库 / 宿主机 / 独立沙盒 via 原生 WinHTTP `https://chatgpt.com/backend-api/wham/usage`）与 **Claude Code**（宿主机 / 沙盒 via 原生 WinHTTP `https://api.anthropic.com/api/oauth/usage`）；
    - 全链路严格只读（绝不触发 OAuth Refresh Token 刷新或写回任何凭据文件，本地快失败检查 JWT `exp` / `expiresAt`）；Codex 档案在内存中比对宿主机及已绑定沙盒 `last_refresh` 择优取最新 Token，且强制校验账号身份与 `account_id` 工作区双重一致；
    - WinHTTP 固定域名并启用 `WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION` 杜绝 Bearer 重定向泄露，拦截 CRLF/NUL 请求头注入、1 MiB 超长响应与含非空 `"error"` 或缺少特征字段的畸形 HTTP 200 载荷；本地凭据均经祖先目录锁定 + `FILE_FLAG_OPEN_REPARSE_POINT` 验证句柄读取，沙盒路径必须通过权威 `Sandboxie.ini` 解析；
    - Antigravity 沙盒查询强制执行非管理员态、非沙盒内、权威目录解析、只读 `antigravity_launch_isolation` 预检、活体 `security_epoch`、取消信号即时中断等待，以及 `agy.exe` 的目录锁定 + Google LLC Authenticode 签名核验；所有 UI 展示字段经凭据特征过滤与长度/数量上限防护（最多 16 组 / 32 窗口）防泄露与内存放大。
  - **独立「额度」第 5 顶层标签页（`src/ui.rs`）**：
    - 新增顶层标签页 `ActiveTab::Quotas`（`工作台 / 账号 / 额度 / 更新 / 管理`），目标发现下沉至后台快照线程复用已解析 INI，UI 使用单持久协调线程 + 可替换待执行槽位与受限并发池（HTTP 最多 4 路、Antigravity 最多 2 路），完全不占用 `is_busy`；
    - 支持按厂商筛选、一键批量/分类/单项刷新与即时取消、色阶进度条与饱和计算重置倒计时、Codex 档案与宿主机 `@host` 绑定徽章，以及按 `identity_fingerprint` 缓存失效与迟到旧事件丢弃。
  - **文档与部署**：同步更新 `docs/ARCHITECTURE_AND_GUIDE.md`、新增 `.agents/memory/notes/2026-12-19-account-quota-dashboard.md` 并更新 `.agents/memory/INDEX.md`；Release 产物部署至根目录 `E:\Projects\AgentBox\AgentBox.exe`（原程序备份为 `AgentBox.old.20261220-003159.exe`）。保留工作区未提交的 `AGENTS.md` 未触动；未合并 `main`、未推送远端。

### Testing
- `cargo test --offline --quiet`：**218 passed; 0 failed; 0 ignored**（1.43s，含 45 项新增额度引擎/安全加固/UI 布局与并发回归测试）。
- `cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**退出码 0（0 errors, 0 warnings）**。
- `cargo build --release --offline --target-dir target/release_stage`：**成功**（41.73s）。
- 根目录部署校验：`E:\Projects\AgentBox\AgentBox.exe`（`5,791,744` bytes）与 `target\release_stage\release\AgentBox.exe` SHA-256 逐字节一致，均为 `EBFD349EFA55C10B65200A746B17ED65208A59642B5FC93CF7C1122C357739AB`。
- 宿主机实机未验证项（当前代理运行于沙盒内）：宿主机直接启动新 `AgentBox.exe` 后在「额度」页实际点击「查询全部」联机核验 Antigravity 各托管沙盒（跨盒 `Start.exe` + `agy.exe` Google LLC 签名核验）、Codex 档案库与 Claude Code 实时配额返回需由用户在宿主机完成复测。

### Notes
- 改动文件清单：
  - `src/quota.rs`、`src/quota/{http,codex,claude,antigravity,tests}.rs`：新增只读额度查询引擎与全套单测/加固回归测试
  - `src/ui.rs`：新增第 5 顶层标签页「额度」、后台快照目标发现、单持久协调线程与 UI 回归测试
  - `src/main.rs`：注册 `mod quota`
  - `src/sandboxie.rs`：暴露 `antigravity_launch_isolation`、`resolve_box_data_dir_authoritative`、`resolve_box_data_dir_with_lines` 与可取消超时子进程辅助函数
  - `src/updater.rs`：暴露目录锁定与签名/只读文件校验原语（`verify_locked_publisher`、`open_verified_readonly_file`）
  - `docs/ARCHITECTURE_AND_GUIDE.md`、`.agents/memory/INDEX.md`、`.agents/memory/notes/2026-12-19-account-quota-dashboard.md`、`progress.md`
  - 运行产物（未纳入 Git）：`AgentBox.exe`（旧备份 `AgentBox.old.20261220-003159.exe`）
- 回滚方式：功能位于独立分支 `feature/account-quota`（基线 `main` `295f61f`）；如需回退程序，退出 `AgentBox.exe` 后将 `AgentBox.old.20261220-003159.exe` 恢复为 `AgentBox.exe`；源码可随时 `git checkout main`（注意保留工作区未提交的 `AGENTS.md`）。


## 2026-12-20 - Task: 修复 Antigravity 沙盒额度查询返回「网络异常」

### What was done
- 定位根因：
  1. Sandboxie-Plus 的 `Start.exe` 为 Win32 GUI 启动器，不会将沙盒内子进程（`agy.exe`）的 `stdout/stderr` 管道回传给宿主机父进程，导致沙盒额度查询读取到 0 字节空输出并回落为「网络异常」；
  2. Proto3 JSON 序列化会省略值为 `0.0` 的 `remaining_fraction` 字段，若某账号某窗口余量为 0% 也会触发解析失败。
- 修复方案：
  - 在 `src/main.rs` 新增仅限沙盒内执行（`winapi::is_in_sandbox()` 硬保护）的内部辅助子命令 `--action agy-usage-in-box --agy-b64 <...> --out-b64 <...>`；
  - 宿主机 `query_box` 预先在系统临时目录以 `CREATE_NEW` + `FILE_FLAG_OPEN_REPARSE_POINT` 创建唯一输出文件（带 RAII 自动清理），通过 `Start.exe /box:<box> /silent /hide_window /wait <AgentBox.exe> --action agy-usage-in-box ...` 拉起沙盒内辅助进程；辅助进程校验输出路径白名单与 `agy.exe` 的 Google LLC 签名锁定后直接通过 OS 管道捕获 `agy.exe usage --json` 的完整 `stdout/stderr` 写入 JSON 封装，宿主机再以验证句柄读回解析；
  - 在 `parse_agy_usage_json` 中将省略或 `null` 的 `remaining_fraction` 正确按 Proto3 默认值 `0.0`（0% 剩余）解析，并细分超时与空输出诊断提示；
  - 将修复后的 Release 产物部署至根目录 `E:\Projects\AgentBox\AgentBox.exe`（原程序备份为 `AgentBox.old.20261220-010746.exe`）。

### Testing
- `cargo test --offline --quiet`：**219 passed; 0 failed; 0 ignored**（1.52s，新增 Proto3 零余量省略、辅助封装解析、超时分类与临时路径白名单/RAII 清理单测）。
- `cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**退出码 0（0 errors, 0 warnings）**。
- `cargo build --release --offline --target-dir target/release_stage`：**成功**（43.22s）。
- 沙盒内实机冒烟测试：在当前沙盒直接调用 `target\release_stage\release\AgentBox.exe --action agy-usage-in-box --agy-b64 ... --out-b64 ...`，**退出码 0**（11s），通过 `is_in_sandbox()` 与 `Google LLC` 签名锁定校验并成功写入 `2,053` 字节真实 `agy usage --json` 封装输出。
- 根目录部署校验：`E:\Projects\AgentBox\AgentBox.exe`（`5,808,128` bytes）与 `target\release_stage\release\AgentBox.exe` SHA-256 一致，均为 `2A4A8BC0C3B6AF61F36176EB1C88834DBDA6BA3F054BF82BBD4B152819BE1D63`。
- 宿主机实机待复测项：宿主机重开新版 `AgentBox.exe` 后在「额度」页点击「查询全部」验证多托管沙盒跨盒查询结果展示。

### Notes
- 改动文件清单：
  - `src/main.rs`：新增 `--action agy-usage-in-box` 及 `--agy-b64`/`--out-b64` 参数解析与沙盒硬保护分发
  - `src/quota/antigravity.rs`：实现 `run_agy_usage_in_box`、宿主机预建校验临时文件与封装读回、Proto3 缺省 `0.0` 兼容与超时/空输出细化提示
  - `src/sandboxie.rs`：暴露 `pub(crate) fn encode_base64`
  - `src/quota/tests.rs`：补充 Proto3 缺省 0% 与辅助输出路径/封装单测
  - `progress.md`：追加本次排错与验证记录
- 回滚方式：在 `feature/account-quota` 上执行 `git revert HEAD` 即可撤销本次源码修复；可执行程序可将 `AgentBox.old.20261220-010746.exe` 恢复为 `AgentBox.exe`。


## 2026-12-20 - Task: 额度页改为紧凑圆环进度样式并按周限额从大到小排序

### What was done
- 将「额度」页各限额窗口由纵向进度条行改为横向自动换行的紧凑圆环瓦片（`quota_bucket_ring`）：
  - 采用精确尺寸分配（`allocate_exact_size`）与 `painter` 直绘（`42x42` 圆环 + 环心百分比 + 右侧标题/重置倒计时垂直居中，悬停显示完整详情），避免 `egui::horizontal_wrapped` 嵌套布局导致阶梯错位；
  - 收紧卡片内边距与行距，1140×760 下 4 个 Antigravity 限额窗口同排显示，显著节省纵向空间。
- 在各厂商分组内新增按周限额剩余比例**从大到小排序**（`quota_weekly_sort_key`），并在顶部汇总旁显示 `按周限额 ↓` 提示：
  - 优先取各厂商主周限额桶（Antigravity `Gemini`、Codex `主限额`、Claude Code `Claude`），同分按该账号所有周限额最小值降序；
  - 排序层级：`已查询（含周限额）` → `已查询（仅非周限额）` → `查询中 / 未查询` → `异常`。
- 将 Release 产物部署至根目录 `E:\Projects\AgentBox\AgentBox.exe`（原程序备份见执行输出）。

### Testing
- `cargo test --offline --quiet`：**220 passed; 0 failed; 0 ignored**（1.53s，新增 `quotas_sort_by_weekly_remaining_descending_and_ring_row_fits` 覆盖主/次周限额降序排序、状态层级排序、4 圆环同行对齐及零重叠/零裁切断言）。
- `cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**退出码 0（0 errors, 0 warnings）**。
- `cargo build --release --offline --target-dir target/release_stage`：**成功**（44.43s）。

### Notes
- 改动文件清单：
  - `src/ui.rs`：新增 `quota_bucket_ring`、`is_weekly_bucket`、`is_primary_weekly_group`、`quota_weekly_sort_key`，收紧 `quota_card` 布局并更新/新增 UI 回归测试
  - `progress.md`：追加本轮改动与验证记录
- 回滚方式：在 `feature/account-quota` 上执行 `git revert HEAD` 即可撤销源码改动；可执行程序可用本次生成的 `AgentBox.old.*.exe` 恢复。


## 2026-12-20 - Task: 按方案 D1 修复 Codex 0.179.0 原子认证保存规则与登录盒选择/清理加固

### What was done
- 按 Codex 主分析报告（方案 D1）改造未提交草稿，保留 `r".codex\.auth-*"` 并将 `.codex` 父目录规则由草稿的 `WriteFilePath=|<user_home>\.codex` 替换为精确 `NormalFilePath=|<user_home>\.codex`（前导 `|` 禁止隐式 `*` 追加），保留 Antigravity 的 `WriteFilePath=|<user_home>\.gemini\antigravity` 与 6 项共享路径不变，并在 `r".codex\.tmp"` 旁注明 Sandboxie-Plus 隐式追加 `*` 限制。
- 在规则生成、快照 `missing_count`、幂等同步、冲突清理与预检（`check_preset_auth_isolation_error`）中全链路接入 `required_normal_paths`：严格仅豁免直接声明于 `[box_name]` 且无进程前缀的托管 `NormalFilePath=|<user_home>\.codex`；对残留草稿 `WriteFilePath=|<user_home>\.codex`（含尾反斜杠变体）、进程前缀规则、`GlobalSettings`/`Template_*` 继承冲突与 `OpenFilePath`/`OpenPipePath`/`ReadFilePath` 覆盖（含尾反斜杠变体）一律 Fail-Closed 拦截；同步自动退役旧草稿规则，停用 Codex 预设时自动退役 `NormalFilePath` 与 `.auth-*`。
- 更新 `box_has_codex_auth_write_isolation_rule` 扫描全部重复段，要求同时具备 `auth.json`、`.auth-*`、`NormalFilePath=|<user_home>\.codex` 且不含 `WriteFilePath=|<user_home>\.codex`。
- 新增受保护清理辅助函数 `clean_codex_auth_temp_files`（重解析点拦截、仅删除普通文件、绝不递归删除 `.auth-*` 目录、报告非 `NotFound` 错误），接入 `clean_sandbox_gpt_auth_files` 与确认停止后的 `restore_codex_login_runner_box_with_ops`（非 `NotFound` 告警返回 `Err`）。
- 借用登录沙盒（`pick_codex_login_runner_box` 与 `start_vault_codex_login`）排除 `codex_auth_profile.is_some()` 及存在物理绑定标记的空盒；UI `add_account_blocker` 区分“空闲盒仅缺同步配置/原子保存规则”与“没有符合条件的登录沙盒”。
- 同步更新 `docs/ARCHITECTURE_AND_GUIDE.md`、新增共同记忆 `.agents/memory/notes/2026-12-20-codex-atomic-auth-save.md`、更新 `.agents/memory/INDEX.md`，并在 `.agents/memory/notes/2026-12-17-sandbox-full-host-access.md` 末尾追加更正小节。

### Testing
- `zsh -c "cargo test --offline --quiet"`：**233 passed; 0 failed; 0 ignored; finished in 1.67s**（替换草稿测试为 12 个聚焦单测覆盖 `.auth-*`、精确 `NormalFilePath`、共享路径、`antigravity`+`codex` 共存、缺规则阻断、旧草稿退役、幂等与停用退役、继承/进程前缀/尾反斜杠变体冲突、`.auth-*` 保留目录与重解析点拦截、借用盒排除已绑定空盒、还原清理与占位认证拦截，并新增 UI `add_account_blocker` 区分单测）。
- `zsh -c "cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings"`：**退出码 0（0 errors, 0 warnings）**。
- `zsh -c "cargo build --release --offline --target-dir target/release_stage"`：**成功**（40.05s）；产物 `target/release_stage/release/AgentBox.exe`（`5,848,064` bytes，SHA-256：`a3f9d9eecf07a34132d1d245c536b0ab4ffcd8c7499ca8d3f7c8f2d4d0f79930`）。
- **未在沙盒内验证的宿主机实机项**（当前代理位于沙盒内，且未触碰宿主机 `Sandboxie.ini`、`config.json` 或根目录 `AgentBox.exe`）：
  1. 宿主机备份并替换根目录 `E:\Projects\AgentBox\AgentBox.exe`，启动新版执行「同步配置」并确认 `Start.exe /reload` 成功（无 `last_reload_error`）；
  2. 真实 C/D 跨卷 + 免费版 Sandboxie-Plus 1.19.1 下复测 `NormalFilePath=|<user_home>\.codex` 实际父目录句柄、`.codex` 根目录合并枚举（`read_dir`）、添加 Codex 账号浏览器回调（无 `persist_failed` / error 2 / error 17）及 V2 删除后重登；
  3. 共享 `config.toml` 修改后的真实落点（宿主机文件 vs 盒内影子文件）及 `.codex\.tmp` 隐式通配带来的跨卷/影子行为验证（是否启用方案 D2 需用户单独确认）；
  4. 多账号（宿主机 H / 沙盒 A / 沙盒 B）交叉隔离与 Antigravity 回归复测。

### Notes
- 改动文件清单：
  - `src/agents.rs`: 保留 `r".codex\.auth-*"`，为 `r".codex\.tmp"` 补充 Sandboxie-Plus 隐式 `*` 通配注释，共享路径保持不变
  - `src/sandboxie.rs`: 实现方案 D1（`required_normal_paths`、`conflicting_rule_keys` / `stale_managed_rule_keys*` 接入与旧草稿退役、Fail-Closed 预检与 `box_has_codex_auth_write_isolation_rule` 更新、`clean_codex_auth_temp_files` 加固与还原接入、借用登录盒排除已绑定空盒、补充 12 个单元测试）
  - `src/ui.rs`: `add_account_blocker` 区分空闲盒缺同步规则提示与无可用盒提示，并补充 UI 单元测试
  - `docs/ARCHITECTURE_AND_GUIDE.md`: 同步第 7、11 节与宿主机验收清单说明
  - `.agents/memory/notes/2026-12-20-codex-atomic-auth-save.md`: 新增 Codex 原子认证保存与方案 D1 长期记忆笔记
  - `.agents/memory/notes/2026-12-17-sandbox-full-host-access.md`: 末尾追加更正小节，说明不可把精确 `WriteFilePath=|<dir>` 泛化到所有应用
  - `.agents/memory/INDEX.md`: 追加 2026-12-20 记忆条目
  - `progress.md`: 追加本轮变更、验证结果与宿主机实机未验证缺口
- 回滚方式：执行 `git checkout -- src/agents.rs src/sandboxie.rs src/ui.rs docs/ARCHITECTURE_AND_GUIDE.md .agents/memory/INDEX.md .agents/memory/notes/2026-12-17-sandbox-full-host-access.md progress.md` 并删除 `.agents/memory/notes/2026-12-20-codex-atomic-auth-save.md`（保留用户未提交的 `AGENTS.md`）；未替换根目录 `AgentBox.exe` 或宿主机 `Sandboxie.ini`。


## 2026-12-20 - Task: 重构 Codex 添加账号为独立临时登录沙盒（`AgentBox_CodexLogin`）

### What was done
- 按 Codex 深度架构蓝图将「添加 Codex 账号」彻底解耦日常托管工作沙盒与现有 Chrome Profile 绑定，同时**完整保留日常工作沙盒的 D1 修复**（`.codex\.auth-*` + `NormalFilePath=|<user_home>\.codex`）。
- 新增内部保留临时登录沙盒 `AgentBox_CodexLogin`：
  - 持久维护最小标准隔离 INI 段（`OriginalToken=n`、`DontOpenForBoxed=y`、`BlockNetworkFiles=y`、`AutoRecover=n`、`AutoDelete=n`、整目录 Box-Only `WriteFilePath=<user_home>\.codex`、凭据/`%LocalAppData%\AgentBox\*`/各沙盒根/MacType 闭锁），禁止全盘直通、`NormalFilePath`、`BreakoutProcess`、`RecoverFolder` 与 `OpenCredentials`；
  - 双重所有权校验（INI 标记 + `%LocalAppData%\AgentBox\codex_login_box_owner.json`），在 `config.rs` 禁止写入 `managedBoxes`/绑定，`get_sandbox_snapshot` 与旧版迁移隐藏已归属内部盒（无所有权冲突保持可见且绝不接管），`quota` 三重排除内部盒，同时在 `process_owners` 中显式纳入扫描防误判为 `Host`；
  - `collect_sandbox_root_closed_rules_with_status` 跳过内部盒位于已封闭父根下的自身 `FileRootPath`，避免向日常工作盒注入冗余子路径闭锁；
  - 联合解析 `Sandboxie.ini` 与 `<sandboxie_dir>\Templates.ini`（含 `DefaultTemplates` 与递归模板）进行 Fail-Closed 隔离预检；新增两指针通配 `wildcard_matches` 与 `ipc_rule_matches_protected_storage` 避免官方 `OpenIpcPath=*\BaseNamedObjects\...` 误报 `Unsafe`，同时继续拦截 `*`/`*\*`/`*\protected_storage`/`*\protected*`/`\RPC Control\*`。
- 实现零 `BreakoutProcess` 受控 OAuth URL 转发：`winapi::current_sandbox_name()`（仅 `GetModuleHandleW("SbieDll.dll")` + `SbieApi_QueryProcess`）按盒名分流；严格校验 `validate_codex_oauth_url`（HTTPS + `auth.openai.com`/`chatgpt.com` + `http://localhost|127.0.0.1:<>=1024>/auth/callback`）；宿主机支持 3 种浏览器模式（默认 `TemporaryChrome` 独立临时 `--user-data-dir` + `--incognito`，亦支持 `SystemDefault` 与仅本次生效的 `ChromeProfile`，缺少 Chrome 绝不静默降级）；移除 `Start.exe` 的 `/silent` 与 `/hide_window` 以确保登录终端正常可见；`"ensure-codex-login-box"` 显式拒绝外部 `--box`/`--new-name`/`--delete-files` 参数。
- 升级为 V2 Pending 状态机（`Preparing / Waiting / Importing / Imported / CleanupPending`）与 `session_id` 防旧事件误匹配；强制 `-c 'cli_auth_credentials_store=file'` 与 `$env:CODEX_HOME`；新增严格 `has_valid_codex_oauth_credentials`（拒绝纯 API Key 与占位 JSON）；先确认停盒再读取原子入库（`write_ini_lines_atomic` 与 `write_file_atomic_checked` 均传播 `sync_all()` 错误）；`CleanupPending` 重试绝不重复入库；新增 `remove_dir_tree_no_follow` 逐级拦截重解析点销毁物理容器与临时浏览器目录；区分临时沙盒容器（必须成功）与临时浏览器目录（非安全拦截的文件占用转为 `deferred_browser_note` 延后提示，不误报 `RestoreFailed`），并新增 `sweep_stale_temp_login_browser_dirs` 在启动新会话及收尾时清扫残留旧目录（跳过当前会话与重解析点）；保留 V1 `LegacyBorrowed` 兼容恢复（绝不整盒删除工作盒），修复 `clear_invalid_pending_login` 绝不删除 `pending_login.bak`。
- UI 解耦托管沙盒数量与空闲状态（0 个工作盒或全部运行中均可添加账号），临时登录不锁定任何工作盒，支持一键「初始化登录环境」（首次一次 UAC）、「重新打开授权页」「复制授权链接」「取消并清理」及入库后「重试清理」。

### Testing
- `zsh -c "cargo test --offline --quiet"`：**236 passed; 0 failed; 0 ignored; finished in 1.74s**（新增/补充模拟真实 `Templates.ini` `BaseNamedObjects` 放行与危险 `OpenIpcPath` 通配拦截、`sweep_stale_temp_login_browser_dirs` 清理旧目录且保当前会话/跳 junction、临时盒规则/所有权/冲突、OAuth URL 与浏览器启动计划、V2 入库/`CleanupPending` 重试不重复入库/未知版本/备份保留/junction 阻断、`quota` 排除内部盒、UI 零工作盒与状态区分单测；保留全部 D1 测试与 V1 兼容恢复测试）。
- `zsh -c "cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings"`：**退出码 0（0 errors, 0 warnings）**。
- `zsh -c "cargo build --release --offline --target-dir target/release_stage"`：**成功**（41.26s）；产物 `target/release_stage/release/AgentBox.exe`（`6,033,408` bytes，SHA-256：`262056cb15d750491fc29c6c94bc8671cd85b6aaefc6afea255c12991ac24204`）。
- `git diff --check -- src/quota.rs src/sandboxie.rs src/main.rs src/ui.rs`：**退出码 0**（`src/quota.rs` 已恢复 UTF-8 CRLF 行尾）。
- **未在沙盒内验证的宿主机实机项**（严守边界未修改宿主机 `Sandboxie.ini`、`config.json` 与根目录 `AgentBox.exe`）：
  1. 宿主机备份并替换根目录 `E:\Projects\AgentBox\AgentBox.exe`；
  2. 点击「初始化登录环境」（首次一次 UAC），确认 `[AgentBox_CodexLogin]` 与 `codex_login_box_owner.json` 创建成功、`Start.exe /reload` 无告警且无同名冲突；
  3. 真实 C/D 跨卷 + 免费版 Sandboxie-Plus 1.19.1 下使用「独立临时窗口」完成新增 Codex 账号（零工作盒占用、零 UAC 启动、盒内无全盘直通下 `codex.cmd` 与 `auth.json` 写入、1455 回调、`oauth-request.json` 宿主机弹窗、完成后物理容器与临时浏览器目录销毁）；
  4. 实测「系统默认浏览器」与「指定 Chrome Profile（仅本次生效）」模式，确认不修改任何工作盒绑定；
  5. 确认工作盒日常 D1 `.codex` 根目录枚举与 `config.toml` 真实落点未受影响，以及旧版若遗留 V1 pending/备份时的兼容恢复行为。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 新增 `current_sandbox_name()`（仅 `GetModuleHandleW` + `SbieApi_QueryProcess`）
  - `src/config.rs`: 新增内部盒路径方法并在管理/绑定方法硬保护 `AgentBox_CodexLogin`
  - `src/agents.rs`: 新增严格 `has_valid_codex_oauth_credentials`（拒绝纯 API Key 与占位 JSON）
  - `src/quota.rs`、`src/quota/codex.rs`、`src/quota/tests.rs`: 三重排除 `AgentBox_CodexLogin` 并补充单测
  - `src/main.rs`: 新增 `--session-id`、`prepare-codex-login-in-box`、`ensure-codex-login-box` 与盒内 URL 路由分流
  - `src/sandboxie.rs`: 实现 `AgentBox_CodexLogin` 最小隔离规则、双重所有权、Templates.ini 联合预检、安全整目录销毁、OAuth URL 校验转发、3 模式浏览器计划、V2/V1 Pending 状态机、`sync_all()` 错误传播、`clear_invalid_pending_login` 保备份、`process_owners` 纳入扫描、冗余闭锁跳过及完整单元测试
  - `src/ui.rs`: 解耦托管沙盒检查与绑定、接入 3 模式浏览器与「初始化登录环境」、V2 顶部等待/恢复条、紧凑布局适配 `960×650` 并更新/新增单测
  - `docs/ARCHITECTURE_AND_GUIDE.md`: 同步临时登录沙盒架构与宿主机验收清单
  - `.agents/memory/notes/2026-12-20-codex-temporary-login-box.md`、`.agents/memory/notes/2026-12-20-codex-atomic-auth-save.md`、`.agents/memory/INDEX.md`: 新增长期记忆与更正小节
  - `progress.md`: 追加本轮变更、验证输出与宿主机未验证清单
- 回滚方式：执行 `git checkout -- src/winapi.rs src/config.rs src/agents.rs src/sandboxie.rs src/main.rs src/quota.rs src/quota/codex.rs src/quota/tests.rs src/ui.rs docs/ARCHITECTURE_AND_GUIDE.md .agents/memory/INDEX.md .agents/memory/notes/2026-12-20-codex-atomic-auth-save.md progress.md` 并删除 `.agents/memory/notes/2026-12-20-codex-temporary-login-box.md`（保留用户未提交的 `AGENTS.md`）；未改动宿主机 `Sandboxie.ini`、`config.json` 或根目录 `AgentBox.exe`。


## 2026-12-20 - Task: 修复 Sandboxie 只读根目录 (`FILE_ATTRIBUTE_READONLY`) 导致临时登录盒清理报 `os error 5`

### What was done
- 按 Codex 宿主机只读现场核查报告定位根因：Sandboxie 创建的 `D:\Program Files\Sandbox\AgentBox_CodexLogin` 空根目录带有 `FILE_ATTRIBUTE_READONLY`，而 Rust `std::fs::remove_dir` 直接调用 `RemoveDirectoryW` 且不忽略只读位，导致入库成功后最后一步销毁空根目录报 `os error 5`。
- 在 `src/winapi.rs` 新增句柄级安全删除原语 `delete_file_or_empty_dir_no_follow` 与 `SafeDeleteError`（零新增 crate、不用 `fs::set_permissions`、不改父目录属性、不引入 `Start.exe delete_sandbox_silent`）：
  - 以 `CreateFileW(OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)` 打开并使用 RAII `OwnedHandle` 自动释放，立即通过 `GetFileInformationByHandleEx(FileAttributeTagInfo)` 核验无 `FILE_ATTRIBUTE_REPARSE_POINT` 且目录/文件类型严格匹配；
  - 首选 `SetFileInformationByHandle(FileDispositionInfoEx)` + `FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE`（不启用 `POSIX_SEMANTICS`），无需在磁盘清除只读位且不破坏硬链接共享属性；
  - 仅在返回 `ERROR_INVALID_PARAMETER` / `ERROR_INVALID_FUNCTION` / `ERROR_NOT_SUPPORTED` 时走兼容回退：无只读直接 `FileDispositionInfo`；含只读且普通文件先查 `FileStandardInfo.NumberOfLinks > 1` 拒绝修改共享硬链接属性，否则重开句柄二次核验、`FileBasicInfo` 仅清除 `READONLY`（为 0 则置 `FILE_ATTRIBUTE_NORMAL`）后执行 `FileDispositionInfo`（失败尽力恢复原属性）。
- 在 `src/sandboxie.rs` 加固 `remove_dir_tree_no_follow`：
  - 先调用 `path_has_any_reparse_point_from_root(root)` 核验祖先重解析点，再判定 `root` 是否存在；
  - 在独立作用域收集并释放 `read_dir` 句柄后后序删除子项与自身，统一改调 `winapi::delete_file_or_empty_dir_no_follow`；
  - 对 `ERROR_ACCESS_DENIED (5)` / `ERROR_SHARING_VIOLATION (32)` / `ERROR_LOCK_VIOLATION (33)` 实施指数退避重试 `[100, 200, 400, 800]ms`（整次上限 `4s`），对 `ERROR_DIR_NOT_EMPTY (145)` 仅安全重枚举一次，对 `NotFound (2/3)` 复核无重解析点后按幂等成功，对安全拦截错误立即中止；
  - 结尾用 `fs::symlink_metadata(root)` 替代 `root.exists()`，严禁把 `PermissionDenied` 等错误误判为已删除。
- 在 `src/ui.rs` 修正 `CleanupPending` 恢复栏文案：按 `s.imported_profile_id.is_some()` 区分「档案已入库，仍有临时目录待清理」与「登录已取消，仍有临时目录待清理」，保持「重试清理」绝不重复入库。
- 同步更新 `.agents/memory/notes/2026-12-20-codex-temporary-login-box.md` 补充 `FILE_ATTRIBUTE_READONLY` 与 `FileDispositionInfoEx` 删除约定。

### Testing
- `cargo test --offline --quiet`：**238 passed; 0 failed; 0 ignored; finished in 1.15s**。
  - 新增真实 Windows NTFS 单测 `remove_dir_tree_handles_real_ntfs_readonly_rhs_hardlinks_and_junctions`（使用 `SetFileAttributesW`/`GetFileAttributesW` 真实打属性）：覆盖空只读根目录、`READONLY|SYSTEM|HIDDEN` 根目录、多层只读子目录 + 只读文件 + RHS `desktop.ini` / `DONT-USE.TXT`、盒内 junction 指向外部只读目录（拒绝且不改外部文件/属性）、`root` 自身与祖先 junction 立即拦截、盒内硬链接指向外部只读文件（`FileDispositionInfoEx` 删除链接但外部文件及 `READONLY` 完好）、取消登录 `CleanupPending`（`imported_profile_id: None`）重试清理不新建档案；
  - 新增 UI 单测 `cleanup_pending_banner_distinguishes_imported_vs_canceled` 覆盖 `imported_profile_id: Some(...)` vs `None` 文案区分。
- `cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**退出码 0（0 errors, 0 warnings）**。
- `cargo build --release --offline --target-dir target/release_stage`：**成功**（40.24s）；产物 `target/release_stage/release/AgentBox.exe`（`6,036,992` bytes，SHA-256：`542979f40e80773e6fb23a6eeb009f0fb52d6dc783168d7a12dbfa2f6489f004`）。
- `git diff --check -- src/ docs/ progress.md .agents/`：**退出码 0**。
- **未在沙盒内验证的宿主机实机项**（严守边界未替换根目录 `AgentBox.exe`、未改宿主机 `Sandboxie.ini`/`config.json`）：
  1. 宿主机备份并替换根目录 `E:\Projects\AgentBox\AgentBox.exe`；
  2. 对当前停留在 `CleanupPending`（已入库 `[nice_leafier_6a_plus]`）的宿主机环境直接点击 **「重试清理」**，确认无需 `attrib -R` 即彻底删除只读空目录 `D:\Program Files\Sandbox\AgentBox_CodexLogin` 且不重复入库；
  3. 连续执行两次真实临时沙盒登录，确认每次完成后物理目录彻底销毁且无需管理员权限；
  4. 说明：本轮最小修复采用路径预检 + 末级句柄 `FILE_FLAG_OPEN_REPARSE_POINT` 核验（未引入 `Wdk_*` `NtCreateFile` 相对父目录逐级句柄遍历），并发极端竞态下如后续需进一步加固可单独评估。

### Notes
- 改动文件清单：
  - `src/winapi.rs`: 新增 `SafeDeleteError`、`OwnedHandle` 及 `delete_file_or_empty_dir_no_follow`（首选 `FileDispositionInfoEx` 忽略只读位 + 单链接 `FileBasicInfo` 兼容回退）
  - `src/sandboxie.rs`: 加固 `remove_dir_tree_no_follow`（先查祖先重解析点、显式释放枚举句柄、指数退避重试、`symlink_metadata` 严格收尾验证）并新增真实 NTFS 综合单测
  - `src/ui.rs`: 修复 `CleanupPending` 恢复栏按 `imported_profile_id.is_some()` 区分已入库/已取消文案，并新增 UI 单测
  - `.agents/memory/notes/2026-12-20-codex-temporary-login-box.md`: 补充只读根目录 `os error 5` 根因与 `FileDispositionInfoEx` 约定
  - `progress.md`: 追加本轮修复、验证输出与宿主机未验证清单
- 回滚方式：执行 `git diff` 确认后回退本轮针对上述文件的改动（保留用户未提交的 `AGENTS.md`）；未修改 `Cargo.toml`/`Cargo.lock`/`config.json` 或根目录 `AgentBox.exe`。


## 2026-12-20 - Task: 将 `feature/account-quota`（`3003418`）合并至 `main`

### What was done
- 将未提交的 Codex 独立临时登录沙盒、日常工作盒 D1 原子认证保存及 Sandboxie 只读根目录安全删除修复（15 个文件）提交至 `feature/account-quota`（`3003418`），经合入前代码审查与宿主机实测通过后，通过 `--no-ff` 无冲突合并至 `main`（合并提交 `e52950a`，同时合入该分支上已提交的只读额度查询看板与紧凑圆环 UI 变更 `8590fb6..3003418`）。
- 根目录正式程序 `AgentBox.exe` 已于合并前备份旧版（`AgentBox.old.20261220-203338.exe`）并部署为最新 Release 产物（`6,036,992` bytes，SHA-256：`542979f40e80773e6fb23a6eeb009f0fb52d6dc783168d7a12dbfa2f6489f004`），未纳入 Git。
- 未推送远端（本地仓库无远端）、未删除任何本地分支；保留用户工作区未提交的 `AGENTS.md` 修改未触动（SHA-256 前后一致：`61AF4C93CC4B8A51DE9622D0D1D628AB39CC0C524FE212B4B1C9B2698AAE8C54`）。

### Testing
- `cargo test --offline --quiet`（在 `main` 上）：**238 passed; 0 failed; 0 ignored**（1.00s）。
- `cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`（在 `main` 上）：**退出码 0（0 errors, 0 warnings）**。
- 宿主机实测：用户确认「重试清理」与独立临时登录沙盒完整流程通过。

### Notes
- 改动文件清单：
  - `progress.md`：追加 `feature/account-quota` 合入 `main` 的验证与回滚记录。
- 回滚方式：在 `main` 上执行 `git revert -m 1 e52950a` 即可安全撤销本次合入而不改写历史；可执行程序可将 `AgentBox.old.20261220-203338.exe` 恢复为 `AgentBox.exe`。


## 2026-12-20 - Task: 新增 Codex 账号名称行内编辑功能（邮箱信息只读不可编辑）

### What was done
- **配置存储与校验（`src/config.rs`）**：在 `AppConfig` 新增可选映射 `codex_profile_names`（JSON 字段 `codexProfileNames`，为空时省略序列化以保持向后兼容），底层 `<profile_id>.json` 文件名及沙盒 `.codex\.agentbox_codex_profile` 绑定标记保持不变；新增 `validate_codex_profile_display_name`（支持中英文、数字与空格，限制 1–48 个字符并拒绝空白与控制字符）及 `get/has_custom/set_codex_profile_display_name`、删除档案时同步清理自定义名称，配置异常值自动回退至原 `profile_id`。
- **全界面与额度同步展示（`src/quota.rs`、`src/ui.rs`）**：将自定义账号名称统一同步至「账号」页 Codex 账号列表与宿主机切换下拉框、「工作台」Codex 身份绑定下拉框、删除确认弹窗与状态文案，以及「额度」看板卡片标题（`档案 · <显示名称>`）；因底层 `AccountTarget::CodexProfile(id)` 与 `stable_key` 不变，修改名称后已查询的额度缓存完整保留。
- **行内编辑交互与邮箱只读约束（`src/ui.rs`）**：在「账号 → Codex 账号」每行新增「编辑 / 收起」按钮，点击后行内展开编辑面板（不弹窗、不阻塞 1.5s 后台轮询），支持编辑账号名称、回车保存 / Esc 取消、实时防重名校验与「恢复默认」；邮箱信息以只读文本展示并明确标注「（导入内容，不可编辑）」，绝不修改导入的 `auth.json`。
- 同步更新 `docs/ARCHITECTURE_AND_GUIDE.md`。

### Testing
- `cargo test --offline --quiet`：**241 passed; 0 failed; 0 ignored**（1.85s），新增 3 项单元测试与界面布局回归测试：
  - `config::config_tests::codex_profile_display_name_validation_and_config_roundtrip`（校验边界、读写回退、恢复默认省略序列化与删除引用清理）；
  - `quota::tests::codex_profile_custom_display_name_updates_title_without_changing_key_or_email`（确认额度标题随显示名更新且 `key` 与只读邮箱不变）；
  - `ui::ui_tests::codex_account_display_name_inline_edit_and_readonly_email` 与 `account_and_management_controls_fit_both_window_sizes`（验证 `960×650` 与 `1140×760` 两种窗口尺寸零重叠、零裁剪、`ModalState::None`、中文/空格保存与持久化、防重名、额度缓存保留、恢复默认及沙盒/损坏配置保护）。
- `cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**退出码 0（0 errors, 0 warnings）**。
- `cargo build --release --offline --target-dir target/release_stage`：**编译成功（0 errors, 0 warnings，43.09s）**，产物 `target/release_stage/release/AgentBox.exe`（`6,073,856` bytes，SHA-256：`2f612d5935ab3505d3420d5aef33a3be589a2dec85ab86178f4d895d7bce6f3a`）。
- `git diff --check -- src/`：**退出码 0**。
- **验证缺口说明**：本轮未替换宿主机根目录 `AgentBox.exe` 或修改宿主机真实 `config.json`；需用户在宿主机关闭旧版窗口、替换运行 `target/release_stage/release/AgentBox.exe` 后实机体验「账号」页行内编辑与跨标签同步效果。

### Notes
- 改动文件清单：
  - `src/config.rs`：新增 `codex_profile_names`、`validate_codex_profile_display_name`、`CodexAuthProfileInfo::display_name`/`label_with_cfg`、删除引用清理及单元测试
  - `src/quota.rs` & `src/quota/tests.rs`：Codex 档案额度卡片标题使用自定义显示名并补充单元测试
  - `src/ui.rs`：在「账号」页实现行内账号名称编辑与只读邮箱展示，全界面下拉框/弹窗/额度即时同步显示名，并更新/新增 UI 布局与状态回归测试
  - `docs/ARCHITECTURE_AND_GUIDE.md`：补充 Codex 账号自定义显示名称与只读邮箱说明
  - `progress.md`：追加本轮变更、验证输出与回滚说明
- 回滚方式：执行 `git checkout -- src/config.rs src/quota.rs src/quota/tests.rs src/ui.rs docs/ARCHITECTURE_AND_GUIDE.md progress.md`（保留工作区已有未提交的 `AGENTS.md`）；未修改宿主机 `config.json`、`Sandboxie.ini` 或根目录 `AgentBox.exe`。


## 2026-12-20 - Task: 将 `feature/codex-account-display-name`（`138765f`）合并至 `main` 并清理已确认的旧目录与已合并分支

### What was done
- **合并功能**：完成合并前代码审查（0 Blocking、0 Important）后，将 Codex 账号名称行内编辑与只读邮箱改动（6 个文件，不含工作区未提交的 `AGENTS.md`）提交至 `feature/codex-account-display-name`（`138765f`），以 `--no-ff` 无冲突合并入 `main`（合并提交 `b8bdd69`），随后安全删除临时分支 `feature/codex-account-display-name`。
- **清理已确认的旧目录、备份文件与已合并分支**（均经用户明确勾选确认）：
  - 执行 `git worktree prune` 清理悬空 worktree 元数据（`C:\Users\cc\.codex\worktrees\ag-atomic\AgentBox`），并执行 `git worktree remove E:\Projects\AgentBox-native-sandbox` 移除已合入 `main` 且工作区干净的旧 worktree 目录；
  - 使用安全 `git branch -d` 删除 10 个已合入 `main` 的本地历史分支（`codex/fix-antigravity-atomic-save`、`feature/account-quota`、`feature/native-sandbox-engine`、`feature/updater-conflict-cleanup`、`fix/antigravity-auth-isolation`、`fix/code-review-hardening`、`fix/comprehensive-code-review`、`fix/updater-npm-hardlink`、`refactor/no-proxy-less-is-more-ui`、`refactor/simplify-surface-and-harden`），保留 2 个未合并历史分支（`feature/agent-updater`、`fix/zero-tun-no-proxy-injection`）；
  - 删除根目录 3 个旧版可执行文件备份（`AgentBox.old.20261217-205123.exe`、`AgentBox.old.20261220-024501.exe`、`AgentBox.old.20261220-203338.exe`）；
  - 清理整个 `target/` 构建目录（含 `target/release_stage` 424 MB、`target/release` 457 MB、`target/debug` 1.8 GB）。
- **关键文件零触动核验**：`AGENTS.md`、`config.json` 与已部署的最新版根目录 `AgentBox.exe`（`6,073,856` bytes，SHA-256：`2F612D5935AB3505D3420D5AEF33A3BE589A2DEC85AB86178F4D895D7BCE6F3A`）在合并与清理前后 SHA-256 完全一致。

### Testing
- 合并后于 `main`（`b8bdd69`，清理 `target/` 前）执行 `cargo test --offline --quiet`：**241 passed; 0 failed; 0 ignored**（1.91s）。
- 合并后于 `main` 执行 `cargo clippy --offline --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**退出码 0（0 errors, 0 warnings）**。
- 清理后复核 `git worktree list`（仅余主工作区）、`git branch -vv`（仅余 `main` 及 2 个保留的未合并历史分支）、`git status -s`（仅余原有 `M AGENTS.md`）以及 `AGENTS.md` / `config.json` / `AgentBox.exe` SHA-256 均与操作前完全一致。

### Notes
- 改动文件清单：
  - `progress.md`：追加本轮分支合并、验证与旧目录清理记录
- 回滚方式：
  - 代码合并回滚：在 `main` 上执行 `git revert -m 1 b8bdd69` 即可安全撤销本次功能合入而不改写历史；
  - 构建缓存恢复：后续执行 `cargo test` 或 `cargo build --release` 会按需重新生成 `target/`（已删除的旧 worktree 目录、旧 `.exe` 备份文件及已合并分支引用为不可逆本地清理，原提交历史均保留在 `main` 中）。


## 2026-12-21 - Task: 在主分支 `main` 实现开机自启与原生 Windows 系统小托盘（Codex 总指挥 + Helium 开发者集群并行协作）

### What was done
- **多代理指挥与点对点协作闭环**：
  - 由 **Codex 总指挥（`codex-cli 0.179.0` / `gpt-6.3-astra` 只读模式）** 核查仓库及本机锁定依赖源码（提前规避 `egui 0.31.1` 无 `with_minimized` 与 `windows-sys 0.59.0` `WNDCLASSW` 的 GDI 特性门禁），冻结 **IFC v1** 跨模块接口契约与独占文件边界。
  - 启动 3 位 **Helium 开发者（`Gemini Helium (High)`）**——`Dev 1 (win32-tray-autostart)`、`Dev 2 (config-entry)`、`Dev 3 (ui-lifecycle)`——在零文件重叠边界内并行实施，并通过 `send_message` 直接执行点对点 `[CONFIRM]` / `[ACK]` / `[INTERFACE-READY]` / `[HANDOFF]` 与 `MockTrayHandle` 测试替身契约对齐。
  - 经 **Codex 总指挥** 三轮只读审查（首轮发现 4 项 Blocking + 6 项 Important + 2 项 Minor，次轮收口 5 项尾项，第三轮全部核验通过并正式签署放行），最终 **0 Blocking、0 Important**。
- **开机自启（`src/winapi.rs`）**：
  - 实现 `AutostartState`（`Disabled` / `Enabled` / `DisabledByWindows` / `DifferentExecutable` / `UnknownApproval`）、`query_autostart()`、`set_autostart(bool)`，读写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\AgentBox`（`"<exe>" --minimized`，免 UAC，UTF-16 长度 ≤ 260）并**只读** `StartupApproved\Run\AgentBox`（不篡改用户在任务管理器中的禁用决定）。
  - 严格规范化路径并拒绝末尾分隔符、非 ASCII 空白、畸形参数与 `REG_EXPAND_SZ` 外部命令（拒绝覆盖/删除）；处理 `RegQueryValueExW` 0→非 0 扩容重试与写删前复核；前置 `is_in_sandbox()` 硬守卫；`#[cfg(test)]` 完全隔离真实注册表。
- **原生系统小托盘与跨实例唤醒（`src/tray.rs` 新建，零新增第三方依赖）**：
  - 局部 `#[repr(C)] struct TrayWndClassW` + `RegisterClassW` FFI 保持 `Cargo.toml` / `Cargo.lock` 零变化；复用 EXE 内嵌资源 ID `1` 图标（`std::ptr::without_provenance::<u16>(1)`）+ `IDI_APPLICATION` 兜底；隐藏顶层 `WS_OVERLAPPED` 窗口（`AgentBox_TrayWindow_v2`）接收 `TaskbarCreated` 与跨实例 `WM_AGENTBOX_ACTIVATE`。
  - 托盘回调全程共享引用 + `Cell` 消除重入 UB、所有 FFI 回调包 `catch_unwind`；主窗口通过精确标题/PID/GUI 线程绑定并采用 `Arc<MainSubclassState>` `SetWindowSubclass` + `WM_MAIN_TRAY_WAKE` 安全唤醒隐藏窗口及在 GUI 线程投递 `WM_CLOSE` 后才授权退出；支持 `InitHandshake` 超时取消自清理、`set_ready(true)` 先于握手发布、`WaitForSingleObject` OS 线程句柄有界回收、异常销毁统一恢复与退避重试唤醒；左键/双击幂等显示，右键动态菜单（「显示主窗口 / 隐藏到托盘」「退出 AgentBox」）。
- **配置、CLI 入口与生命周期管理（`src/config.rs`、`src/main.rs`、`src/ui.rs`、`docs/ARCHITECTURE_AND_GUIDE.md`）**：
  - `AppConfig` 仅新增 `closeToTray: bool`（默认 `true`，兼容旧配置）；`main.rs` 提取唯一 `APP_WINDOW_TITLE`、支持 `--minimized`（保留 `--` / `--action` / 协议 sink / 沙盒参数边界），二次启动优先调用 `tray::activate_existing_instance()` 唤醒已有实例。
  - `BoxManagerApp` 保持 `initial()` 四参零副作用，三参 `new(cc, cfg_path, start_minimized)` 仅在非沙盒时启用托盘与自启查询；实现完整关闭决策状态机（`写锁保护 > 显式退出 > 本帧新发故障恢复 > 显示/活跃登录保护 > 普通关闭隐藏`）、`on_exit()` 主动清理托盘图标，以及常驻「管理 → 运行选项」卡片（开机自启含 `DisabledByWindows`「移除启动项」、关闭时隐藏到托盘、AG 门禁 CDP 守护）。
  - 同步更新 `docs/ARCHITECTURE_AND_GUIDE.md` 及长期记忆 `.agents/memory/notes/2026-12-21-autostart-native-tray.md`。

### Testing
- `cargo check --offline --locked --bin AgentBox`：**通过（0 errors, 0 warnings）**（验证正式 `#[cfg(not(test))]` Win32 实现）。
- `cargo check --offline --locked --tests`：**通过（0 errors, 0 warnings）**。
- `cargo test --offline --locked --bin AgentBox --quiet`：**313 passed; 0 failed; 0 ignored**（1.91s，较基线 241 新增 **72 项**单测与 UI 回归测试，覆盖自启动命令校验/并发变化、托盘纯逻辑/异常退出/重试唤醒、CLI `--minimized`、配置兼容、以及使用 `MockTrayHandle` 的真实生命周期状态迁移与 `960×650`/`1140×760` 布局零重叠验证）。
- `cargo clippy --offline --locked --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**退出码 0（0 errors, 0 warnings）**。
- `cargo build --offline --locked --release --target-dir target/release_stage --bin AgentBox`：**编译通过（45.23s）**，产物 `target/release_stage/release/AgentBox.exe`（`6,148,096` bytes，SHA-256：`3D71FAFCBF29D4F715F87F91FA7C5D91A9917A047752FEEAB4B23AED7EABB573`）。
- `git diff --check`：**通过**；`git diff -- Cargo.toml Cargo.lock`：**零差异**；`AGENTS.md` 保持用户原有未提交内容零触动。
- **Codex 总指挥复审**：第三轮正式签署通过（0 Blocking、0 Important）。
- **验证缺口说明（需宿主机实机验收）**：生产 Win32 托盘与真实注册表路径在 `#[cfg(not(test))]` 中，需在宿主机替换运行 `target/release_stage/release/AgentBox.exe` 完成实机验收（`--minimized` 首帧无闪现、隐藏态右键退出无残留图标、菜单打开期间退出、Explorer 重启重建、`HKCU\...\Run` 开关与任务管理器禁用状态同步、二次双击唤起、忙时/更新部署中拒绝退出与沙盒内零宿主机副作用）。

### Notes
- 改动文件清单：
  - `src/tray.rs`（新建）：原生 Win32 系统托盘线程、隐藏顶层窗口、动态中文菜单、主窗口 subclass 唤醒、跨实例激活、有界线程回收与 14 项单元测试/`MockTrayHandle`
  - `src/winapi.rs`：新增 `AutostartState`、`query_autostart`、`set_autostart`、路径规范化、`StartupApproved` 只读解析、并发复核及 21 项单元测试
  - `src/config.rs`：新增 `close_to_tray`（`closeToTray` 默认 `true`）及 5 项配置兼容单测
  - `src/main.rs`：声明 `mod tray`、提取 `APP_WINDOW_TITLE`、新增 `--minimized`、单实例跨进程唤醒与 7 项 CLI 单测
  - `src/ui.rs`：接入托盘生命周期状态机、关闭拦截与写锁保护、`on_exit()` 清理、常驻「运行选项」卡片（开机自启与关闭进托盘）及 25 项生命周期/UI 布局回归测试
  - `docs/ARCHITECTURE_AND_GUIDE.md`：更新模块说明、常驻「运行选项」描述及开机自启/系统托盘完整说明
  - `.agents/memory/notes/2026-12-21-autostart-native-tray.md` & `.agents/memory/INDEX.md`：沉淀长期 Win32/`eframe`/`winit` 架构约束
  - `progress.md`：追加本轮实现、Codex 审查闭环与验证证据
- 回滚方式：未提交前执行 `git checkout -- src/winapi.rs src/config.rs src/main.rs src/ui.rs docs/ARCHITECTURE_AND_GUIDE.md progress.md .agents/memory/INDEX.md` 并删除 `src/tray.rs` 与 `.agents/memory/notes/2026-12-21-autostart-native-tray.md`（保留用户未提交的 `AGENTS.md`）；未改动 `Cargo.toml`、`Cargo.lock`、`config.json`、宿主机注册表或根目录 `AgentBox.exe`。


## 2026-12-24 - Task: 将 `feature/autostart-native-tray`（`69c82d8`）合并至 `main`

### What was done
- 将经 Codex 总指挥三轮复审签署通过的「开机自启 + 原生系统小托盘」9 个文件改动提交至 `feature/autostart-native-tray`（`69c82d8`），以 `--no-ff` 无冲突合并入 `main`（合并提交 `8d6bece`），并安全删除临时分支 `feature/autostart-native-tray`。
- 全程保留用户既有未提交修改 [AGENTS.md](file:///e:/Projects/AgentBox/AGENTS.md) 未作触动（SHA-256 前后一致：`61AF4C93CC4B8A51DE9622D0D1D628AB39CC0C524FE212B4B1C9B2698AAE8C54`）。

### Testing
- 合并后于 `main`（`8d6bece`）执行 `cargo test --offline --locked --bin AgentBox --quiet`：**313 passed; 0 failed; 0 ignored**（2.11s）。

### Notes
- 改动文件清单：
  - `progress.md`：追加 `feature/autostart-native-tray` 合入 `main` 记录
- 回滚方式：在 `main` 上执行 `git revert -m 1 8d6bece` 即可安全撤销本次功能合并而不改写历史。


## 2026-12-24 - Task: 工作台 CLI 新增 `agy` 入口并优先使用 Windows Terminal + Zsh 启动隔离终端（分支 `feature/agy-cli-wt-zsh`）

### What was done
- 在 `ANTIGRAVITY_TARGETS` 新增 `agy_cli`（「Antigravity CLI (终端)」，`short_tag: "AGY"`，`TargetKind::TerminalCli`，`process_names: &["agy.exe"]`），自动探测顺序为 `%USERPROFILE%\AppData\Local\agy\bin\agy.exe` → `%USERPROFILE%\.gemini\bin\agy.exe` → `PATH`，并同步纳入 `antigravity_launch_isolation` 认证隔断范围与更新预设目标计数断言（8 → 9）。
- 将 `TargetKind::TerminalCli` 启动方式升级为优先动态探测本机 Windows Terminal（`wt.exe`）+ 默认优化后的 Zsh profile（读取 WT packaged/unpackaged `settings.json` 中的 `defaultProfile`，或回退解析 `PATH` 中的 `zsh.cmd` / `zsh.exe`），零硬编码盘符、零新增第三方依赖。
- 严格安全与隔离设计：强制传 `-w new` 避免 `windowingBehavior: "useExisting"` 附着到宿主机已有 WT 窗口；显式忽略 WT profile 中的 `elevate: true` 防止触发 UAC 提权；通过 `--title "[<box>] <tag>" --suppressApplicationTitle` 保留沙盒标识；采用无引号/无分号的 `source <(base64 -d <<< <B64>)` 执行 LF 脚本，避免 `wt.exe` 分号拆分命令与 shell 注入；WT 或 Zsh 不可用时自动无损回退 `powershell.exe -NoExit -EncodedCommand`。
- 测试与修复：在 `wt_zsh_profile_wrapper_parsing_and_safe_args` 首轮失败中捕获并修复 `is_zsh_basename` 误把环境变量赋值 `ZDOTDIR=/x/config/zsh` 识别为 `zsh` 可执行文件的 Bug（新增 `is_env_assignment` 过滤，并同时避免 `zsh.cmd` 中的 `set ZDOTDIR=...` 行被误判）。
- 同步更新 `README.md` 与 `docs/ARCHITECTURE_AND_GUIDE.md` 中 CLI 终端启动与 9 个内置程序说明，保留 `AGENTS.md`（SHA-256 `61AF4C93CC4B8A51DE9622D0D1D628AB39CC0C524FE212B4B1C9B2698AAE8C54`）与 `Cargo.toml`/`Cargo.lock` 零改动。

### Testing
- `cargo check --offline --locked --bin AgentBox`：**通过（exit 0，0 warnings）**。
- `cargo check --offline --locked --tests`：**通过（exit 0，0 warnings）**。
- `cargo test --offline --locked --bin AgentBox --quiet`：**315 passed; 0 failed; 0 ignored**（2.05s；含新增 `agy_cli_preset_target_detection_and_isolation_plan`、`wt_zsh_profile_wrapper_parsing_and_safe_args` 与既有 `960×650`/`1140×760` UI 布局无重叠校验）。
- `cargo clippy --offline --locked --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**通过（exit 0）**。
- `git diff --check`：**通过（exit 0）**；`git diff -- Cargo.toml Cargo.lock`：**零差异**。
- `cargo build --offline --locked --release --target-dir target/release_stage --bin AgentBox`：**通过（50.74s）**，产物 `target/release_stage/release/AgentBox.exe`（`6,171,136` bytes，SHA-256：`732E95CDF1E1CCF36439525E0D6E6DB3BA52DF4B5645680CEAA6D7AA43F86325`）。
- **验证缺口说明（需宿主机实机验收）**：当前会话运行在 Sandboxie 沙盒（`maquisnoeleen`）内，无法安全在宿主机弹出真实 GUI 窗口完成端到端渲染测试。需在宿主机替换/运行 `target/release_stage/release/AgentBox.exe` 后实测：① 工作台 CLI 区出现 `Antigravity CLI (终端)`（AGY）且无重叠；② 点击启动弹出**独立新窗口**的 Windows Terminal + 优化后 Zsh（Starship/主题正常、无 UAC 提权弹窗、未附着宿主机已有 WT 窗口）；③ `agy` 正常启动且 `which agy` 命中，`exit` 退出 `agy` 后仍停留在交互式 Zsh 会话且保留工作目录；④ 启动 `codex`/`claude`/`gemini` 终端同样走 WT + Zsh 且无 AgentBox 注入的代理环境变量。

### Notes
- 改动文件清单：
  - `src/agents.rs`：更新 `TargetKind::TerminalCli` 注释，在 `ANTIGRAVITY_TARGETS` 新增 `agy_cli` 目标及路径自动探测。
  - `src/sandboxie.rs`：将 `agy_cli` 纳入 `antigravity_launch_isolation`；新增 WT `settings.json` / `zsh.cmd` / `zsh.exe` 动态解析、`is_env_assignment` 过滤、MSYS POSIX 路径转换、无分号/无引号 `build_wt_zsh_target_args`、WT+Zsh 优先及 PowerShell 回退启动逻辑，并新增 2 项单元测试。
  - `src/updater/tests.rs`：更新预设目标总数断言（8 → 9）及 `get_target_spec("agy_cli").is_some()` 断言。
  - `README.md` & `docs/ARCHITECTURE_AND_GUIDE.md`：同步 CLI 终端优先 WT+Zsh（含 `agy_cli`、`-w new`、忽略 `elevate`、PowerShell 回退）说明。
  - `progress.md`：追加本轮实现、Bug 修复、验证结果与宿主机验收缺口记录。
- 回滚方式：未合并前可直接切回 `main`（`git checkout main`）；合并后可通过 `git revert` 撤销本分支提交；未改动根目录 `AgentBox.exe`、`Cargo.toml`、`Cargo.lock` 或用户未提交的 `AGENTS.md`。


## 2026-12-24 - Task: 修复沙盒内 MSIX `wt.exe` 执行别名启动失败，改为跳过 `\WindowsApps\` 并直接启动优化后的 Zsh（分支 `feature/agy-cli-wt-zsh`）

### What was done
- 定位根因：本机 `C:\Users\cc\AppData\Local\Microsoft\WindowsApps\wt.exe` 为 0 字节 Microsoft Store / MSIX 执行别名（`IO_REPARSE_TAG_APPEXECLINK`），在 Sandboxie 内通过 `CreateProcess` 直接启动别名报 `The file cannot be accessed by the system`，直接启动包内真实 `wt.exe` / `WindowsTerminal.exe` 报 `Access is denied`。
- 重构启动解析器为 `CliTerminalLaunch::{WtZsh, DirectZsh}`（`resolve_cli_terminal_launcher`）：
  - 始终优先从 WT `settings.json`（或 `PATH` 中的 `zsh.cmd`/`zsh.exe`）提取优化后的 Zsh 启动配置（`MSYSTEM`、`ZDOTDIR`、`CHERE_INVOKING`、`MSYS2_PATH_TYPE` 等）；
  - 新增 `is_windowsapps_path` 与 `find_unpackaged_wt_in_paths`，遍历全部 `PATH` 条目并跳过 `\WindowsApps\` 下的 MSIX 别名（且不放入受 `ClosedFilePath` 保护的 `%LocalAppData%\AgentBox\` 目录）；
  - 存在非打包便携版 `wt.exe` 时走独立 WT 窗口（`-w new`，忽略 `elevate`）；仅存在 MSIX 版 `wt.exe` 时直接用原生控制台启动 `env.exe` / `zsh.exe`（经共用 `build_zsh_bootstrap_cmd` 生成无引号/无分号脚本，并以 OSC 0 序列设置 `[<box>] <tag>` 标题）；无 Zsh 时继续回退 PowerShell。
- 同步更新 `README.md`、`docs/ARCHITECTURE_AND_GUIDE.md`，保留 `AGENTS.md`（SHA-256 不变）、`Cargo.toml`、`Cargo.lock` 零改动。

### Testing
- `cargo check --offline --locked --bin AgentBox`：**通过（exit 0，0 warnings）**。
- `cargo check --offline --locked --tests`：**通过（exit 0，0 warnings）**。
- `cargo test --offline --locked --bin AgentBox --quiet`：**315 passed; 0 failed; 0 ignored**（1.94s；`wt_zsh_profile_wrapper_parsing_and_safe_args` 新增 `build_direct_zsh_target_args`、`is_windowsapps_path` 与 `find_unpackaged_wt_in_paths` 跳过 MSIX 别名断言）。
- `cargo clippy --offline --locked --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**通过（exit 0）**。
- `git diff --check`：**通过（exit 0）**。
- `cargo build --offline --locked --release --target-dir target/release_stage --bin AgentBox`：**通过（44.75s）**，产物 `target/release_stage/release/AgentBox.exe`（`6,175,232` bytes，SHA-256：`381903146642589B91969ACB6CE5C8881F8F084828FBD1793C85452D9429BCF1`）。
- **验证缺口说明**：未覆盖运行中的根目录 `AgentBox.exe`；需用户在宿主机关闭旧 `AgentBox.exe` 后替换为上述新产物实测点击 `AGY` / `Codex` / `Claude` / `Gemini` CLI 按钮是否正常弹出优化后的 Zsh 控制台（以及后续将官方便携版 Windows Terminal zip 解压加入 `PATH` 后自动切换为 WT 窗口）。

### Notes
- 改动文件清单：
  - `src/sandboxie.rs`：新增 `CliTerminalLaunch`、`is_windowsapps_path`、`find_unpackaged_wt_in_paths`、`resolve_zsh_launcher`、`resolve_cli_terminal_launcher`、`build_zsh_bootstrap_cmd`、`build_direct_zsh_target_args`，更新 `launch_target_in_box` 与单元测试。
  - `README.md` & `docs/ARCHITECTURE_AND_GUIDE.md`：同步跳过 MSIX `\WindowsApps\wt.exe`、支持非打包便携版 WT、直接控制台 Zsh 与 PowerShell 回退说明。
  - `progress.md`：追加本轮根因修复与验证记录。
- 回滚方式：可通过 `git revert <commit_sha>` 撤销本提交；未改动 `AGENTS.md`、`Cargo.toml`、`Cargo.lock` 或正在运行的根目录 `AgentBox.exe`。


## 2026-12-24 - Task: 修复便携版 WT 启动参数引号拆分导致的 `0x80070002`（改用自删除引导脚本 + `--` 分隔符，分支 `feature/agy-cli-wt-zsh`）

### What was done
- 确认便携版 `E:\Env\WindowsTerminal\wt.exe` 已可在沙盒内成功拉起并显示报错；定位 `0x80070002` 根因为 `wt.exe` 将 `-c "source <(base64 -d <<< <B64>)"` 拆断为 `"E:\Env\msys64\usr\bin\env.exe ... -c source" <(base64 -d <<< ...)`，误将整段前缀当成可执行文件名。
- 将 `WtZsh` 与 `DirectZsh` 启动方式重构为「沙盒临时目录一次性自删除 `.sh` 引导脚本 + 显式 `--` 参数分隔」：
  - 新增 `write_cli_bootstrap_script`：在 `<box_user>\AppData\Local\Temp\` 写入唯一 `.sh` 脚本（校验 `box_user` 至 `Temp` 无重解析点），首行 `rm -f -- '<script_posix>' 2>/dev/null || true` 在进入 CLI 前即刻自清理；
  - 新增 `bootstrap_prefix_args`：仅在引导执行阶段移除 `zsh` 后的 `-i` 标志以避免 `.zshrc` 双重加载（退出 CLI 后仍经 `exec '<zsh_bin>' -l -i` 进入完整交互式优化版 Zsh）；
  - `build_wt_zsh_target_args` 显式增加 `--` 分隔 WT 选项与目标命令，尾部仅传无 `-c`/无引号/无 `<`/无 `;` 的纯脚本路径。

### Testing
- `cargo check --offline --locked --bin AgentBox`：**通过（exit 0，0 warnings）**。
- `cargo check --offline --locked --tests`：**通过（exit 0，0 warnings）**。
- `cargo test --offline --locked --bin AgentBox --quiet`：**315 passed; 0 failed; 0 ignored**（1.97s；更新 `wt_zsh_profile_wrapper_parsing_and_safe_args` 断言 `--` 分隔符、无 `-c`/`-i`、无引号/无 `<`/无 `;`、首行自删除 `rm -f` 与 `exec ... -l -i`）。
- `cargo clippy --offline --locked --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**通过（exit 0）**。
- `git diff --check`：**通过（exit 0）**。
- `cargo build --offline --locked --release --target-dir target/release_stage --bin AgentBox`：**通过（46.43s）**，产物 `target/release_stage/release/AgentBox.exe`（`6,185,472` bytes，SHA-256：`6000E84E1EDA481DEA44FAE850331F2640911FFB9AFEA5E26D4A17682D8A352D`）。
- 沙盒内已通过 `env.exe ... /usr/bin/zsh -l -i <script.sh>` 实测自删除脚本执行（`exit=0`, `still_exists=False`）；待用户在宿主机替换根目录 `AgentBox.exe` 后实测点击 `Codex`/`AGY` 按钮验证便携版 WT 窗口直接启动。

### Notes
- 改动文件清单：
  - `src/sandboxie.rs`：新增 `bootstrap_prefix_args`、`build_zsh_bootstrap_script`、`write_cli_bootstrap_script`，更新 `build_wt_zsh_target_args`（加 `--` 传纯路径）、`build_direct_zsh_target_args`、`launch_target_in_box` 与单元测试。
  - `progress.md`：追加本轮 `0x80070002` 修复与验证记录。
- 回滚方式：可通过 `git revert <commit_sha>` 回退本提交；未改动 `AGENTS.md`、`Cargo.toml`、`Cargo.lock` 或运行中的根目录 `AgentBox.exe`。


## 2026-12-24 - Task: 依据 Codex 只读分析修复 WT 提权前缀匹配二次包裹（WT #12597）与 CLI 引导脚本可见性冲突（分支 `feature/agy-cli-wt-zsh`）

### What was done
- **Codex（`gpt-6.3-astra`，`high`）只读分析锁定两个独立根因**：
  1. **WT 自动匹配 `elevate: true` Zsh Profile 触发 `elevate-shim.exe` 二次包裹（WT #12597）**：AgentBox 虽在解析配置时忽略了 `elevate: true`，但未向 `wt.exe` 传 `-p <non_elevated_guid>`，WT 的 `GetProfileForArgs` 按最长命令前缀命中了 Zsh Profile，触发提权转发并生成 `-- "{}"` 二次双引号包裹，将整段命令变成单个 `argv[0]` 导致 `0x80070002`。
  2. **引导脚本写入与读取路径冲突**：`OpenPipePath=C:\` 全盘直通下缺乏 `WriteFilePath=%LocalAppData%\Temp\agentbox_cli_*.sh`，AgentBox 写入 `box_user\AppData\Local\Temp\`，而沙盒内 `zsh` 读取宿主机 `/c/Users/.../AppData/Local/Temp/`。
- **修复落地（`src/sandboxie.rs`）**：
  - 新增 `CLI_BOOTSTRAP_WRITE_PATH = r"%LocalAppData%\Temp\agentbox_cli_*.sh"` 并纳入 `required_write_paths`（自动触发 UI「待同步」提醒，同步后精确隔离引导脚本且不干扰其他 Temp 文件）；
  - 新增 `parse_non_elevated_wt_profile_guid`（零硬编码 GUID，遵守 `profiles.defaults.elevate` 继承语义，优先选择非提权 `cmd.exe` Profile，否则回退首个非提权 Profile）；
  - 新增 `wt_settings_json_candidates`（优先读取便携版 `.portable` 旁的 `settings\settings.json`，其次 unpackaged 与 packaged Store 路径）与 `resolve_non_elevated_wt_profile_guid`；
  - 更新 `CliTerminalLaunch::WtZsh` 必须携带 `profile_guid`（无非提权 Profile 时安全回退 `DirectZsh`）；
  - 更新 `build_wt_zsh_target_args` 为 `-w new new-tab -p <profile_guid> -d <workdir> --title <title> --suppressApplicationTitle -- <exe> <prefix_args_without_i...> <script_posix>`。

### Testing
- `cargo check --offline --locked --bin AgentBox`：**通过（exit 0，0 warnings）**。
- `cargo check --offline --locked --tests`：**通过（exit 0，0 warnings）**。
- `cargo test --offline --locked --bin AgentBox --quiet`：**315 passed; 0 failed; 0 ignored**（2.06s；已覆盖 `parse_non_elevated_wt_profile_guid`、`profiles.defaults.elevate` 继承、`new-tab -p` 参数顺序与 `CLI_BOOTSTRAP_WRITE_PATH` 规则断言）。
- `cargo clippy --offline --locked --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**通过（exit 0）**。
- `git diff --check`：**通过（exit 0）**。
- `cargo build --offline --locked --release --target-dir target/release_stage --bin AgentBox`：**通过（43.63s）**，产物 `target/release_stage/release/AgentBox.exe`（`6,192,128` bytes，SHA-256：`6781863D51433F71E1A7DCF19E408FE541B7185AC03FAD1C52823C839A234384`）。
- **验证缺口说明（宿主机必做两步）**：需在宿主机替换根目录 `AgentBox.exe` 后：① **先点一次「同步配置」**（将 `WriteFilePath=%LocalAppData%\Temp\agentbox_cli_*.sh` 写入并重载 `Sandboxie.ini`）；② 再点击 `Codex`/`AGY` 按钮实测便携版 WT 直接打开目标 CLI 且退出后保留交互式 Zsh。

### Notes
- 改动文件清单：
  - `src/sandboxie.rs`：新增 `CLI_BOOTSTRAP_WRITE_PATH`、`parse_non_elevated_wt_profile_guid`、`wt_settings_json_candidates`、`resolve_non_elevated_wt_profile_guid`，更新 `CliTerminalLaunch`、`resolve_zsh_launcher`、`resolve_cli_terminal_launcher`、`build_wt_zsh_target_args`、`launch_target_in_box` 与单元测试。
  - `progress.md`：追加 Codex 根因分析与修复记录。
- 回滚方式：可通过 `git revert <commit_sha>` 回退本提交；未改动 `AGENTS.md`、`Cargo.toml`、`Cargo.lock` 或用户 WT `settings.json`。


## 2026-12-24 - Task: 宿主机验收通过（`agy` 与 `codex --no-daemon` 均正常）并自动为 `codex_cli` 适配 `--no-daemon`（分支 `feature/agy-cli-wt-zsh`）

### What was done
- 用户实机验证确认：便携版 Windows Terminal + 优化版 Zsh 内，`agy` CLI 启动正常，`codex --no-daemon` 运行正常。
- 针对 `codex-cli 0.180.0` 因 `C:\Users\cc\.codex` 携带可继承 `CodexSandboxUsers:(OI)(CI)(RX)` ACE 而触发 `app-server-daemon: path is not private to the current user` 的问题，在 `build_zsh_bootstrap_script` 中新增 `prefer_codex_no_daemon` 参数（仅 `codex_cli` 开启）：运行时探测 `'<cli>' --help 2>/dev/null | command grep -q -- '--no-daemon'`，支持则自动传 `--no-daemon`，不支持则自动回退无参启动（零宿主机 ACL 改动、兼容旧版 Codex CLI）。

### Testing
- MSYS2 Zsh 实测探测脚本：`DETECTED_NO_DAEMON`（`exit=0`）。
- `cargo check --offline --locked --bin AgentBox`：**通过（exit 0，0 warnings）**。
- `cargo check --offline --locked --tests`：**通过（exit 0，0 warnings）**。
- `cargo test --offline --locked --bin AgentBox --quiet`：**315 passed; 0 failed; 0 ignored**（2.04s；新增 `script_codex` 断言并确认 `agy_cli` 不附加 `--no-daemon`）。
- `cargo clippy --offline --locked --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**通过（exit 0）**。
- `git diff --check`：**通过（exit 0）**。
- `cargo build --offline --locked --release --target-dir target/release_stage --bin AgentBox`：**通过（44.42s）**，产物 `target/release_stage/release/AgentBox.exe`（`6,192,640` bytes，SHA-256：`65AB96E6C622C0C00CCC5F1B0225D9D6C1FC0EE9F3C0EDC94CEA1FAD223327DE`）。

### Notes
- 改动文件清单：
  - `src/sandboxie.rs`：在 `build_zsh_bootstrap_script` 新增 `prefer_codex_no_daemon` 自动探测逻辑，仅对 `codex_cli` 启用并补充单元测试。
  - `progress.md`：追加宿主机验收结果与 `--no-daemon` 自动适配记录。
- 回滚方式：可通过 `git revert <commit_sha>` 回退本提交；未改动 `AGENTS.md`、`Cargo.toml`、`Cargo.lock` 或宿主机 ACL。


## 2026-12-24 - Task: 新增可配置的 CLI 默认工作目录（`cliWorkdir`，分支 `feature/agy-cli-wt-zsh`）

### What was done
- 在 `AppConfig`（`src/config.rs`）新增可选字段 `cliWorkdir`（`cli_workdir: String`，默认为空且为空时不写入 `config.json`，完全向后兼容旧配置）。
- 更新 `AppConfig::default_cli_workdir()`：配置了有效且存在的自定义目录时优先使用，为空或目录不存在/临时不可达时自动回退至 `user_home`（再兜底 `"."`）。
- 在 `src/ui.rs` 的「管理 → 基础路径」新增 **「CLI 默认工作目录」** 输入框（提示「留空则默认使用用户主目录」）、`浏览…` 文件夹选择器与保存前目录存在性校验；登录占用期间仍允许修改（不影响 `Sandboxie.ini` 或沙盒安全隔离规则），保存后立即对新启动的 WT+Zsh / DirectZsh / PowerShell CLI 终端生效。

### Testing
- `cargo check --offline --locked --bin AgentBox`：**通过（exit 0，0 warnings）**。
- `cargo check --offline --locked --tests`：**通过（exit 0，0 warnings）**。
- `cargo test --offline --locked --bin AgentBox --quiet`：**316 passed; 0 failed; 0 ignored**（1.91s；含新增 `cli_workdir_uses_custom_and_falls_back_when_missing` 及既有 `960×650`/`1140×760` 全页布局无重叠校验）。
- `cargo clippy --offline --locked --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**通过（exit 0）**。
- `git diff --check`：**通过（exit 0）**。
- `cargo build --offline --locked --release --target-dir target/release_stage --bin AgentBox`：**通过（47.55s）**，产物 `target/release_stage/release/AgentBox.exe`（`6,200,320` bytes，SHA-256：`BC439899029344E7EA80BD43ADB3663A25F97FD8A90566A6CD062149AC56EA73`）。

### Notes
- 改动文件清单：
  - `src/config.rs`：新增 `cli_workdir`（`cliWorkdir`）、更新 `default_cli_workdir()` 并新增单元测试。
  - `src/ui.rs`：新增 `path_cli_workdir` 状态同步及「管理 → 基础路径 → CLI 默认工作目录」输入、浏览与保存校验。
  - `progress.md`：追加本轮改动与验证记录。
- 回滚方式：可通过 `git revert <commit_sha>` 回退本提交；未改动 `AGENTS.md`、`Cargo.toml`、`Cargo.lock` 或用户运行中的 `config.json`。


## 2026-12-24 - Task: 将 CLI 启动目录改为按沙盒独立设置（`boxCliWorkdirs`，分支 `feature/agy-cli-wt-zsh`）

### What was done
- 将上一轮的全局 `cliWorkdir` 替换为按沙盒独立映射 `boxCliWorkdirs: HashMap<String, String>`（`src/config.rs`，为空时不写入 `config.json`）：
  - 新增 `get_box_cli_workdir`、`set_box_cli_workdir`、`cli_workdir_for_box`（大小写不敏感、跳过内部临时登录沙盒、目录失效时自动回退至 `user_home`）；
  - 在 `rename_managed_box` / `remove_managed_box` 中同步迁移与清理对应映射。
- 更新 `src/sandboxie.rs` `launch_target_in_box` 调用 `cfg.cli_workdir_for_box(box_name)`。
- 更新 `src/ui.rs`：移除「管理 → 基础路径」中的全局 CLI 目录项（恢复原有 3 行），在 **「工作台 → 当前沙盒 → 工具启动」** 下方新增 **「CLI 目录」** 行（留空提示「默认用户主目录」、`浏览…` 选择目录、`保存` 校验目录存在性后独立落盘，切盒与保存后自动同步）。

### Testing
- `cargo check --offline --locked --bin AgentBox`：**通过（exit 0，0 warnings）**。
- `cargo check --offline --locked --tests`：**通过（exit 0，0 warnings）**。
- `cargo test --offline --locked --bin AgentBox --quiet`：**316 passed; 0 failed; 0 ignored**（1.93s；新增 `box_cli_workdir_is_per_sandbox_and_cleans_up_on_rename_remove`，并扩展 `workbench_controls_fit_both_window_sizes` 验证 `960×650`/`1140×760` 下新增控件无重叠无溢出）。
- `cargo clippy --offline --locked --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**通过（exit 0）**。
- `git diff --check`：**通过（exit 0）**。
- `cargo build --offline --locked --release --target-dir target/release_stage --bin AgentBox`：**通过（47.50s）**，产物 `target/release_stage/release/AgentBox.exe`（`6,209,024` bytes，SHA-256：`87087C68524EDE3F27D2F7DC18664CFC6BBF641D82F4F89DC875FABB55CB12BC`）。

### Notes
- 改动文件清单：
  - `src/config.rs`：以 `box_cli_workdirs`（`boxCliWorkdirs`）替换 `cli_workdir`，补充增改删/重命名迁移与 `cli_workdir_for_box` 及单元测试。
  - `src/sandboxie.rs`：`launch_target_in_box` 改用 `cfg.cli_workdir_for_box(box_name)`。
  - `src/ui.rs`：移除全局路径行，在工作台「工具启动」区新增沙盒级「CLI 目录」输入、`浏览…`、`保存` 与布局回归断言。
  - `progress.md`：追加本轮改动与验证记录。
- 回滚方式：可通过 `git revert <commit_sha>` 回退本提交；未改动 `AGENTS.md`、`Cargo.toml`、`Cargo.lock` 或用户运行中的 `config.json`。

## 2026-12-24 - Task: 修复 feature/agy-cli-wt-zsh 启动隔离与工作目录审查项

### What was done
- 完成 B1–B4、I1–I9 和指定小项的修复补丁，限制启动环境、按发行版选择非提权配置、检查终端参数，并在写脚本前验证隔离规则、独占创建和失败清理。
- CLI 目录改为后台校验和保存，按沙盒去重，刷新保留草稿。补充 AGY 隔离、终端回退与目录生命周期回归测试。
- 工作区的 src/ 和 docs/ 返回 EPERM，提权请求返回 approval request failed。README 与本记录直接更新，另四个文件通过仓库根目录的 cli-review.patch 交付，尚需在可写工作区执行 `git apply --whitespace=error cli-review.patch`。

### Testing
- Cargo 在调用 rustc -vV 时失败。使用现有 target/debug/deps 的依赖和 rustc --edition 2024 -Dwarnings 编译修复副本，生产代码元数据检查与测试编译均通过。运行 CLI、WT、Zsh、AGY、目录、绑定及工作台布局相关的 18 项定向测试，18 通过，306 未选中。
- MSYS2 Zsh 单独验证完整选项、前后缀误匹配、探测失败和缺失 grep 共 5 种情况均通过。运行时提示受限令牌警告，退出码为 0。
- `git apply --check --whitespace=error cli-review.patch` 通过。在临时副本应用后逐文件 cmp 与测试副本一致，反向应用检查通过。未运行完整 Cargo 套件、Clippy、发布构建或真实沙盒启动。

### Notes
- `src/sandboxie.rs`（补丁）加固 Zsh 和 PowerShell 启动、脚本生命周期与 WT 参数选择，补充隔离测试。
- `src/config.rs`（补丁）检查绝对路径并按沙盒名处理重复键、重命名与清空。
- `src/ui.rs`（补丁）复用后台任务保存目录，刷新时保留草稿，恢复原基础路径控件排版。
- `docs/ARCHITECTURE_AND_GUIDE.md`（补丁）说明配置、同步要求及回退条件。
- `README.md` 补充工作台操作与首次启动说明。
- `progress.md` 追加本轮实施、验证和交付状态。
- `cli-review.patch` 为前四项的交付补丁，不纳入源码提交。
- 回滚点为分支原提交 `16f9b62`。补丁应用后可执行 `git apply -R cli-review.patch` 撤销四个文件的变更，README 可按上述回滚点恢复，保留历史日志。


## 2026-12-24 - Task: 复审收口（`B1`–`B4`、`I1`–`I9`、`N1`–`N2` 全部闭环，分支 `feature/agy-cli-wt-zsh`）

### What was done
- 按 Codex 多轮只读复审意见完成最终收口（保留 `AGENTS.md`、`Cargo.toml`、`Cargo.lock`、`config.json` 零改动）：
  - **B1**：WT `environment` 阻断 `CODEX_HOME`/`USERPROFILE`/`HOME`/代理覆盖；Zsh 与 PowerShell 均对 `codex_cli` 显式绑定 `<user_home>\.codex`。
  - **B2**：`lock_cli_temp_dir` 使用 `FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES` + 省略 `FILE_SHARE_DELETE`，锁定句柄随 `PendingCliScript` 保持至启动提交完成；目标文件启用 `FILE_FLAG_OPEN_REPARSE_POINT` + `create_new(true)` + `sync_all()`；单测清空目录后显式断言 `ERROR_SHARING_VIOLATION (32)` 通过。
  - **B3**：`resolve_wt_settings_for_exe` 改为读取真实 `LOCALAPPDATA` 环境变量，拒绝存在提权或受限环境变量冲突的重复 GUID。
  - **I3 / N2**：`cleanup_stale_cli_scripts` 新增 `is_generated_cli_script_name` 严格限定 32 位十六进制随机名后再截断 64 条，避免误删非本程序脚本或被无关文件挡住清理。
  - **I5**：后台刷新外部变更 `boxCliWorkdirs` 时保留用户未保存草稿，并在状态栏提示「保存将覆盖最新值」。
  - **I7**：`inner_zsh_exists` 补齐裸名/相对 `zsh` 可执行文件存在性校验，防止失效候选阻断后续查找。
  - **N1**：恢复 Store 版 WT `settings.json` 仅作 `DirectZsh` Zsh 启动参数回退，绝不借用其 GUID。

### Testing
- `cargo check --offline --locked --bin AgentBox`：**通过（exit 0，0 warnings）**。
- `cargo check --offline --locked --tests`：**通过（exit 0，0 warnings）**。
- `cargo test --offline --locked --bin AgentBox --quiet cli_bootstrap_script_exclusive_creation_and_reparse_checks`：**1 passed; 0 failed**（0.24s，含 `ERROR_SHARING_VIOLATION (32)` 显式断言）。
- `cargo test --offline --locked --bin AgentBox --quiet`：**324 passed; 0 failed; 0 ignored**（2.06s）。
- `cargo clippy --offline --locked --all-targets --quiet -- -A clippy::collapsible_if -A clippy::field_reassign_with_default -A clippy::manual_find -D warnings`：**通过（exit 0）**。
- `git diff --check -- README.md docs/ARCHITECTURE_AND_GUIDE.md src/config.rs src/sandboxie.rs src/ui.rs progress.md`：**通过（exit 0）**。
- `cargo build --offline --locked --release --target-dir target/release_stage --bin AgentBox`：**通过（44.50s，生产代码与构建产物一致）**，`target/release_stage/release/AgentBox.exe`（`6,236,160` bytes，SHA-256：`DE42B1EEABDC96F4BBEC056ACFFB3F8E07BBDAFE3B6B179F1DC6845C4B5F35F1`）。
- Codex 五轮只读审查结果：`B1`–`B4`、`I1`–`I9`、`N1`、`N2` 生产代码均已闭环（第 5 轮仅提示单测前序硬链接清理，现已按意见补齐并通过 `ERROR_SHARING_VIOLATION (32)` 断言）。

### Notes
- 改动文件清单：
  - `src/config.rs`、`src/sandboxie.rs`、`src/ui.rs`、`README.md`、`docs/ARCHITECTURE_AND_GUIDE.md`、`progress.md`。
- 回滚方式：可通过 `git revert <commit_sha>` 撤销本轮审查修复提交；`AGENTS.md` 保持用户原有未提交内容（SHA-256 `61AF4C93CC4B8A51DE9622D0D1D628AB39CC0C524FE212B4B1C9B2698AAE8C54`）。
