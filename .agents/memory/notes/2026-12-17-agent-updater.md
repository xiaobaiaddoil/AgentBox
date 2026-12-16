# 2026-12-17 - 本机 AI Agent 程序更新中心架构与安全边界

## 背景与决策
- 由于 AgentBox 为防止沙盒私有更新分叉默认对 GUI 安装目录开启 `ReadFilePath` 只读保护，且本机 AI Agent 工具覆盖 NSIS、Inno Setup、原生 CLI、npm 全局包（非默认 prefix 如 `E:\Env\nodejs`）、WinGet 与 Microsoft Store MSIX 多种分发形态，需要由宿主机侧 AgentBox 提供统一的检查更新、下载校验与静默部署能力。
- 经与 Codex（`gpt-6.3-astra`，`high` 思考度）完成只读架构评审、Stage 1 / Stage 1.5 后端与实测修正以及 Stage 2 UI 实施，将顶栏扩展为 **「工作台 / 账号 / 更新 / 管理」** 4 标签页（延续 Less-is-More 现代暗色 Slate 风格与零代理边界）。

## 关键架构与安全约定（后续改动必须遵守）
1. **零新增第三方 crate & 零代理边界**：
   - 更新器完全基于 `windows-sys 0.59` 原生 Win32 API（`WinHTTP`、`BCrypt`、`WinTrust`、`ToolHelp32`、`AppModel`、`GetFileVersionInfoW`），不引入 `reqwest` / `tokio` / `sha2` / `semver` / `regex`。
   - `WinHttpOpen` 使用 `WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`，不新增代理配置字段；内置官方白名单域名免除本地公网 DNS 绑定以兼容系统代理与 TUN Fake-IP（`198.18.0.0/15`），自定义直链保留公网 IP 与解析绑定反 SSRF 校验。
2. **独立 9 项内置目录 + 生效副本探测**：
   - `src/updater.rs` 独立维护 9 个内置项（`ag_agent`、`ag_ide`、`agy_cli`、`codex_cli`、`gpt_desktop`、`claude_cli`、`gemini_cli`、`cursor`、`windsurf`）与 `customUpdaterItems`，不改动 `src/agents.rs` 的 8 个启动目标与沙盒隔离规则。
   - 严格区分实际生效安装形态（`Native` / `NpmGlobal` / `Winget` / `Msix` / `Portable`），禁止对未验签任意路径执行 `--version`（`agy.exe` 无 PE 版本资源，须先通过 `Google LLC` Authenticode 验签再超时调用 `--version`）。
   - 真实官方源特性记录：`ag_agent` 的 `latest-x64-win.yml` 中 `path:` 仅为文件名，真实 HTTPS 直链在 `files[0].url`；`ag_ide` 仅 `win32-{arch}-user` 通道有响应且 URL 含未编码空格、真实版本位于 `/stable/<ver>-` 路径（`productVersion` 为 VS Code 底座版本），本地 `product.json` 须优先读 `ideVersion`；`windsurf` 须优先读 `windsurfVersion` 且上游已改名 `Devin*` 安装包，产品身份不匹配时禁止自动静默覆盖。
3. **三态分离、缓存防护与零通用提权入口**：
   - 下载成功、校验通过、允许部署严格分离；缓存落位于 `%LOCALAPPDATA%\AgentBox\updates\<id>\<version>\`（程序生成文件名、`CREATE_NEW` 临时文件、逐层祖先目录无重解析点与硬链接防护、部署前二次核验文件身份与哈希/签名）。
   - 不新增通用提权 CLI 子命令；机器级官方安装器仅在通过完整二次核验后通过 `ShellExecuteExW("runas")` 直接拉起并区分 UAC 取消（`ERROR_CANCELLED = 1223`）与超时（`DeploymentUnknown`）；自定义项绝不自动提权且须先经内容指纹「确认信任」。
4. **精确冲突关闭与独立状态机互锁**：
   - 冲突进程按 `(PID, 创建时间, 完整映像路径)` + 严格 Sandboxie `/listpids` 归属匹配，绝不按 `node.exe` / `powershell.exe` 名称误杀或整箱终止；采用先 `WM_CLOSE` 优雅退出、超时后再由用户二次确认强制终止的两阶段弹窗。
   - 检查/下载不占用 `is_busy` 或 `ModalState`，保证 1.5s 轮询与 Codex 登录轮询持续运行；进入冲突确认/关闭/部署/`DeploymentUnknown` 时纳入 `is_config_locked()` 反向写锁，并与登录状态、沙盒内/管理员/配置损坏/INI 异常双向互锁。
   - `customUpdaterItems` 采用逐条容错反序列化包装，单条损坏绝不触发全局 `AppConfig::load_error` 锁死，并保留原始 JSON 供用户查看或移除。
