# 2026-12-17 - 沙盒全盘直通宿主机目录与原生用户令牌（Full Host Access）

## 背景与目标
- 在白名单 `OpenFilePath` 模式下，沙盒内 AI Agent 访问非 `projectDirs` 的宿主机目录（如工具链 `E:\Env`、`D:\Utils`、`.gradle`、`pnpm`、`Pub\Cache` 等）、运行沙盒内新编译/安装的二进制（受默认 `DontOpenForBoxed=y` 限制）、访问 WSL/UNC 路径（受 `BlockNetworkFiles=y` 限制）或执行 `mklink`/junction 等开发操作（受 Sandboxie 受限令牌限制）均会受阻或被 Copy-on-Write 截留至沙盒影子目录。
- 用户明确要求在免费版 Sandboxie-Plus 下实现**沙盒内任意 Agent 对宿主机目录 Full Access、开发无阻**，同时保持多账号严格隔离且支持开关回退。

## 关键架构决策
1. **免费版无证书方案：`OpenPipePath` 全盘直通 + 原生令牌 `OriginalToken=y`**
   - 不使用需赞助者证书的 `NoSecurityIsolation=y`（Application Compartment），也不使用会放通 `\Device\NamedPipe\*` 导致多开 IPC 串实例的 `OpenPipePath=*`。
   - 改为在 `fullHostAccess=true`（默认开启，可于「管理 → 运行选项」切换）时向托管沙盒写入：
     - `OpenPipePath=A:\`..`Z:\`（Sandboxie-Plus *Open for All*，同时覆盖宿主机二进制与盒内二进制）
     - `OpenPipePath=\Device\Mup\*`（放通 WSL `\\wsl.localhost\...` 与 UNC 路径）
     - `DontOpenForBoxed=n`、`BlockNetworkFiles=n`（并清除冲突的 `BlockNetworkFiles=y` / `DontOpenForBoxed=y` / `OriginalToken=n`）、`OriginalToken=y`
2. **高优先级防串号与跨盒隔离护栏**
   - 依托 Sandboxie-Plus 规则优先级（经典模式 `Closed > Write > Read > Open > Normal`，以及 `UseRuleSpecificity=y` 下精确子路径优先于盘符根路径），以下保护始终压制全盘直通：
     - 所有已启用预设的账号/凭据/运行态 `WriteFilePath`（并补齐 `%LocalAppData%\Microsoft\Vault`、`%AppData%\Microsoft\Vault` 及 Antigravity 的 `%LocalAppData%\antigravity-updater`）；
     - 跨沙盒根目录保护 `ClosedFilePath=<sandboxRootDir>\*`（同时提取并保护 `[GlobalSettings] FileRootPath` 指向的根路径，且经 `is_safe_closed_sandbox_root` 拦截盘符根/用户目录/系统目录/项目目录祖先等危险配置）；
     - `ClosedFilePath=%LocalAppData%\AgentBox\codex_auth_profiles\*` 与 `ReadFilePath=<sandboxieDir>\Sandboxie.ini`；
     - 虚拟注册表 `RegHive`、WinCred Hook（禁止 `OpenCredentials`）与命名管道 IPC 隔离保持原样。
3. **精化 GPT/Codex Fail-Closed 预检（`check_gpt_auth_isolation_error`）**
   - 仅在 `full_host_access=true` 且全部 12 项核心 GPT `WriteFilePath` 规则已核验存在于 `[box_name]` 时，放行直接位于 `[box_name]` 上且无进程前缀的裸盘符根路径 `OpenPipePath=X:\`。
   - 通配符 `*` / `C:\*`、带进程前缀规则（如 `codex.exe,C:\`）、`OpenFilePath=C:\`、`[GlobalSettings]`/`[Template_*]` 继承开放规则及覆盖 `.codex` / `%AppData%\Codex` 的规则一律保持 Fail-Closed 拦截。
4. **双向对称切换**
   - `stale_managed_rule_keys_with_ini` 收纳全部全盘直通规则、跨盒 `ClosedFilePath` 与 `Sandboxie.ini` `ReadFilePath`；将 `fullHostAccess` 切为 `false` 并同步即可无损清理并回退至 `projectDirs` 白名单模式。


## 2026-12-17 补充修复：PStore (`%SystemRoot%\SbiePst.dat*`) 与 Antigravity Unified Session 隔离不变量
- **核心发现**：`OpenPipePath=C:\` 若未配套 `WriteFilePath=%SystemRoot%\SbiePst.dat*`，会绕过 Sandboxie 自身存放虚拟 WinCred 凭据与删除墓碑的 `<box>\drive\C\Windows\SbiePst.dat`，使沙盒原有凭据不可见并读穿宿主机 Windows 凭据管理器；同时 Antigravity 2.41+ 新增 `.gemini\antigravity-unified-session` 与 WinCred `gemini:antigravity-unified` 及 `%AppData%\Antigravity\credential-user-scope`，且原子 `.tmp` 写文件会因精确文件名规则跨界失败。
- **永久不变量**：
  1. `CREDENTIAL_PATHS` 必须始终包含 `%SystemRoot%\SbiePst.dat*` 及 OS Credentials/Vault 目录；
  2. 所有会被原子重命名的隔离文件（如 `.gemini\antigravity-unified-session*`、`agyhub_summaries_proto.pb*`、`antigravity_state.pbtxt*`、`models_cache.json*` 等）统一使用 `*` 通配并在同步时通过 `stale_managed_rule_keys_with_ini` 自动淘汰旧精确规则；
  3. Antigravity 与 GPT 共享统一的 Fail-Closed 预检（核验 `SbiePst.dat*`、Credentials/Vault、预设核心 `WriteFilePath`、无 `OpenCredentials`/`OpenProtectedStorage`/`NoSecurityIsolation`/冲突 `OpenIpcPath`/冲突 `OpenKeyPath`），仅在规则全部完整同步到 `[box_name]` 后放行无进程前缀裸盘符根 `OpenPipePath=X:\`；
  4. 新盒执行全量 WinCred 隔断（含 `gemini:antigravity-unified`），已有旧盒执行 `UnifiedOnly` 增量隔断以保护原 `gemini:antigravity`；凭据隔断或已绑定 Chrome Profile 写入失败时 `prepare_box_with_guard` 直接中止启动，绝不继续拉起目标进程。

## 2026-12-17 更正 · Antigravity 状态文件原子替换

补充上文第 2 条。文件通配规则能隔离临时文件和目标文件，但全盘直通时还要隔离重命名使用的父目录句柄。Sandboxie-Plus 1.19.1 的 [File_RenameFile](https://github.com/sandboxie-plus/Sandboxie/blob/v1.19.1/Sandboxie/core/dll/file.c#L8348-L8366) 会打开目标父目录。[路径解析](https://github.com/sandboxie-plus/Sandboxie/blob/v1.19.1/Sandboxie/core/drv/process_util.c#L661-L672) 中的前导 `|` 禁止追加通配符。

全盘直通并启用 Antigravity 时保留 `WriteFilePath=|<用户目录>\.gemini\antigravity` 和原有文件通配规则。移除 `|` 会扩大隔离范围，影响共享会话与跨窗口锁。校验规则变更时同时覆盖沙盒内原子替换和共享子路径的实际落点。

## 2026-12-20 更正 · 不可将精确 `WriteFilePath=|<dir>` 泛化到所有应用

上述 Antigravity 的 `WriteFilePath=|<用户目录>\.gemini\antigravity` 结论**不可**直接泛化套用到所有应用（例如 OpenAI Codex）。对于根目录存在共享配置与根目录枚举需求的应用（如 Codex `.codex\` 下的 `AGENTS.md` / `config.toml` / `skills` / `rules` / `plugins`），精确 `WriteFilePath=|<dir>` 会将父目录对象变为 Box-Only，破坏经典模式下的合并目录枚举，并可能使共享配置原子写回发生跨卷失败或静默写入沙盒影子。详见 [2026-12-20 - Codex 0.179.0 原子认证保存与精确 `NormalFilePath` 父目录（方案 D1）](./2026-12-20-codex-atomic-auth-save.md)。
