# 2026-12-20 - Codex 0.179.0 原子认证保存与精确 `NormalFilePath` 父目录（方案 D1）

## 根因背景
- Codex 0.179.0 持久化 `auth.json` 时先在 `.codex` 目录通过 `CreateFileW(CREATE_NEW)` 创建 `.auth-XXXXXX`，写入并 `sync_all()` 后再执行 `std::fs::rename(.auth-*, auth.json)`（全程受 `auth.lock` 与 `auth.json.lock` 串行化）。
- 在全盘直通 `OpenPipePath=C:\` 基线下，缺少 `WriteFilePath=<user_home>\.codex\.auth-*` 会导致 `.auth-*` 落入宿主机 C 盘而 `auth.json` 位于沙盒 D 盘；Sandboxie-Plus 1.19.1 驱动在 `File_RenameOperation` 回退路径打开宿主机父目录检查真实目标时返回 `STATUS_OBJECT_NAME_NOT_FOUND`（Win32 error 2），最终使浏览器 OAuth 回调显示 `persist_failed`。

## 关键架构决策（方案 D1）
1. **Codex 采用 `NormalFilePath=|<user_home>\.codex` + `WriteFilePath=<user_home>\.codex\.auth-*`**
   - 利用 Sandboxie-Plus 1.19.1 中前导 `|` 保留 `MATCH_FLAG_EXACT` 的机制，使 `NormalFilePath=|<user_home>\.codex` 对 `.codex` 目录对象自身压过带隐式通配符的 `OpenPipePath=C:\`，在不破坏根目录合并枚举的前提下让私有认证替换留在沙盒卷内、并保留驱动辅助 OPEN 目标重命名能力。
   - **禁止**对 Codex 套用草稿方案 `WriteFilePath=|<user_home>\.codex`（会破坏根目录合并枚举并在经典模式下压过 `NormalFilePath`）；预检 Fail-Closed 拦截残留 `WriteFilePath=|<user_home>\.codex`、进程前缀规则、继承冲突及 `OpenFilePath`/`OpenPipePath`/`ReadFilePath` 覆盖，同步时自动退役旧草稿规则。
   - 仅在 `[box_name]` 直接声明且无进程前缀的精确托管 `NormalFilePath=|<user_home>\.codex` 被 `check_preset_auth_isolation_error` 豁免。
2. **`.auth-*` 残留清理最小化原则**
   - `clean_codex_auth_temp_files` 严格逐级校验重解析点，**仅删除普通文件**，绝不递归删除 `.auth-*` 目录；同步用于 `clean_sandbox_gpt_auth_files` 与确认停止后的 `restore_codex_login_runner_box_with_ops`。
3. **借用登录沙盒排除已绑定档案的空盒**
   - `pick_codex_login_runner_box` 与 `start_vault_codex_login` 同步排除 `codex_auth_profile.is_some()` 或已有物理绑定标记的沙盒，UI 区分“空闲盒仅缺同步规则”与“无符合条件登录沙盒”。
4. **已知限制与待实机验证项**
   - Sandboxie-Plus 1.19.1 对无 `|` 且无 `*` 的 `WriteFilePath=<user_home>\.codex\.tmp` 会隐式追加 `*`（实际匹配 `.tmpXXXXXX`）。因共享 `config.toml` 与私有 `slash_command_usage.json` 共用 `.tmpXXXXXX` 命名空间，在未分离共享 `config.toml` 真实写入目录前（方案 D2，需用户单独授权迁移）保留 `.codex\.tmp` 隔离。
   - `UseFileDeleteV2=y` 采用独立删除记录，不同于旧式零字节墓碑；Sandboxie 回退重命名不承诺完整 NTFS 原子性，需保留档案库恢复机制。
   - 以上机制在宿主机真实 C/D 跨卷 + 免费版 Sandboxie-Plus 1.19.1 下仍需实机验证（含添加账号、`read_dir(~/.codex)`、`config.toml` 真实落点及多账号隔离）。

## 来源
- Codex 0.179.0 与 Sandboxie-Plus 1.19.1 只读源码审计报告（方案 D1）。

## 2026-12-20 更正 · 新增账号已改为独立临时登录沙盒

本笔记中的 D1 规则（`NormalFilePath=|<user_home>\.codex` + `WriteFilePath=<user_home>\.codex\.auth-*`）**继续保留于日常托管工作沙盒**，但「添加 Codex 账号」登录流程已重构为独立内部临时登录沙盒 `AgentBox_CodexLogin`（不再借用任何已有托管工作盒或读取/改写其 Chrome Profile 绑定，也不再使用 `pick_codex_login_runner_box`）。详见 [2026-12-20 - Codex 独立临时登录沙盒架构（`AgentBox_CodexLogin`）](./2026-12-20-codex-temporary-login-box.md)。
