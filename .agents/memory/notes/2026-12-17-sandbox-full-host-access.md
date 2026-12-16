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
