# OpenAI GPT / Codex 桌面端 + CLI 多账号沙箱隔离决策（2026-12-14）

## 背景与用户核心原则
- 用户明确确定原则：**OpenAI GPT / Codex 的桌面端与 CLI 需要按账号分沙盒隔离使用**。
- 复用已有 `id: "codex"` 预设升级为 **OpenAI GPT / Codex (桌面端 + CLI)**（保持 `enabledAgents: ["codex"]` 向后兼容），包含双目标：`gpt_desktop`（`ChatGPT.exe` / `Codex.exe`）与 `codex_cli`（`codex.exe` / `codex.cmd`）。

## 关键架构决策
1. **沙盒内原生删除墓碑防止 Copy-on-Write 透读宿主机账号**
   - Sandboxie-Plus 的 `WriteFilePath` 采用 Copy-on-Write：若全新沙盒或重置后的沙盒仅从宿主机侧删除 `<box>\user\current\.codex\auth.json`，沙盒内进程读取 `%USERPROFILE%\.codex\auth.json` 时会直接透读宿主机账号导致串号。
   - 因此必须在 `prepare-box-in-box`（严格运行于沙盒内部并受 `is_in_sandbox()` 守护）中同步执行 OpenAI WinCred 隔断与 `.codex\auth.json` / 桌面端会话目录的沙盒内删除，由 Sandboxie 驱动写入原生 0 字节删除墓碑。
   - `probe_preset_account("codex", ...)` 必须将 0 字节/空白的 `auth.json` 墓碑识别为 `None`（未登录），绝不可误报为 `"已配置认证"`。
2. **Fail-Closed INI 隔离预检（`check_gpt_auth_isolation_error`）**
   - 任何 GPT 桌面端启动、Codex CLI 启动、`GPT 独立登录`（`codex login`）或重置登录态前，强制校验 `Sandboxie.ini` 满足：① 无 `OpenCredentials`（含 GlobalSettings 与递归 `Template=`）；② `[box]` 已同步全部核心 GPT `WriteFilePath` 规则；③ 继承节中不存在覆盖 `.codex` / `auth.json` / 桌面端会话目录的冲突 `OpenFilePath`。任一不满足即安全中止。
3. **MSIX 桌面端兼容与非破坏性边界**
   - 本机官方桌面端为 MSIX 包 `OpenAI.Codex_*`，应用执行别名位于 `%LOCALAPPDATA%\Microsoft\WindowsApps`（0 字节 `IO_REPARSE_TAG_APPEXECLINK` 重解析点，`Path::is_file()` 返回 `false`），因此新增 `agents::is_launchable_file` 并在 `is_safe_install_dir` 中明确跳过 `WindowsApps` 防止误生成只读规则。
   - `%LocalAppData%\OpenAI\Codex` 仅存放 `bin` 与 `runtimes` helper 二进制，因此仅配置 `WriteFilePath` 隔离写入，绝不在登录态重置时删除；MSIX 包目录清理仅精准针对 `LocalCache\{Roaming,Local}\{Codex,ChatGPT}` 与 `AC\{INetCookies,INetCache}`，不破坏 `Settings` / `SystemAppData\Helium` 或非 Codex 运行目录。
4. **只读 JWT 账号展示与防串号查重**
   - `probe_codex_auth_json_display` 仅解析 `id_token` JWT 载荷中的 `email` / `chatgpt_user_id` 与 `chatgpt_plan_type`（如 `alice@example.com (Pro)`），绝不读取或暴露 `access_token` / `refresh_token` / `OPENAI_API_KEY`；查重前通过 `normalize_account_identity_for_dedup` 剥离套餐后缀并忽略通用占位文案。
