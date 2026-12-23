# Project Memory Index

本目录为项目本地共同记忆根目录（参见 `.agents/skills/project-memory/SKILL.md`）。

## 目录结构
- `INDEX.md`：本索引文件，记录所有长期记忆主题入口。
- `notes/YYYY-MM-DD-<topic>.md`：按主题拆分的长期记忆笔记。

## 记忆索引
<!-- 新增笔记后在此追加条目，格式：- [YYYY-MM-DD - 主题](./notes/YYYY-MM-DD-topic.md)：一句话摘要 -->
- [2026-12-06 - 架构审计与安全加固 (v1.1.0)](./notes/2026-12-06-audit-hardening.md)：托管白名单、daemon/presence 防串号隔离、无损隔离区迁移、无副作用同步与沙盒开发约束。
- [2026-12-07 - 修正多开对话串跑：摘要运行态隔离与 presence 跨窗锁共享](./notes/2026-12-07-summary-isolation-presence-lock.md)：更正 `presence` 与 `conversation_summaries.db*`/`*_summaries_proto.pb` 的共享/隔离边界，阻止多开启动时跨账号自动续跑同一对话，并支持冲突旧规则自动清理。
- [2026-12-07 - AgentBox v2.0.0 重命名与多 Agent 泛化架构](./notes/2026-12-07-agentbox-v2.md)：更名为 AgentBox，专注 Sandboxie-Plus，采用声明式 `AgentPreset` 适配 6 款主流 AI Agent 并保持 v1 无损兼容。
- [2026-12-14 - OpenAI GPT / Codex 桌面端与 CLI 多账号沙箱隔离原则](./notes/2026-12-14-gpt-desktop-cli-isolation.md)：桌面端与 CLI 同沙盒共用独立账号、跨沙盒严格隔离；采用沙盒内原生删除墓碑阻断宿主机 `auth.json` Copy-on-Write 串号与 Fail-Closed INI 预检。
- [2026-12-15 - Google × Codex 独立账号集合自由组合与可切换 Codex 认证档案库](./notes/2026-12-15-codex-auth-vault-composition.md)：建立受 `ClosedFilePath` 保护的 Codex 认证档案库，支持沙盒热切换/启动自愈、宿主机一键切换（含首次自动备份与 Token 回写）以及 Google × Codex 正交组合。
- [2026-12-16 - 彻底移除代理功能与 Less-is-More 三标签页极简 UI 重构](./notes/2026-12-16-no-proxy-less-is-more-ui.md)：全链路去除本地中继与宿主机代理回退（兼容旧 `config.json`），将 UI 收敛为「工作台 / 账号 / 管理」三标签页并保持全部 P0 安全与状态机不变量。
- [2026-12-17 - 沙盒全盘直通宿主机目录与原生用户令牌（Full Host Access）](./notes/2026-12-17-sandbox-full-host-access.md)：默认开启 `fullHostAccess`，以全盘 `OpenPipePath=A:\..Z:\` + `\Device\Mup\*` + `DontOpenForBoxed=n` + `BlockNetworkFiles=n` + `OriginalToken=y` 实现开发无阻，同时以跨盒 `ClosedFilePath`、OS Vault/Updater `WriteFilePath`、`Sandboxie.ini` `ReadFilePath` 与精化 GPT Fail-Closed 预检守住多账号隔离边界。
- [2026-12-17 - 本机 AI Agent 程序更新中心架构与安全边界](./notes/2026-12-17-agent-updater.md)：新增第四标签页「更新」与零新增第三方 crate 的原生 WinHTTP/BCrypt/WinTrust 更新引擎，确立 9 项内置目录、生效副本探测、精确冲突关闭、独立状态机互锁与自定义条目逐条容错约定。
- [2026-12-17 - 更正全盘直通下的 Antigravity 状态保存](./notes/2026-12-17-sandbox-full-host-access.md)：保留文件通配隔离，精确匹配重命名所需的父目录，维持会话和锁目录共享。
- [2026-12-19 - 各账号只读额度查询看板（Antigravity / Codex / Claude Code）](./notes/2026-12-19-account-quota-dashboard.md)：新增第 5 标签页「额度」与零新增依赖只读额度引擎，确立纯只读不刷新 OAuth、Google LLC 签名锁定、沙盒读前隔离预检、单协调线程与账号指纹失效约定。
- [2026-12-20 - Codex 0.179.0 原子认证保存与精确 `NormalFilePath` 父目录（方案 D1）](./notes/2026-12-20-codex-atomic-auth-save.md)：将 Codex 父目录规则定为 `NormalFilePath=|<user_home>\.codex` 配合 `WriteFilePath=<user_home>\.codex\.auth-*`，记录 `.codex\.tmp` 隐式通配限制、`.auth-*` 仅删普通文件、借用登录盒排除已绑定档案空盒，以及不可把精确 `WriteFilePath=|<dir>` 泛化到所有应用。
- [2026-12-20 - Codex 独立临时登录沙盒架构（`AgentBox_CodexLogin`）](./notes/2026-12-20-codex-temporary-login-box.md)：新增账号彻底解耦工作沙盒与现有 Chrome Profile 绑定，采用持久最小隔离配置段 + 每次销毁物理容器 + 受控宿主机 OAuth URL 转发（默认独立无痕窗口）+ V2 Pending（保留 V1 兼容恢复与日常工作盒 D1）。
- [2026-12-21 - 原生 Windows 开机自启与系统小托盘架构约定（IFC v1）](./notes/2026-12-21-autostart-native-tray.md)：零新增 crate 实现 `HKCU\...\Run` 只读 `StartupApproved` 自启与原生 `Shell_NotifyIconW` 托盘，固化 `eframe 0.31`/`winit 0.30`/`windows-sys 0.59` 隐藏窗口唤醒、`Cell` 防重入 UB、`SetWindowSubclass` 生命周期、`WaitForSingleObject` 有界线程回收与同帧关闭优先级不变量。
