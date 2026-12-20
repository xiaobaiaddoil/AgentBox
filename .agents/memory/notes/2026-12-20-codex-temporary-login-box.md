# 2026-12-20 - Codex 独立临时登录沙盒架构（`AgentBox_CodexLogin`）

## 决策背景
- 旧版「添加账号」需要借用已有空闲/未绑定托管工作盒并读取/改写 Chrome Profile 绑定，将一次性认证与日常开发盒强耦合，且工作盒的全盘直通规则与首次 OAuth 认证隔离目标冲突。

## 关键架构决策
1. **持久最小配置段 + 每次销毁物理数据**
   - 内部保留名 `AgentBox_CodexLogin`（由 `# AgentBox managed internal Codex login box` 与 `%LocalAppData%\AgentBox\codex_login_box_owner.json` 双重所有权校验），在托管名单、未纳管列表、旧版迁移、`BoxGrouping` 与额度查询（`discover_targets` / `query_target` / `codex::*`）中严格排除；但在 `process_owners` 中显式纳入扫描，防止将盒内 PID 误判为宿主进程。
   - 仅生成最小标准隔离规则（`OriginalToken=n`、`DontOpenForBoxed=y`、`BlockNetworkFiles=y`、`AutoRecover=n`、`AutoDelete=n`、整目录 Box-Only `WriteFilePath=<user_home>\.codex`、凭据与 `%LocalAppData%\AgentBox\*` / 各沙盒根 / MacType 闭锁），禁止任何 `OpenPipePath`、`OpenFilePath`、`NormalFilePath`、`BreakoutProcess`、`RecoverFolder`、`OpenCredentials`。
   - `collect_sandbox_root_closed_rules_with_status` 跳过内部盒位于已封闭父根下的自身 `FileRootPath`，避免在工作盒中制造冗余 `ClosedFilePath=<root>\AgentBox_CodexLogin\*`。
   - 联合解析 `Sandboxie.ini` 与 `<sandboxie_dir>\Templates.ini`（含 `DefaultTemplates` 与递归模板），日常工作盒继续保留 D1（`NormalFilePath=|<user_home>\.codex` + `.auth-*`）。
2. **零 `BreakoutProcess` 受控 OAuth URL 转发**
   - `winapi::current_sandbox_name()` 仅使用 `GetModuleHandleW("SbieDll.dll")`（绝不 `LoadLibraryW`）动态调用 `SbieApi_QueryProcess`；盒内 URL 处理器按当前盒名分流，内部盒严格校验 `validate_codex_oauth_url`（HTTPS + `auth.openai.com`/`chatgpt.com` + `http://localhost|127.0.0.1:<>=1024>/auth/callback`）后写入 `oauth-request.json`。
   - 宿主机按用户所选 3 种模式拉起浏览器：默认 `TemporaryChrome`（独立临时 `--user-data-dir` + `--incognito`，无 `--profile-directory`，缺少 Chrome 绝不静默降级）、`SystemDefault`（不依赖 Chrome）、`ChromeProfile`（仅本次生效，不修改工作盒绑定）。
3. **V2 Pending 状态机、严格 OAuth 校验与安全销毁**
   - `has_valid_codex_oauth_credentials` 严格要求 `tokens.id_token` + `access_token`/`refresh_token` 及可解析 JWT 身份（拒绝纯 API Key 与占位 JSON）。
   - `finalize_temp_codex_login_with_ops` 先确认停盒再读取入库，`write_file_atomic_checked` 传播 `sync_all()` 错误；`CleanupPending` 重试绝不重复入库；`remove_dir_tree_no_follow` 逐级拦截重解析点后销毁整个物理容器与临时浏览器目录（保留 `owner.json`）。
   - **Sandboxie 只读根目录删除约定**：Sandboxie 给沙盒根目录（如 `AgentBox_CodexLogin`）设置 `FILE_ATTRIBUTE_READONLY`，而 Rust `fs::remove_dir` 直接调用 `RemoveDirectoryW` 会报 `os error 5`（不引入 `Start.exe delete_sandbox_silent`、不改父目录属性、不用 `fs::set_permissions`）。`winapi::delete_file_or_empty_dir_no_follow` 在 `CreateFileW(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)` 打开并复核 `FileAttributeTagInfo` 非重解析点与预期类型后，首选 `SetFileInformationByHandle(FileDispositionInfoEx)`（`FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE`，不启用 `POSIX_SEMANTICS`）避免破坏硬链接共享只读位；仅在返回 `ERROR_INVALID_PARAMETER`/`ERROR_INVALID_FUNCTION`/`ERROR_NOT_SUPPORTED` 时回退到单链接 `FileBasicInfo` 清只读 + `FileDispositionInfo`（失败尽力恢复属性）。`remove_dir_tree_no_follow` 先查祖先重解析点、独立作用域释放枚举句柄、对 5/32/33 有限指数退避重试（`100/200/400/800ms`，总上限 4s），并在结尾用 `fs::symlink_metadata` 区分 `NotFound` 与权限错误。
   - 保留旧版 V1 `LegacyBorrowed` 兼容恢复（绝不整盒删除工作盒），`clear_invalid_pending_login` 绝不删除 `pending_login.bak`。

## 待宿主机实机验证项
- 首次初始化 `[AgentBox_CodexLogin]`（一次 UAC）与后续零 UAC 登录；
- 真实 C/D 跨卷下无全盘直通的 `codex.cmd` + `auth.json` 写入与 1455 回调；
- 盒内 URL 拦截（`oauth-request.json`）与宿主机三种浏览器模式实际拉起；
- 官方 `Templates.ini` 全量加载兼容性及完成后物理目录无残留销毁。

## 来源
- Codex 架构审查与实施蓝图（2026-12-20）。
