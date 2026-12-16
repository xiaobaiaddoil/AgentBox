# 2026-12-16 - 彻底移除代理功能与 Less-is-More 三标签页极简 UI 重构

## 背景与决策
- 用户宿主机与沙盒流量已由外部全局软件统一接管，AgentBox 不再关注、探测、配置或注入任何本地中继或宿主机代理设置。
- 原 4 标签页界面中卡片堆叠过多、4 种账号添加方式平铺、存在重复矩阵且全部 6 个 Agent 预设与低频设置默认展开，造成操作信息噪音过重；按 Less-is-More 原则重构为 3 标签页极简交互，并委派 Codex（`gpt-6.3-astra`，`high` 思考度）完成架构设计与分阶段代码实现。

## 关键架构约定（后续改动必须遵守）
1. **零代理边界（Zero Proxy Config）**：
   - `AppConfig` 不再包含 `enable_local_relay` / `local_relay_port`；借助 `serde` 默认忽略未知字段特性，旧版 `config.json` 读取无损且再次保存后自动剔除遗留字段。
   - `src/winapi.rs`、`src/sandboxie.rs`、`src/main.rs` 全链路不读取宿主机 WinINET 代理、不探测中继端口、不写 RegHive `ProxyEnable`/`ProxyServer`/`ManagedRelayActive`，也不向 GUI/CLI/`codex login`/逃逸 Chrome 注入任何代理环境变量或启动参数。
   - 保留 `AGENTBOX_REG_KEY = r"Software\AgentBox"` 供 `BoundChromeExe` / `BoundChromeProfile` 使用；`prepare-box-in-box` 保留 `PREPARE_BIT_CHROME_FAILED = 1 << 1` 与 `PREPARE_BIT_WINCRED_FAILED = 1 << 2` 位值不变（原 bit 0 为已移除的代理位，保持位掩码兼容）。
2. **三标签页 Less-is-More 信息架构（`src/ui.rs`）**：
   - **工作台（`Launch`）**：左侧固定 236px 沙盒列表 + 右侧当前沙盒操作面板（状态、`更多 ▾` 菜单、Chrome / Codex 身份绑定与变更才启用的 `应用` 按钮、GUI / CLI 启动行）；占用登录态时完整锁定被占用沙盒控件。
   - **账号（`AuthCenter`）**：单一 `+ 添加账号` 入口展开**内联面板**（`AddAccountMode { Login, Host, File, Box }`），严禁改成 `ModalState` 弹窗（否则会阻塞 `update()` 的 1.5s 后台登录轮询）；移除了冗余 Google×Codex 组合矩阵；`Chrome Profiles` 与 `Chrome 扩展同步` 默认折叠。
   - **管理（`ManageBoxes`）**：合并沙盒管理、单行 `Agent 预设`（展开配路径）、行内 `[移除]` 的共享/冲突目录（发现不安全目录时自动展开），以及默认折叠的 `运行选项`、`基础路径`、`宿主机协议辅助` 与底部 `打开 Sandboxie`。
3. **保留全部 P0 安全与状态机不变量**：
   - 托管白名单空初始化、无损隔离区迁移、Fail-Closed 隔离预检、`config_epoch` / `pending_config_reload` 防竞态锁、`login_occupies` / `(runner_box, started_at)` 会话键、独立 `ini_read_error` / `last_reload_error` / `cfg.load_error` / `LoginState` 顶部横幅、`in_sandbox` 与管理员 `SandMan.exe` 受信任目录守卫均完整保留，并通过 `ui::ui_tests` 回归测试固化。
