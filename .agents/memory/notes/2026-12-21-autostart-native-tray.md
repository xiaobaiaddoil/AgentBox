# 2026-12-21 - 原生 Windows 开机自启与系统小托盘架构约定（IFC v1）

## 背景与决策
- 在零新增第三方 crate（`Cargo.toml` / `Cargo.lock` 零变更）前提下，为 AgentBox 实现当前用户免 UAC 开机自启与原生 Windows 系统小托盘，采用 Codex 总指挥冻结接口契约（IFC v1）+ Helium 开发者集群分文件并行协作 + 三轮只读审查闭环交付。

## 关键架构与踩坑根因（后续维护必须遵守）
1. **依赖版本实测约束（`eframe 0.31.1` / `winit 0.30.13` / `windows-sys 0.59.0`）**
   - `egui::ViewportBuilder` 在 `0.31.1` 中**不存在** `with_minimized(true)`；`--minimized` 首帧启动采用主窗口 `ShowWindow(SW_SHOWMINNOACTIVE)` 联合 `IsIconic(hwnd)` 核验后再发 `ViewportCommand::Visible(false)`。
   - `windows-sys 0.59.0` 将 `RegisterClassW` / `WNDCLASSW` 置于 `Win32_Graphics_Gdi` 特性门禁下；为保持 `Cargo.toml` 零变更，在 `src/tray.rs` 内保留最小 ABI 对齐的局部 `#[repr(C)] struct TrayWndClassW` 与 `RegisterClassW` extern 声明。
   - `winit 0.30.13` 的 `request_redraw()` 调用 `RedrawWindow(..., RDW_INTERNALPAINT)`，隐藏窗口（`SW_HIDE`）不会收到 `WM_PAINT`；因此托盘唤醒与隐藏态退出必须经由 GUI 线程 `SetWindowSubclass` + `WM_MAIN_TRAY_WAKE` 操作主窗口 `HWND`（恢复显示直接 `ShowWindow` / `SetForegroundWindow`；隐藏态退出先 `SW_SHOWMINNOACTIVE` + `PostMessageW(WM_CLOSE)` + 成功后才在 GUI 线程置位 `allow_quit = true`）。
   - 托盘图标资源 ID `1`（`assets/app.rc`）通过 `std::ptr::without_provenance::<u16>(1)` 传给 `LoadImageW`（不可用 `ptr::dangling::<u16>()`，其值为对齐量 `2`）；仅对 `LoadImageW` 返回的自有图标调用 `DestroyIcon`，不销毁 `LoadIconW` 共享系统图标。
2. **Win32 回调重入、生命周期与线程回收不变量（`src/tray.rs`）**
   - 托盘窗口过程 `tray_wnd_proc` **严禁**构造 `&mut TrayWindowContext`（`TrackPopupMenu`、`DestroyWindow`、`Shell_NotifyIconW` 均可同步重入构成 Rust UB）；必须全程共享 `&TrayWindowContext` + `Cell` 内部可变性，且所有跨 FFI 回调包 `catch_unwind`。
   - 托盘窗口必须为普通隐藏顶层 `WS_OVERLAPPED` 窗口（禁止 `HWND_MESSAGE`）以接收 Explorer 重启 `TaskbarCreated` 广播与跨实例 `WM_AGENTBOX_ACTIVATE`；`RegisterWindowMessageW != 0` 与 `SetLastError(0)` + `SetWindowLongPtrW` 均须在 `NIM_ADD` 前严格校验，且 `set_ready(true)` 必须先于 `InitHandshake` 完成通知发布。
   - 主窗口 `SetWindowSubclass` 使用 `Arc<MainSubclassState>` + `AtomicBool released`：每次回调先克隆强引用再调用 Win32 API；`WM_NCDESTROY` 在转发 `DefSubclassProc` 前移除 subclass 并竞争唯一释放权。
   - `eframe::App::on_exit` 主动调用 `TrayController::shutdown()`（`Drop` 兜底）；`shutdown()` 使用 `AsRawHandle` + `WaitForSingleObject` 分片有界等待（总上限 2s），仅在 `WAIT_OBJECT_0` 确认 OS 线程彻底退出后再 `join()`；非主动关闭（异常 `WM_DESTROY`/循环错误/panic）必须撤销 `ready`、记录错误并以有界退避重试恢复主窗口（不留孤立隐藏窗口）。
3. **开机自启唯一真相源与保守归属校验（`src/winapi.rs`）**
   - 不在 `config.json` 中落 `autoStart` 副本（`config.json` 仅新增 `closeToTray: bool`，默认 `true`），直接读写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\AgentBox`（`"<exe>" --minimized`，UTF-16 长度 ≤ 260），并**只读** `StartupApproved\Run\AgentBox` 识别任务管理器禁用状态（绝不覆盖/清除用户系统级禁用偏好）。
   - 严格拒绝路径末尾分隔符、非 ASCII 参数空白与 `REG_EXPAND_SZ`（保守视作 `DifferentExecutable` 拒绝覆盖/删除）；`RegQueryValueExW` 处理 0→非 0 扩容重试，写入/删除前复查当前值与类型；`is_in_sandbox()` 前置硬拦截；`#[cfg(test)]` 后端完全隔离真实注册表与原生托盘。
4. **同帧关闭与写锁优先级（`src/ui.rs`）**
   - 退出阻塞复用 `is_config_locked()`（`is_busy || pending_config_reload || updates.phase.locks_writes()`）；同帧优先级为 `写锁保护 > 显式托盘退出 > 本帧新发托盘故障恢复 > 显示请求/活跃登录保护 > 普通关闭隐藏`。
   - `BoxManagerApp::initial()` 保持 4 参数零宿主机副作用供 UI 单测复用，正式三参数 `BoxManagerApp::new(cc, cfg_path, start_minimized)` 仅在 `!in_sandbox` 时初始化自启查询与托盘；管理页「运行选项」卡片常驻，仅 CDP 选项受 Antigravity 预设门禁。
