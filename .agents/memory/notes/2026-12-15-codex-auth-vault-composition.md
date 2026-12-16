# Google × Codex 独立账号集合自由组合与可切换 Codex 认证档案库（2026-12-15）

## 背景与根因
- Sandboxie-Plus 中 `WriteFilePath=<file>` 语义为 **Box-Only / 只写隔离**（并非 Copy-on-Write）：宿主机已存在的 `C:\Users\<user>\.codex\auth.json` 对沙盒内进程完全隐藏（返回 `FileNotFound`），直至沙盒容器目录 `<box>\user\current\.codex\auth.json` 中存在文件。
- 因此在沙盒内运行的 Antigravity 等 Agent 调用 `codex exec` 时，若该沙盒未单独配置或注入 Codex 认证文件，会直接报 `Not logged in` / `401 Unauthorized`。
- 用户明确确立架构模式：**Google（Chrome Profile）与 Codex（auth.json）两个账号集合各自独立管理，并可自由组合绑定到每个沙盒；同时宿主机也可从该档案库中选择指定认证档案（包括从沙盒保存的认证）一键切换生效。**

## 关键架构决策
1. **托管档案库与 `ClosedFilePath` 防跨沙盒偷读**
   - 所有独立 Codex 认证文件存放在 `%LocalAppData%\AgentBox\codex_auth_profiles\<profile_id>.json`（位于用户本地目录而非 Git 仓库，防误提交）。
   - `required_closed_paths` 始终为所有托管沙盒写入 `ClosedFilePath=%LocalAppData%\AgentBox\codex_auth_profiles\*`，阻断任意沙盒读取其他档案。
2. **热切换注入、启动自愈与 OAuth Token 刷新回写**
   - `config.json` 新增 `boxCodexAuthProfiles`（`None` 沙盒独立 / `"@host"` 宿主机快照 / `"<profile_id>"` 指定档案）与 `hostCodexAuthProfile`。
   - 切换沙盒认证通过宿主机侧原子替换 `<box>\user\current\.codex\auth.json` 完成（含全路径 NTFS 重解析点检查），无需 UAC、无需修改 `Sandboxie.ini`、运行中 Antigravity/Codex 即刻生效；启动沙盒内任意目标前自动自愈，并在绑定了 Codex 档案时禁用首次启动 `clear_openai_auth_files` 墓碑清除。
   - 切换走原绑定档案前，通过比对账号归一化标识与 `last_refresh`（或 mtime）自动将刷新后的同账号 Token 回写档案库；首次切换宿主机认证前若宿主机当前 `auth.json` 尚未入库，自动备份为 `host_backup_<时间戳>` 防止原登录态丢失。
3. **遗留不安全规则自清理**
   - `stale_managed_rule_keys` 同步纳入 `project_dirs` 中被 `is_safe_user_dir_for_ini_rule` 拒绝的旧路径（如 `C:\Users\<user>`），确保宿主机一键同步时自动清理残留的 `OpenFilePath=C:\Users\<user>`。
