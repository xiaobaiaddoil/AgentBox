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
